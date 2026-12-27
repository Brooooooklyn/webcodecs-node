//! One FFmpeg encoder that is open: frames in, packets out.

use std::sync::Arc;

use crate::codec::{
  CodecContext, CodecError, CodecResult, Frame, HwDeviceContext, HwFrameContext, Packet, Sink,
  media_foundation,
};
use crate::ffi::accessors::{
  ffctx_set_bit_rate, ffctx_set_framerate, ffctx_set_height, ffctx_set_pix_fmt, ffctx_set_qmax,
  ffctx_set_rc_buffer_size, ffctx_set_rc_max_rate, ffctx_set_time_base, ffctx_set_width,
};
use crate::ffi::log::QuietLog;
use crate::ffi::{AVHWDeviceType, AVPixelFormat, AVRational};

use super::backend::{EncoderBackend, EncoderCandidate, FrameQuantizer};
use super::options::{self, BASE_QP, DEFAULT_Q_INDEX, DEFAULT_QP, EncoderOption};
use super::session::{EncodedPacket, HardwareGate, HardwarePermit, SessionError, StreamInfo};
use super::settings::{ColorTags, FrameParams, RateControl, VideoCodec, VideoEncoderSettings};
use super::timeline::{Slot, Timeline, frame_time, is_close};
use super::x264_rate::{self, FrameRate, X264Rate};

impl EncoderCandidate {
  pub(super) fn failed(&self, error: CodecError) -> SessionError {
    SessionError::Encode {
      encoder: self.name,
      error,
    }
  }

  /// librav1e has no way to ask for a key frame, so it gets a new encoder instead.
  pub(super) fn can_force_key_frames(&self) -> bool {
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
  pub(super) fn takes_live_rate(
    &self,
    old: &VideoEncoderSettings,
    new: &VideoEncoderSettings,
  ) -> bool {
    let same_bit_rate = old.rate_control == new.rate_control;
    match self.backend {
      EncoderBackend::X264 => true,
      // At a variable rate VP8 gets neither to another bit rate nor to another frame rate.
      EncoderBackend::Vpx8 if !new.holds_rate() => false,
      // Quality mode enables rc-lookahead on NVENC; FFmpeg's live reconfigure resets NVENC
      // without draining queued surfaces, stranding lookahead surfaces until send_frame and
      // receive_packet both return EAGAIN. Keep the open session only when neither rate changed.
      EncoderBackend::Nvenc if !old.realtime || !new.realtime => {
        old.realtime == new.realtime && same_bit_rate && old.frame_rate == new.frame_rate
      }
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
pub(super) struct Trial {
  pub(super) gate: Arc<dyn HardwareGate>,
  /// The place of the encoder in the plan.
  pub(super) position: usize,
  /// Everything it was given.
  pub(super) frames: Vec<(Frame, FrameParams)>,
  pub(super) draining: bool,
}

/// An encoder that was closed, for the next one of the same stream.
pub(super) struct ClosedEncoder {
  pub(super) encoder: EncoderCandidate,
  settings: VideoEncoderSettings,
  stream: Arc<StreamInfo>,
  /// Its slot, which is kept when the next frame follows at once.
  pub(super) permit: Option<HardwarePermit>,
}

pub(super) struct OpenEncoder {
  pub(super) encoder: EncoderCandidate,
  pub(super) context: CodecContext,
  /// The format of the frames the encoder, or its upload, takes.
  pub(super) input_format: AVPixelFormat,
  frames: Option<HwFrameContext>,
  /// What it was opened with.
  settings: VideoEncoderSettings,
  /// Only for x264 with a bit rate.
  x264_rate: Option<X264Rate>,
  pub(super) stream: Arc<StreamInfo>,
  /// `stream` has the parameter sets of an encoder before this one.
  continues_stream: bool,
  /// Packets since the last key frame, for encoders that do not tell the layer.
  layer_index: usize,
  pub(super) has_input: bool,
  pub(super) trial: Option<Trial>,
  pub(super) permit: Option<HardwarePermit>,
}

impl OpenEncoder {
  /// The encoder of a trial that is still on.
  pub(super) fn end_trial(self) -> Option<(EncoderCandidate, Trial)> {
    Some((self.encoder, self.trial?))
  }

  pub(super) fn close(self) -> ClosedEncoder {
    ClosedEncoder {
      encoder: self.encoder,
      settings: self.settings,
      stream: self.stream,
      permit: self.permit,
    }
  }

  /// Go on with the description of the encoder before this one if the pictures decode with it: a file
  /// may have no place for another one.
  ///
  /// Only x265 needs this. It counts frames, so it has to know the real rates, and is left to put
  /// them into parameter sets that nobody gets to see.
  pub(super) fn continue_stream(&mut self, before: &ClosedEncoder) {
    if self.encoder.backend == EncoderBackend::X265
      && self.encoder == before.encoder
      && self.stream.color == before.stream.color
      && options::x265_describes_same(&before.settings, &self.settings)
    {
      self.stream = before.stream.clone();
      self.continues_stream = true;
    }
  }

  /// `declared` has the rates that the description of the stream says.
  pub(super) fn try_open(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    declared: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
  ) -> CodecResult<Self> {
    // There is another encoder to try when this one does not open.
    let _quiet = encoder.backend.is_hardware().then(QuietLog::start);
    let open = |more| Self::try_open_with(encoder, settings, declared, format, color, more);
    let result = open(None);
    if result.is_err() && encoder.backend == EncoderBackend::Vaapi {
      return open(Some(options::vaapi_low_power()));
    }
    result
  }

  fn try_open_with(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    declared: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
    more: Option<EncoderOption>,
  ) -> CodecResult<Self> {
    let input_format = encoder.input_format(settings.pixel_format(), format);

    let mut context = CodecContext::new_encoder_by_name(encoder.name)?;
    let rate = encoder.frame_rate(settings, declared);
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
    let mut given = options::options(&encoder, settings, declared, color, cores);
    given.extend(more);
    options::apply(&mut context, &encoder, &given)?;
    let frames = if encoder.backend == EncoderBackend::Vaapi {
      Some(attach_surfaces(&mut context, settings)?)
    } else {
      None
    };
    match encoder.backend {
      EncoderBackend::MediaFoundation => media_foundation::open(&mut context)?,
      _ => context.open()?,
    }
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
      settings: settings.clone(),
      x264_rate,
      continues_stream: false,
      layer_index: 0,
      has_input: false,
      trial: None,
      permit: None,
    })
  }

  /// Whether the frames come at another rate than this encoder counts with.
  pub(super) fn has_lost_pace(&self, timeline: &Timeline, settings: &VideoEncoderSettings) -> bool {
    let expected = frame_time(self.settings.frame_rate_or_default());
    matches!(
      self.encoder.backend,
      EncoderBackend::X265 | EncoderBackend::Rav1e
    ) && settings.rate_control != RateControl::Quantizer
      && timeline
        .measured_duration()
        .is_some_and(|duration| !is_close(duration, expected))
  }

  pub(super) fn set_rate(
    &mut self,
    old: &VideoEncoderSettings,
    settings: &VideoEncoderSettings,
  ) -> Result<(), SessionError> {
    // x264 gets its rates with every frame. If neither rate nor frame rate changed, keep the
    // live context untouched so NVENC quality mode does not trigger a reconfigure.
    if self.encoder.backend == EncoderBackend::X264
      || (old.rate_control == settings.rate_control
        && (self.encoder.follows_time() || old.frame_rate == settings.frame_rate))
    {
      return Ok(());
    }
    // The frames may have another rate than the application says, which the encoder knows already.
    if old.frame_rate != settings.frame_rate {
      let rate = self.encoder.frame_rate(settings, settings);
      unsafe { ffctx_set_framerate(self.context.as_mut_ptr(), rate.num, rate.den) };
    }
    options::apply(
      &mut self.context,
      &self.encoder,
      &options::rate_options(settings),
    )
    .map_err(|error| self.encoder.failed(error))
  }

  pub(super) fn upload(&self, frame: Frame) -> CodecResult<Frame> {
    match &self.frames {
      Some(frames) => frames.upload_frame(&frame),
      None => Ok(frame),
    }
  }

  pub(super) fn send(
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
  pub(super) fn prepare(
    &mut self,
    frame: &mut Frame,
    params: &FrameParams,
    settings: &VideoEncoderSettings,
  ) -> CodecResult<()> {
    frame.force_key_frame(params.key_frame);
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
        frame.add_quantizer_offset(quantizer - BASE_QP, range)?;
      }
      FrameQuantizer::MaxQuantizer => unsafe {
        ffctx_set_qmax(self.context.as_mut_ptr(), vp9_max_quantizer(quantizer));
      },
      FrameQuantizer::Unsupported => {}
    }
    Ok(())
  }

  pub(super) fn drain(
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
    }
    if packet.is_key() && !self.continues_stream {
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
pub(super) fn vp9_max_quantizer(q_index: i32) -> i32 {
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
  let frames = HwFrameContext::new(&device, settings.width, settings.height)?;
  context.set_hw_frames(&frames);
  context.set_hw_device(&device);
  Ok(frames)
}
