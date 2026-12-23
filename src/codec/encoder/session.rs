//! One stream of frames in, one stream of packets out.

use std::sync::Arc;

use crate::codec::{
  CodecContext, CodecError, CodecResult, Frame, HwDeviceContext, HwFrameConfig, HwFrameContext,
  Packet, Sink,
};
use crate::ffi::accessors::{
  ffctx_set_bit_rate, ffctx_set_framerate, ffctx_set_height, ffctx_set_pix_fmt, ffctx_set_qmax,
  ffctx_set_rc_buffer_size, ffctx_set_rc_max_rate, ffctx_set_time_base, ffctx_set_width,
};
use crate::ffi::log::QuietLog;
use crate::ffi::{AVHWDeviceType, AVPictureType, AVPixelFormat, AVRational};

use super::backend::{EncoderBackend, EncoderCandidate, FrameQuantizer};
use super::options::{self, DEFAULT_Q_INDEX, DEFAULT_QP, EncoderOption, ROI_BASE_QP};
use super::picture::{PictureConverter, is_rgb};
use super::settings::{ColorTags, FrameParams, RateControl, VideoCodec, VideoEncoderSettings};
use super::timeline::{Slot, Timeline, frame_time, is_close};
use super::x264_rate::{self, FrameRate, X264Rate};

/// Keeps a hardware encoder slot taken until it is dropped.
pub type HardwarePermit = Box<dyn Send>;

/// Decides about the use of hardware encoders and learns how they do.
pub trait HardwareGate: Send + Sync {
  /// `None` when `encoder` must not be used now.
  fn admit(&self, encoder: &EncoderCandidate) -> Option<HardwarePermit>;
  /// It did not open, which often is about the configuration and not about the hardware.
  fn refused(&self, encoder: &EncoderCandidate, error: &CodecError);
  /// It returned its first packet.
  fn succeeded(&self, encoder: &EncoderCandidate);
  /// It opened and then returned an error or nothing at all.
  fn failed(&self, encoder: &EncoderCandidate);
}

#[derive(Clone)]
pub struct HardwarePlan {
  /// In the order to try them.
  pub encoders: Vec<EncoderCandidate>,
  pub gate: Arc<dyn HardwareGate>,
  /// When an encoder fails before its first packet, encode everything again with the next one.
  /// Otherwise that is an error.
  pub replay: bool,
}

/// Settings and the encoders to use for them.
#[derive(Clone)]
pub struct EncoderPlan {
  pub settings: VideoEncoderSettings,
  pub software: EncoderCandidate,
  /// Tried before `software`, which is always the last resort.
  pub hardware: Option<HardwarePlan>,
}

impl EncoderPlan {
  /// Whether an encoder opened for `self` only needs new rates to serve `next`.
  fn differs_only_in_rate(&self, next: &Self) -> bool {
    let same_hardware = match (&self.hardware, &next.hardware) {
      (Some(old), Some(new)) => old.encoders == new.encoders && old.replay == new.replay,
      (old, new) => old.is_none() && new.is_none(),
    };
    self.settings.differs_only_in_rate(&next.settings)
      && self.software == next.software
      && same_hardware
  }
}

/// Properties of the stream that packets belong to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamInfo {
  pub color: ColorTags,
  /// Parameter sets, for the codecs and formats that keep them outside the packets.
  pub extradata: Option<Vec<u8>>,
}

pub struct EncodedPacket {
  /// Its times are microseconds in the timeline of the input frames.
  pub packet: Packet,
  /// The timestamp of the frame, unchanged.
  pub timestamp: i64,
  /// The duration of the frame, unchanged.
  pub duration: Option<i64>,
  /// Present in streams with more than one temporal layer.
  pub temporal_layer: Option<u8>,
  pub stream: Arc<StreamInfo>,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
  #[error("encoder ({encoder}) could not be opened: {error}")]
  Open {
    encoder: &'static str,
    error: CodecError,
  },
  #[error("encoder ({encoder}) failed: {error}")]
  Encode {
    encoder: &'static str,
    error: CodecError,
  },
  #[error("encoder ({encoder}) failed to produce output (silent failure after {frames} frames)")]
  Silent {
    encoder: &'static str,
    frames: usize,
  },
}

pub struct EncoderSession {
  plan: EncoderPlan,
  open: Option<OpenEncoder>,
  timeline: Timeline,
  converter: PictureConverter,
  /// How many of the plan's hardware encoders are out: they refused its settings or failed.
  hardware_out: usize,
}

impl EncoderSession {
  /// The encoder itself is opened with the first frame, which brings the colour space.
  pub fn new(plan: EncoderPlan) -> Self {
    Self {
      plan,
      open: None,
      timeline: Timeline::default(),
      converter: PictureConverter::default(),
      hardware_out: 0,
    }
  }

  /// Encode one frame. Packets that are ready go to `out`, also when an error follows.
  pub fn encode(
    &mut self,
    frame: &Frame,
    mut params: FrameParams,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    params.color = if is_rgb(frame.format()) {
      params.color.after_rgb_conversion()
    } else {
      params.color.for_yuv()
    };

    if let Some(open) = &mut self.open {
      if open.stream.color != params.color {
        if self.plan.settings.codec == VideoCodec::Vp8 {
          // Nothing in a VP8 stream describes its colours, so the encoder can go on. The key
          // frame lets a decoder start over with the new description.
          Arc::make_mut(&mut open.stream).color = params.color;
          params.key_frame = true;
        } else {
          self.finish(out)?;
        }
      } else if open.has_input
        && (params.key_frame && !open.encoder.can_force_key_frames()
          || open.has_lost_pace(&self.timeline, &self.plan.settings))
      {
        self.finish(out)?;
      }
    }

    let result = self.submit(frame, params, out);
    self.recover(result, out)
  }

  /// Bring out every packet. The next frame continues the stream when the encoder can do
  /// that, and starts with a key frame otherwise.
  pub fn flush(&mut self, out: &mut dyn Sink<EncodedPacket>) -> Result<(), SessionError> {
    let result = self.drain(out);
    self.recover(result, out)
  }

  /// Switch to another plan. Packets of all earlier frames go to `out`, except where the
  /// running encoder takes the new rates between two frames.
  pub fn reconfigure(
    &mut self,
    plan: EncoderPlan,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if self.plan.settings.frame_rate != plan.settings.frame_rate {
      self.timeline.forget_pace();
    }
    if self.plan.differs_only_in_rate(&plan)
      && let Some(open) = &mut self.open
      && open
        .encoder
        .takes_live_rate(&self.plan.settings, &plan.settings)
    {
      open.set_rate(&self.plan.settings, &plan.settings)?;
      self.plan = plan;
      return Ok(());
    }
    self.finish(out)?;
    self.plan = plan;
    self.hardware_out = 0;
    Ok(())
  }

  /// End the stream: bring out every packet and close the encoder, so that the next frame starts
  /// a new stream with a key frame.
  pub fn finish(&mut self, out: &mut dyn Sink<EncodedPacket>) -> Result<(), SessionError> {
    let result = self.drain(out);
    self.recover(result, out)?;
    self.close();
    Ok(())
  }

  fn close(&mut self) {
    self.open = None;
    self.timeline.restart();
  }

  fn submit(
    &mut self,
    frame: &Frame,
    params: FrameParams,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if self.open.is_none() {
      self.open = Some(self.open_encoder(frame.format(), &params)?);
    }
    let Some(open) = &mut self.open else {
      return Ok(());
    };
    // Before anything can fail, so that a replay includes this frame.
    if let Some(trial) = &mut open.trial {
      let frame = frame
        .shallow_clone()
        .map_err(|error| open.encoder.failed(error))?;
      trial.frames.push((frame, params));
    }
    let settings = &self.plan.settings;
    let slot = self
      .timeline
      .push(params.timestamp, params.duration, settings.frame_rate);
    let mut input = self
      .converter
      .convert(frame, params.color, settings, open.input_format)
      .and_then(|input| open.upload(input))
      .map_err(|error| open.encoder.failed(error))?;
    input.set_pts(slot.position);
    input.set_duration(slot.duration);
    open.send(input, &params, slot, settings, &mut self.timeline, out)
  }

  fn drain(&mut self, out: &mut dyn Sink<EncodedPacket>) -> Result<(), SessionError> {
    let Some(open) = &mut self.open else {
      return Ok(());
    };
    if self.timeline.is_drained() {
      return Ok(());
    }
    open.drain(&self.plan.settings, &mut self.timeline, out)?;
    if open.encoder.capabilities.resumes_after_flush {
      open.context.flush();
    } else {
      self.close();
    }
    Ok(())
  }

  /// If a hardware encoder failed without a single packet, do its work again with the next one,
  /// and in the end in software.
  fn recover(
    &mut self,
    result: Result<(), SessionError>,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    let Err(mut error) = result else {
      return Ok(());
    };
    // Everything the first encoder was given. Those after it get the same, in one go.
    let mut work: Option<(Vec<(Frame, FrameParams)>, bool)> = None;
    loop {
      let failed = self.open.take();
      self.close();
      let Some((encoder, trial)) = failed.and_then(OpenEncoder::end_trial) else {
        return Err(error);
      };
      let Some(hardware) = &self.plan.hardware else {
        return Err(error);
      };
      hardware.gate.failed(&encoder);
      if !hardware.replay {
        return Err(error);
      }
      tracing::warn!(target: "webcodecs", "Encoding again with another encoder: {error}");
      self.hardware_out = trial.position + 1;
      let (frames, draining) = work.get_or_insert((trial.frames, trial.draining));
      match self.replay(frames, *draining, out) {
        Ok(()) => return Ok(()),
        Err(next) => error = next,
      }
    }
  }

  fn replay(
    &mut self,
    frames: &[(Frame, FrameParams)],
    draining: bool,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    for (frame, params) in frames {
      self.submit(frame, *params, out)?;
    }
    if draining { self.drain(out) } else { Ok(()) }
  }

  fn open_encoder(
    &mut self,
    format: AVPixelFormat,
    &FrameParams {
      color, duration, ..
    }: &FrameParams,
  ) -> Result<OpenEncoder, SessionError> {
    let settings = VideoEncoderSettings {
      frame_rate: Some(
        self
          .timeline
          .frame_rate(duration, self.plan.settings.frame_rate),
      ),
      ..self.plan.settings.clone()
    };
    if let Some(hardware) = &self.plan.hardware {
      for (position, encoder) in hardware.encoders.iter().enumerate() {
        if position < self.hardware_out {
          continue;
        }
        let Some(permit) = hardware.gate.admit(encoder) else {
          continue;
        };
        match OpenEncoder::try_open(*encoder, &settings, format, color) {
          Ok(mut open) => {
            open.trial = Some(Trial {
              gate: hardware.gate.clone(),
              position,
              frames: Vec::new(),
              draining: false,
            });
            open.permit = Some(permit);
            return Ok(open);
          }
          // Hardware is a preference, not a demand, and nothing is lost yet. The settings are the
          // same the next time, so it is not asked again.
          Err(error) => {
            tracing::info!(target: "webcodecs", "{} does not open: {error}", encoder.name);
            hardware.gate.refused(encoder, &error);
            self.hardware_out = position + 1;
          }
        }
      }
    }
    let software = self.plan.software;
    OpenEncoder::try_open(software, &settings, format, color).map_err(|error| SessionError::Open {
      encoder: software.name,
      error,
    })
  }
}

impl EncoderCandidate {
  fn failed(&self, error: CodecError) -> SessionError {
    SessionError::Encode {
      encoder: self.name,
      error,
    }
  }

  /// librav1e has no way to ask for a key frame, so it gets a new encoder instead.
  fn can_force_key_frames(&self) -> bool {
    self.backend != EncoderBackend::Rav1e
  }

  /// librav1e gives a record without a sequence header and with a level that is not the one of the
  /// stream. Its key frames have both.
  fn parameter_sets<'a>(&self, context: &'a CodecContext) -> Option<&'a [u8]> {
    context
      .extradata()
      .filter(|_| self.backend != EncoderBackend::Rav1e)
  }

  /// Whether the rate control goes by the durations of the frames. The other encoders count
  /// frames, at the rate they were opened with.
  fn follows_time(&self) -> bool {
    use EncoderBackend::{Aom, Vpx8, Vpx9, X264};
    matches!(self.backend, X264 | Vpx8 | Vpx9 | Aom)
  }

  /// Whether the encoder can go from the rates of `old` to those of `new` between two frames, and
  /// the stream follows within about a second.
  fn takes_live_rate(&self, old: &VideoEncoderSettings, new: &VideoEncoderSettings) -> bool {
    let same_bit_rate = old.rate_control == new.rate_control;
    match self.backend {
      EncoderBackend::X264 => true,
      // At a variable rate VP8 gets neither to another bit rate nor to another frame rate.
      EncoderBackend::Vpx8 if !new.holds_rate() => false,
      _ if self.follows_time() => same_bit_rate || self.capabilities.live_rate,
      _ => {
        self.capabilities.live_rate
          && (self.capabilities.live_frame_rate
            || old.encoder_frame_rate() == new.encoder_frame_rate())
      }
    }
  }

  /// Frames a working hardware encoder may hold back before its first packet.
  fn longest_silence(&self, settings: &VideoEncoderSettings) -> usize {
    match (self.backend, settings.realtime) {
      // Packets come when they are ready, not with their frame, and an application may hand over
      // a burst of frames before the first one is.
      (EncoderBackend::MediaFoundation, true) => 16,
      (_, true) => 5,
      // Up to 25 surfaces in flight for the lookahead of NVENC, 16 in the queue of AMF.
      (EncoderBackend::Nvenc | EncoderBackend::Amf | EncoderBackend::MediaFoundation, false) => 32,
      (_, false) => 16,
    }
  }
}

/// The time until the first packet of a hardware encoder. Some open without an error and
/// then never return anything.
struct Trial {
  gate: Arc<dyn HardwareGate>,
  /// The place of the encoder in the plan.
  position: usize,
  /// Everything it was given.
  frames: Vec<(Frame, FrameParams)>,
  draining: bool,
}

struct OpenEncoder {
  encoder: EncoderCandidate,
  context: CodecContext,
  /// The format of the frames the encoder, or its upload, takes.
  input_format: AVPixelFormat,
  frames: Option<HwFrameContext>,
  /// The frame rate it was opened with.
  frame_rate: AVRational,
  /// Only for x264 with a bit rate.
  x264_rate: Option<X264Rate>,
  stream: Arc<StreamInfo>,
  /// Packets since the last key frame, for encoders that do not tell the layer.
  layer_index: usize,
  has_input: bool,
  trial: Option<Trial>,
  permit: Option<HardwarePermit>,
}

impl OpenEncoder {
  /// The encoder of a trial that is still on.
  fn end_trial(self) -> Option<(EncoderCandidate, Trial)> {
    Some((self.encoder, self.trial?))
  }

  fn try_open(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
  ) -> CodecResult<Self> {
    // There is another encoder to try when this one does not open.
    let _quiet = encoder.backend.is_hardware().then(QuietLog::start);
    let result = Self::try_open_with(encoder, settings, format, color, None);
    if result.is_err() && encoder.backend == EncoderBackend::Vaapi {
      let low_power = Some(options::vaapi_low_power());
      return Self::try_open_with(encoder, settings, format, color, low_power);
    }
    result
  }

  fn try_open_with(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
    more: Option<EncoderOption>,
  ) -> CodecResult<Self> {
    let input_format = encoder.input_format(settings.pixel_format(), format);

    let mut context = CodecContext::new_encoder_by_name(encoder.name)?;
    let rate = encoder.frame_rate(settings);
    unsafe {
      let ctx = context.as_mut_ptr();
      ffctx_set_width(ctx, settings.width as i32);
      ffctx_set_height(ctx, settings.height as i32);
      ffctx_set_pix_fmt(ctx, input_format.as_raw());
      ffctx_set_framerate(ctx, rate.num, rate.den);
      let AVRational { num, den } = AVRational::MICROSECONDS;
      ffctx_set_time_base(ctx, num, den);
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let mut given = options::options(&encoder, settings, color, cores);
    given.extend(more);
    options::apply(&mut context, &encoder, &given)?;
    let frames = if encoder.backend == EncoderBackend::Vaapi {
      Some(attach_surfaces(&mut context, settings)?)
    } else {
      None
    };
    context.open()?;
    let x264_rate = match options::target_rate(settings) {
      Some(bit_rate) if encoder.backend == EncoderBackend::X264 => {
        // x264 keeps the peak at the bit rate by itself.
        unsafe { ffctx_set_rc_max_rate(context.as_mut_ptr(), x264_rate::MOST_BITS as i64) };
        Some(X264Rate::new(rate.as_f64(), bit_rate))
      }
      _ => None,
    };
    tracing::debug!(
      target: "webcodecs",
      "Opened {} for {:?} {}x{}", encoder.name, settings.codec, settings.width, settings.height
    );

    Ok(Self {
      stream: Arc::new(StreamInfo {
        color,
        extradata: encoder.parameter_sets(&context).map(<[u8]>::to_vec),
      }),
      encoder,
      context,
      input_format,
      frames,
      frame_rate: settings.frame_rate_or_default(),
      x264_rate,
      layer_index: 0,
      has_input: false,
      trial: None,
      permit: None,
    })
  }

  /// Whether the frames come at another rate than this encoder counts with.
  fn has_lost_pace(&self, timeline: &Timeline, settings: &VideoEncoderSettings) -> bool {
    matches!(
      self.encoder.backend,
      EncoderBackend::X265 | EncoderBackend::Rav1e
    ) && settings.rate_control != RateControl::Quantizer
      && timeline
        .measured_duration()
        .is_some_and(|duration| !is_close(duration, frame_time(self.frame_rate)))
  }

  fn set_rate(
    &mut self,
    old: &VideoEncoderSettings,
    settings: &VideoEncoderSettings,
  ) -> Result<(), SessionError> {
    // x264 gets its rates with every frame.
    if self.encoder.backend == EncoderBackend::X264
      || self.encoder.follows_time() && old.rate_control == settings.rate_control
    {
      return Ok(());
    }
    let rate = self.encoder.frame_rate(settings);
    unsafe { ffctx_set_framerate(self.context.as_mut_ptr(), rate.num, rate.den) };
    options::apply(
      &mut self.context,
      &self.encoder,
      &options::rate_options(settings),
    )
    .map_err(|error| self.encoder.failed(error))
  }

  fn upload(&self, frame: Frame) -> CodecResult<Frame> {
    match &self.frames {
      Some(frames) => frames.upload_frame(&frame),
      None => Ok(frame),
    }
  }

  fn send(
    &mut self,
    mut frame: Frame,
    params: &FrameParams,
    slot: Slot,
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if let Some(x264) = &mut self.x264_rate
      && let Some(target) = options::target_rate(settings)
    {
      let FrameRate {
        bit_rate,
        buffer_size,
      } = x264.next(target, options::x264_buffer(settings), slot);
      let ctx = self.context.as_mut_ptr();
      unsafe {
        ffctx_set_bit_rate(ctx, bit_rate);
        ffctx_set_rc_buffer_size(ctx, buffer_size);
      }
    }
    self
      .prepare(&mut frame, params, settings)
      .map_err(|error| self.encoder.failed(error))?;
    self.has_input = true;
    self.exchange(Some(&frame), settings, timeline, out)?;
    if let Some(trial) = &self.trial {
      let frames = trial.frames.len();
      if frames >= self.encoder.longest_silence(settings) {
        return Err(SessionError::Silent {
          encoder: self.encoder.name,
          frames,
        });
      }
    }
    Ok(())
  }

  /// Set everything on the frame that the encoder reads besides its samples and times. A
  /// decoded frame still carries the picture type and quality it was coded with.
  fn prepare(
    &mut self,
    frame: &mut Frame,
    params: &FrameParams,
    settings: &VideoEncoderSettings,
  ) -> CodecResult<()> {
    frame.set_pict_type(if params.key_frame {
      AVPictureType::I
    } else {
      AVPictureType::None
    });
    frame.set_color_primaries(params.color.primaries);
    frame.set_color_trc(params.color.transfer);
    frame.set_colorspace(params.color.matrix);
    frame.set_color_range(params.color.range);
    frame.set_quality(0);
    if settings.rate_control != RateControl::Quantizer {
      return Ok(());
    }
    let q_index = matches!(settings.codec, VideoCodec::Vp9 | VideoCodec::Av1);
    let quantizer =
      i32::from(
        params
          .quantizer
          .unwrap_or(if q_index { DEFAULT_Q_INDEX } else { DEFAULT_QP }),
      );
    match self.encoder.capabilities.frame_quantizer {
      FrameQuantizer::FrameQp => frame.set_quality((quantizer + 1) * FF_QP2LAMBDA),
      FrameQuantizer::RegionOfInterest => {
        let range = 51 + 6 * (i32::from(settings.bit_depth) - 8);
        frame.add_quantizer_offset(quantizer - ROI_BASE_QP, range)?;
      }
      FrameQuantizer::MaxQuantizer => unsafe {
        ffctx_set_qmax(self.context.as_mut_ptr(), vp9_max_quantizer(quantizer));
      },
      FrameQuantizer::Unsupported => {}
    }
    Ok(())
  }

  fn drain(
    &mut self,
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if let Some(trial) = &mut self.trial {
      trial.draining = true;
    }
    self.exchange(None, settings, timeline, out)?;
    if let Some(trial) = &self.trial {
      return Err(SessionError::Silent {
        encoder: self.encoder.name,
        frames: trial.frames.len(),
      });
    }
    Ok(())
  }

  /// Send a frame, or the end of the stream, and take all packets that are ready.
  fn exchange(
    &mut self,
    frame: Option<&Frame>,
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut dyn Sink<EncodedPacket>,
  ) -> Result<(), SessionError> {
    loop {
      let sent = self
        .context
        .send_frame(frame)
        .map_err(|error| self.encoder.failed(error))?;
      let mut received = false;
      while let Some(packet) = self
        .context
        .receive_packet()
        .map_err(|error| self.encoder.failed(error))?
      {
        received = true;
        self.take(packet, settings, timeline, out);
      }
      if sent {
        return Ok(());
      }
      if !received {
        return Err(self.encoder.failed(CodecError::InvalidState(
          "neither accepts a frame nor returns a packet".into(),
        )));
      }
    }
  }

  fn take(
    &mut self,
    mut packet: Packet,
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut dyn Sink<EncodedPacket>,
  ) {
    if let Some(trial) = self.trial.take() {
      trial.gate.succeeded(&self.encoder);
    }
    let Some(times) = timeline.take(packet.pts(), packet.dts()) else {
      tracing::warn!(target: "webcodecs", "{} returned a packet without a frame", self.encoder.name);
      return;
    };
    packet.set_pts(times.timestamp);
    packet.set_dts(times.decode_timestamp);
    packet.set_duration(times.duration.unwrap_or(0));

    if packet.is_key() {
      self.layer_index = 0;
      // Some encoders only know their parameter sets now, or change them.
      let extradata = packet
        .new_extradata()
        .or_else(|| self.encoder.parameter_sets(&self.context));
      if extradata != self.stream.extradata.as_deref() {
        self.stream = Arc::new(StreamInfo {
          color: self.stream.color,
          extradata: extradata.map(<[u8]>::to_vec),
        });
      }
    }
    let layers = settings.temporal_layers;
    let temporal_layer = (layers > 1).then(|| {
      packet
        .string_metadata("temporal_id")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| temporal_layer_at(self.layer_index, layers))
    });
    self.layer_index += 1;

    out.push(EncodedPacket {
      packet,
      timestamp: times.timestamp,
      duration: times.duration,
      temporal_layer,
      stream: self.stream.clone(),
    });
  }
}

/// `AVFrame.quality` is a lambda.
const FF_QP2LAMBDA: i32 = 118;

/// The layer of the packet at `index` after a key frame: 0 1 0 1 with two layers, 0 2 1 2 with
/// three.
fn temporal_layer_at(index: usize, layers: u8) -> u8 {
  let pattern: &[u8] = match layers {
    2 => &[0, 1],
    3 => &[0, 2, 1, 2],
    _ => &[0],
  };
  pattern[index % pattern.len()]
}

/// The maximum quantizer of libvpx, in steps of 4 q indexes, that makes it use this q index,
/// rounded up like in Chromium.
///
/// libvpx only follows it up to 220. From a larger maximum it goes down again, in key frames as
/// far as 184: more bytes for a larger quantizer.
fn vp9_max_quantizer(q_index: i32) -> i32 {
  (q_index.min(220) + 3) / 4
}

/// Give a VAAPI encoder, which only reads surfaces of its device, a pool of them to upload into.
/// The other encoders copy frames from memory to their device themselves, so a pool would add a
/// second copy.
fn attach_surfaces(
  context: &mut CodecContext,
  settings: &VideoEncoderSettings,
) -> CodecResult<HwFrameContext> {
  let device = HwDeviceContext::new(AVHWDeviceType::Vaapi)?;
  let frames = HwFrameContext::new(
    &device,
    HwFrameConfig {
      width: settings.width,
      height: settings.height,
      sw_format: AVPixelFormat::Nv12,
      hw_format: None,
      // Grows with the surfaces the encoder holds.
      pool_size: 0,
    },
  )?;
  context.set_hw_frames(frames.clone());
  context.set_hw_device(device);
  Ok(frames)
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex;
  use std::sync::atomic::{AtomicUsize, Ordering};

  use super::*;
  use crate::codec::encoder::settings::test_settings;
  use crate::ffi::{AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic};

  const CODECS: [VideoCodec; 5] = [
    VideoCodec::H264,
    VideoCodec::Hevc,
    VideoCodec::Vp8,
    VideoCodec::Vp9,
    VideoCodec::Av1,
  ];

  fn plan(settings: VideoEncoderSettings) -> EncoderPlan {
    EncoderPlan {
      software: EncoderCandidate::software(&settings).unwrap(),
      settings,
      hardware: None,
    }
  }

  /// A gradient that moves with `index`.
  fn picture(index: usize) -> Frame {
    let mut frame = Frame::new_video(320, 192, AVPixelFormat::Yuv420p).unwrap();
    for plane in 0..3 {
      let stride = frame.linesize(plane) as usize;
      for (offset, byte) in frame.plane_data_mut(plane).unwrap().iter_mut().enumerate() {
        *byte = ((offset % stride) * 3 + offset / stride * 2 + index * 5) as u8;
      }
    }
    frame
  }

  fn at(index: usize) -> FrameParams {
    FrameParams {
      timestamp: index as i64 * 40_000,
      ..Default::default()
    }
  }

  fn encode_all(
    session: &mut EncoderSession,
    frames: std::ops::Range<usize>,
  ) -> Vec<EncodedPacket> {
    let mut out = Vec::new();
    for index in frames {
      session
        .encode(&picture(index), at(index), &mut out)
        .unwrap();
    }
    out
  }

  fn timestamps(packets: &[EncodedPacket]) -> Vec<i64> {
    let mut timestamps: Vec<i64> = packets.iter().map(|p| p.timestamp / 40_000).collect();
    timestamps.sort_unstable();
    timestamps
  }

  fn keys(packets: &[EncodedPacket]) -> Vec<i64> {
    let keys = packets.iter().filter(|p| p.packet.is_key());
    keys.map(|p| p.timestamp / 40_000).collect()
  }

  #[test]
  fn realtime_returns_each_frame_at_once() {
    for codec in CODECS {
      let mut session = EncoderSession::new(plan(test_settings(codec)));
      // rav1e holds 13 frames back.
      let delayed = session.plan.software.backend == EncoderBackend::Rav1e;
      for index in 0..3 {
        let packets = encode_all(&mut session, index..index + 1);
        let expected = if delayed { vec![] } else { vec![index as i64] };
        assert_eq!(timestamps(&packets), expected, "{codec:?}");
      }
    }
  }

  #[test]
  fn key_frames_come_exactly_when_asked_for() {
    for codec in CODECS {
      for realtime in [true, false] {
        let mut settings = test_settings(codec);
        settings.realtime = realtime;
        let mut session = EncoderSession::new(plan(settings));
        let mut out = Vec::new();
        for index in 0..12 {
          let mut params = at(index);
          params.key_frame = [3, 4, 9].contains(&index);
          session.encode(&picture(index), params, &mut out).unwrap();
        }
        session.flush(&mut out).unwrap();
        assert_eq!(keys(&out), [0, 3, 4, 9], "{codec:?} {realtime}");
      }
    }
  }

  #[test]
  fn reconfigure_returns_every_earlier_frame() {
    for codec in CODECS {
      let mut settings = test_settings(codec);
      settings.realtime = false;
      let mut session = EncoderSession::new(plan(settings.clone()));
      let mut out = encode_all(&mut session, 0..8);
      (settings.width, settings.height) = (160, 96);
      session.reconfigure(plan(settings), &mut out).unwrap();
      assert_eq!(timestamps(&out), (0..8).collect::<Vec<_>>(), "{codec:?}");
      let mut after = encode_all(&mut session, 8..12);
      session.flush(&mut after).unwrap();
      assert_eq!(timestamps(&after), (8..12).collect::<Vec<_>>(), "{codec:?}");
      assert_eq!(keys(&after), [8], "{codec:?}");
    }
  }

  #[test]
  fn x264_changes_its_rate_without_a_key_frame() {
    let mut settings = test_settings(VideoCodec::H264);
    let mut session = EncoderSession::new(plan(settings.clone()));
    let mut out = encode_all(&mut session, 0..5);
    settings.rate_control = RateControl::Variable(100_000);
    session.reconfigure(plan(settings), &mut out).unwrap();
    out.extend(encode_all(&mut session, 5..10));
    assert_eq!(keys(&out), [0]);
  }

  #[test]
  fn flush_keeps_an_encoder_with_nothing_inside() {
    for codec in CODECS {
      let mut session = EncoderSession::new(plan(test_settings(codec)));
      let mut out = encode_all(&mut session, 0..3);
      session.flush(&mut out).unwrap();
      session.flush(&mut out).unwrap();
      out.extend(encode_all(&mut session, 3..6));
      assert_eq!(keys(&out), [0], "{codec:?}");
    }
  }

  #[test]
  fn decode_times_rise_over_a_flush_of_reordered_frames() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.realtime = false;
    let mut session = EncoderSession::new(plan(settings));
    let mut out = encode_all(&mut session, 0..9);
    session.flush(&mut out).unwrap();
    out.extend(encode_all(&mut session, 9..18));
    session.flush(&mut out).unwrap();
    assert_eq!(timestamps(&out), (0..18).collect::<Vec<_>>());
    let presentation: Vec<i64> = out.iter().map(|p| p.packet.pts()).collect();
    assert!(!presentation.is_sorted(), "no B-frames, nothing tested");
    assert!(
      out
        .windows(2)
        .all(|p| p[0].packet.dts() < p[1].packet.dts())
    );
    assert!(out.iter().all(|p| p.packet.dts() <= p.packet.pts()));
  }

  #[test]
  fn decode_times_are_right_when_x265_gets_one_frame_at_a_time() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.realtime = false;
    let mut session = EncoderSession::new(plan(settings));
    let mut out = Vec::new();
    for index in 0..12 {
      out.extend(encode_all(&mut session, index..index + 1));
      session.flush(&mut out).unwrap();
    }
    assert_eq!(out.len(), 12);
    assert!(out.iter().all(|p| p.packet.dts() == p.packet.pts()));
  }

  #[test]
  fn a_new_colour_starts_a_new_stream() {
    let hdr = ColorTags {
      primaries: AVColorPrimaries::Bt2020,
      transfer: AVColorTransferCharacteristic::Smpte2084,
      matrix: AVColorSpace::Bt2020Ncl,
      range: AVColorRange::Mpeg,
    };
    for codec in CODECS {
      let mut settings = test_settings(codec);
      settings.realtime = false;
      let mut session = EncoderSession::new(plan(settings));
      let mut out = encode_all(&mut session, 0..4);
      for index in 4..8 {
        let params = FrameParams {
          color: hdr,
          ..at(index)
        };
        session.encode(&picture(index), params, &mut out).unwrap();
      }
      session.flush(&mut out).unwrap();
      assert_eq!(keys(&out), [0, 4], "{codec:?}");
      for packet in &out {
        let expected = if packet.timestamp < 4 * 40_000 {
          ColorTags::default()
        } else {
          hdr
        };
        assert_eq!(packet.stream.color, expected, "{codec:?}");
      }
    }
  }

  #[test]
  fn layers_follow_the_pattern_and_restart_at_key_frames() {
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
      for (layers, expected) in [(2, [0, 1, 0, 1, 0, 0, 1, 0]), (3, [0, 2, 1, 2, 0, 0, 2, 1])] {
        let mut settings = test_settings(codec);
        settings.temporal_layers = layers;
        let mut session = EncoderSession::new(plan(settings));
        let mut out = Vec::new();
        for index in 0..8 {
          let mut params = at(index);
          params.key_frame = index == 5;
          session.encode(&picture(index), params, &mut out).unwrap();
        }
        let ids: Vec<u8> = out.iter().map(|p| p.temporal_layer.unwrap()).collect();
        assert_eq!(ids, expected, "{codec:?}");
      }
    }
  }

  #[test]
  fn quantizers_change_the_size_frame_by_frame() {
    for (codec, coarse) in [
      (VideoCodec::H264, 48),
      (VideoCodec::Hevc, 48),
      (VideoCodec::Vp9, 240),
    ] {
      let mut settings = test_settings(codec);
      settings.rate_control = RateControl::Quantizer;
      let mut session = EncoderSession::new(plan(settings));
      let mut out = Vec::new();
      for index in 0..6 {
        let params = FrameParams {
          key_frame: true,
          quantizer: Some(if index % 2 == 0 { 10 } else { coarse }),
          ..at(index)
        };
        session.encode(&picture(index), params, &mut out).unwrap();
      }
      for pair in out.chunks(2) {
        assert!(
          pair[0].packet.size() > 3 * pair[1].packet.size(),
          "{codec:?}"
        );
      }
    }
  }

  #[test]
  fn quantizers_map_to_libvpx_like_in_chromium() {
    let mapped = [0, 1, 4, 5, 216, 217, 220, 221, 255].map(vp9_max_quantizer);
    assert_eq!(mapped, [0, 1, 1, 2, 54, 55, 55, 55, 55]);
  }

  #[derive(Default)]
  struct CountingGate {
    permits: Arc<AtomicUsize>,
    succeeded: AtomicUsize,
    refused: AtomicUsize,
    failed: AtomicUsize,
    closed: bool,
    /// The names of the encoders that were admitted.
    admitted: Mutex<Vec<&'static str>>,
  }

  struct CountedPermit(Arc<AtomicUsize>);

  impl Drop for CountedPermit {
    fn drop(&mut self) {
      self.0.fetch_sub(1, Ordering::SeqCst);
    }
  }

  impl HardwareGate for CountingGate {
    fn admit(&self, encoder: &EncoderCandidate) -> Option<HardwarePermit> {
      if self.closed {
        return None;
      }
      self.admitted.lock().unwrap().push(encoder.name);
      // One at a time: a slot has to be free again before the next encoder is tried.
      assert_eq!(count(&self.permits), 0);
      self.permits.fetch_add(1, Ordering::SeqCst);
      Some(Box::new(CountedPermit(self.permits.clone())))
    }
    fn refused(&self, _: &EncoderCandidate, _: &CodecError) {
      self.refused.fetch_add(1, Ordering::SeqCst);
    }
    fn succeeded(&self, _: &EncoderCandidate) {
      self.succeeded.fetch_add(1, Ordering::SeqCst);
    }
    fn failed(&self, _: &EncoderCandidate) {
      self.failed.fetch_add(1, Ordering::SeqCst);
    }
  }

  /// "Hardware" that is really x264 with its default lookahead, which stays silent for the
  /// first 40 frames.
  fn silent_hardware(realtime: bool, replay: bool) -> (EncoderPlan, Arc<CountingGate>) {
    let mut settings = test_settings(VideoCodec::H264);
    settings.realtime = realtime;
    let mut plan = plan(settings);
    let gate = Arc::new(CountingGate::default());
    let mut encoder = plan.software;
    encoder.backend = EncoderBackend::V4l2m2m;
    encoder.capabilities.live_rate = false;
    plan.hardware = Some(HardwarePlan {
      encoders: vec![encoder],
      gate: gate.clone(),
      replay,
    });
    (plan, gate)
  }

  fn count(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::SeqCst)
  }

  #[test]
  fn silent_hardware_is_replaced_and_its_frames_keep_their_options() {
    let (plan, gate) = silent_hardware(true, true);
    let mut session = EncoderSession::new(plan);
    let mut out = Vec::new();
    for index in 0..4 {
      let mut params = at(index);
      params.key_frame = index == 2;
      params.duration = Some(1_000 + index as i64);
      session.encode(&picture(index), params, &mut out).unwrap();
    }
    assert!(out.is_empty());
    assert_eq!(count(&gate.permits), 1);
    session.encode(&picture(4), at(4), &mut out).unwrap();
    assert_eq!(timestamps(&out), [0, 1, 2, 3, 4]);
    assert_eq!(keys(&out), [0, 2]);
    assert_eq!(out[3].duration, Some(1_003));
    let name = session.open.as_ref().map(|open| open.encoder.name);
    assert_eq!(name, Some("libx264"));
    assert_eq!((count(&gate.permits), count(&gate.failed)), (0, 1));

    // The next frames go to the software encoder at once.
    out = encode_all(&mut session, 5..6);
    assert_eq!(timestamps(&out), [5]);
    assert_eq!(count(&gate.failed), 1);
  }

  #[test]
  fn silent_hardware_without_replay_is_an_error() {
    let (plan, gate) = silent_hardware(true, false);
    let mut session = EncoderSession::new(plan);
    let mut out = Vec::new();
    let error = (0..5)
      .map(|index| session.encode(&picture(index), at(index), &mut out))
      .find_map(Result::err)
      .unwrap();
    assert!(error.to_string().contains("silent failure after 5 frames"));
    assert_eq!((count(&gate.permits), count(&gate.failed)), (0, 1));
  }

  #[test]
  fn hardware_that_answers_a_flush_has_proven_itself() {
    let (plan, gate) = silent_hardware(false, true);
    let mut session = EncoderSession::new(plan);
    let mut out = encode_all(&mut session, 0..4);
    assert!(out.is_empty());
    session.flush(&mut out).unwrap();
    assert_eq!(timestamps(&out), [0, 1, 2, 3]);
    assert_eq!((count(&gate.succeeded), count(&gate.failed)), (1, 0));
  }

  #[test]
  fn hardware_that_does_not_open_or_is_not_admitted_leaves_it_to_software() {
    for closed in [false, true] {
      let (mut plan, _) = silent_hardware(true, true);
      let gate = Arc::new(CountingGate {
        closed,
        ..Default::default()
      });
      let hardware = plan.hardware.as_mut().unwrap();
      hardware.gate = gate.clone();
      hardware.encoders[0].name = "no_such_encoder";
      let mut session = EncoderSession::new(plan);
      let out = encode_all(&mut session, 0..2);
      assert_eq!(timestamps(&out), [0, 1]);
      assert_eq!((count(&gate.permits), count(&gate.failed)), (0, 0));
      assert_eq!(count(&gate.refused), usize::from(!closed));
    }
  }

  /// Three candidates: one that does not open, one that stays silent, one that works.
  fn three_encoders() -> (EncoderPlan, Arc<CountingGate>) {
    let (mut plan, gate) = silent_hardware(true, true);
    let hardware = plan.hardware.as_mut().unwrap();
    let silent = hardware.encoders[0];
    let mut missing = silent;
    missing.name = "no_such_encoder";
    // With the options for x264 it is as fast as the software encoder it is.
    let working = plan.software;
    hardware.encoders = vec![missing, silent, working];
    (plan, gate)
  }

  #[test]
  fn each_encoder_that_fails_makes_room_for_the_next() {
    let (plan, gate) = three_encoders();
    let mut session = EncoderSession::new(plan);
    let mut out = Vec::new();
    for index in 0..4 {
      let mut params = at(index);
      params.key_frame = index == 2;
      session.encode(&picture(index), params, &mut out).unwrap();
    }
    assert!(out.is_empty());
    assert_eq!(count(&gate.permits), 1);
    out = encode_all(&mut session, 4..6);
    assert_eq!(timestamps(&out), [0, 1, 2, 3, 4, 5]);
    assert_eq!(keys(&out), [0, 2]);
    assert_eq!(
      *gate.admitted.lock().unwrap(),
      ["no_such_encoder", "libx264", "libx264"]
    );
    assert_eq!(count(&gate.refused), 1);
    assert_eq!((count(&gate.failed), count(&gate.succeeded)), (1, 1));
    // The third one still is hardware and keeps its slot until it is closed.
    assert_eq!(count(&gate.permits), 1);
    session.finish(&mut out).unwrap();
    assert_eq!(count(&gate.permits), 0);

    // What failed is not tried again, until the configuration changes.
    encode_all(&mut session, 6..7);
    assert_eq!(gate.admitted.lock().unwrap().len(), 4);
    let (mut plan, _) = three_encoders();
    plan.hardware.as_mut().unwrap().gate = gate.clone();
    plan.settings.width = 160;
    session.reconfigure(plan, &mut out).unwrap();
    encode_all(&mut session, 7..8);
    assert_eq!(gate.admitted.lock().unwrap().len(), 6);
  }

  #[test]
  fn no_frame_is_lost_when_an_encoder_fails_during_the_replay() {
    let (mut plan, gate) = silent_hardware(false, true);
    let hardware = plan.hardware.as_mut().unwrap();
    // The first may be silent for 32 frames and the second for 16, so that one fails in the
    // middle of the replay.
    let mut patient = hardware.encoders[0];
    patient.backend = EncoderBackend::Amf;
    hardware.encoders.insert(0, patient);
    let mut session = EncoderSession::new(plan);
    let out = encode_all(&mut session, 0..32);
    assert_eq!(timestamps(&out), (0..32).collect::<Vec<_>>());
    assert_eq!(keys(&out), [0]);
    assert_eq!((count(&gate.permits), count(&gate.failed)), (0, 2));
  }

  #[test]
  fn a_dropped_session_gives_its_slot_back() {
    let (plan, gate) = silent_hardware(true, true);
    let mut session = EncoderSession::new(plan);
    encode_all(&mut session, 0..2);
    assert_eq!(count(&gate.permits), 1);
    drop(session);
    assert_eq!(count(&gate.permits), 0);
    assert_eq!((count(&gate.succeeded), count(&gate.failed)), (0, 0));
  }

  /// Whether the running encoder takes another bit rate, and another frame rate.
  fn live(backend: EncoderBackend, patched: bool, settings: &VideoEncoderSettings) -> [bool; 2] {
    let mut encoder = EncoderCandidate::software(&test_settings(VideoCodec::H264)).unwrap();
    encoder.backend = backend;
    encoder.capabilities.live_rate = patched;
    let mut bitrate = settings.clone();
    bitrate.rate_control = match settings.rate_control {
      RateControl::Constant(_) => RateControl::Constant(100_000),
      _ => RateControl::Variable(100_000),
    };
    let mut frame_rate = settings.clone();
    frame_rate.frame_rate = Some(AVRational::new(60, 1));
    [bitrate, frame_rate].map(|new| encoder.takes_live_rate(settings, &new))
  }

  #[test]
  fn encoders_go_on_with_new_rates_where_they_reach_them() {
    use EncoderBackend::{Aom, Vpx8, Vpx9, X264, X265};
    let mut settings = test_settings(VideoCodec::Vp9);
    for patched in [false, true] {
      for realtime in [false, true] {
        settings.realtime = realtime;
        settings.rate_control = RateControl::Variable(500_000);
        assert_eq!(live(X264, patched, &settings), [true, true]);
        assert_eq!(live(X265, false, &settings), [false, false]);
        assert_eq!(live(Vpx8, patched, &settings), [false, false]);
        assert_eq!(live(Vpx9, patched, &settings), [patched, true]);
        settings.rate_control = RateControl::Constant(500_000);
        assert_eq!(live(Vpx8, patched, &settings), [patched, true]);
        assert_eq!(live(Vpx9, patched, &settings), [patched, true]);
        assert_eq!(live(Aom, patched, &settings), [patched, true]);
      }
    }
  }

  #[test]
  fn nvenc_takes_a_bitrate_but_no_frame_rate_between_two_frames() {
    let old = test_settings(VideoCodec::H264);
    let mut bitrate = old.clone();
    bitrate.rate_control = RateControl::Variable(100_000);
    let mut frame_rate = bitrate.clone();
    frame_rate.frame_rate = Some(AVRational::new(60, 1));
    let mut encoder = EncoderCandidate::software(&old).unwrap();
    encoder.backend = EncoderBackend::Nvenc;
    encoder.capabilities.live_frame_rate = false;
    assert!(encoder.takes_live_rate(&old, &bitrate));
    assert!(!encoder.takes_live_rate(&old, &frame_rate));
    encoder.capabilities.live_frame_rate = true;
    assert!(encoder.takes_live_rate(&old, &frame_rate));
  }

  /// An uploaded frame is a new one that has nothing but samples.
  #[test]
  fn an_uploaded_frame_gets_everything_encode_asked_for() {
    let settings = test_settings(VideoCodec::H264);
    let software = EncoderCandidate::software(&settings).unwrap();
    let color = ColorTags {
      primaries: AVColorPrimaries::Bt709,
      transfer: AVColorTransferCharacteristic::Bt709,
      matrix: AVColorSpace::Bt709,
      range: AVColorRange::Mpeg,
    };
    let mut open =
      OpenEncoder::try_open(software, &settings, AVPixelFormat::Yuv420p, color).unwrap();
    let mut uploaded = picture(0);
    let params = FrameParams {
      key_frame: true,
      color,
      ..at(0)
    };
    open.prepare(&mut uploaded, &params, &settings).unwrap();
    assert_eq!(uploaded.pict_type(), AVPictureType::I);
    assert_eq!(uploaded.color_primaries(), color.primaries);
    assert_eq!(uploaded.color_trc(), color.transfer);
    assert_eq!(uploaded.colorspace(), color.matrix);
    assert_eq!(uploaded.color_range(), color.range);
  }
}
