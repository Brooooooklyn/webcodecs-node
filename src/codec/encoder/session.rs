//! One stream of frames in, one stream of packets out.

use std::sync::Arc;

use crate::codec::scaler::ScaleAlgorithm;
use crate::codec::{
  CodecContext, CodecError, CodecResult, Frame, HwDeviceContext, HwFrameConfig, HwFrameContext,
  Packet, Scaler,
};
use crate::ffi::accessors::{
  ffctx_set_framerate, ffctx_set_height, ffctx_set_pix_fmt, ffctx_set_qmax, ffctx_set_time_base,
  ffctx_set_width,
};
use crate::ffi::{AVColorRange, AVHWDeviceType, AVPictureType, AVPixelFormat, AVRational};

use super::backend::{EncoderBackend, EncoderCandidate, FrameQuantizer, TemporalLayers};
use super::options::{self, DEFAULT_Q_INDEX, DEFAULT_QP, ROI_BASE_QP};
use super::settings::{ColorTags, FrameParams, RateControl, VideoCodec, VideoEncoderSettings};
use super::timeline::Timeline;

/// Keeps a hardware encoder slot taken until it is dropped.
pub type HardwarePermit = Box<dyn Send>;

/// Decides about the use of hardware encoders and learns how they do.
pub trait HardwareGate: Send + Sync {
  /// `None` when hardware must not be used now.
  fn admit(&self) -> Option<HardwarePermit>;
  fn succeeded(&self);
  fn failed(&self);
}

#[derive(Clone)]
pub struct HardwarePlan {
  pub encoder: EncoderCandidate,
  pub gate: Arc<dyn HardwareGate>,
  /// When the encoder fails before its first packet, encode everything again in software.
  /// Otherwise that is an error.
  pub replay: bool,
}

/// Settings and the encoders to use for them.
#[derive(Clone)]
pub struct EncoderPlan {
  pub settings: VideoEncoderSettings,
  pub software: EncoderCandidate,
  /// Tried before `software`.
  pub hardware: Option<HardwarePlan>,
}

impl EncoderPlan {
  /// Whether an encoder opened for `self` only needs new rates to serve `next`.
  fn differs_only_in_rate(&self, next: &Self) -> bool {
    let device = |plan: &Self| {
      let hardware = plan.hardware.as_ref()?;
      Some((hardware.encoder, hardware.replay))
    };
    self.settings.differs_only_in_rate(&next.settings)
      && self.software == next.software
      && device(self) == device(next)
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
  scaler: Option<ColorScaler>,
  /// The hardware of this plan has failed; stay with software.
  hardware_failed: bool,
}

impl EncoderSession {
  /// The encoder itself is opened with the first frame, which brings the colour space.
  pub fn new(plan: EncoderPlan) -> Self {
    Self {
      plan,
      open: None,
      timeline: Timeline::default(),
      scaler: None,
      hardware_failed: false,
    }
  }

  /// Encode one frame. Packets that are ready go to `out`, also when an error follows.
  pub fn encode(
    &mut self,
    frame: &Frame,
    mut params: FrameParams,
    out: &mut Vec<EncodedPacket>,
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
      } else if params.key_frame && !open.encoder.can_force_key_frames() && open.has_input {
        self.finish(out)?;
      }
    }

    let result = self.submit(frame, params, out);
    self.recover(result, out)
  }

  /// Bring out every packet. The next frame continues the stream when the encoder can do
  /// that, and starts with a key frame otherwise.
  pub fn flush(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), SessionError> {
    let result = self.drain(out);
    self.recover(result, out)
  }

  /// Switch to another plan. Packets of all earlier frames go to `out`, except where the
  /// running encoder takes the new rates between two frames.
  pub fn reconfigure(
    &mut self,
    plan: EncoderPlan,
    out: &mut Vec<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if self.plan.differs_only_in_rate(&plan)
      && let Some(open) = &mut self.open
      && open.encoder.takes_live_rate(&plan.settings)
    {
      open.set_rate(&plan.settings)?;
      self.plan = plan;
      return Ok(());
    }
    self.finish(out)?;
    self.plan = plan;
    self.hardware_failed = false;
    Ok(())
  }

  /// Name of the open encoder.
  pub fn encoder_name(&self) -> Option<&'static str> {
    self.open.as_ref().map(|open| open.encoder.name)
  }

  /// Drain and close the encoder.
  fn finish(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), SessionError> {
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
    out: &mut Vec<EncodedPacket>,
  ) -> Result<(), SessionError> {
    if self.open.is_none() {
      self.open = Some(self.open_encoder(frame.format(), params.color)?);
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
    let mut input = convert(
      &mut self.scaler,
      frame,
      &params,
      settings,
      open.input_format,
    )
    .and_then(|input| open.upload(input))
    .map_err(|error| open.encoder.failed(error))?;
    input.set_pts(slot.position);
    input.set_duration(slot.duration);
    open.send(input, &params, settings, &mut self.timeline, out)
  }

  fn drain(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), SessionError> {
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

  /// If a hardware encoder failed without a single packet, do its work again in software.
  fn recover(
    &mut self,
    result: Result<(), SessionError>,
    out: &mut Vec<EncodedPacket>,
  ) -> Result<(), SessionError> {
    let Err(error) = result else {
      return Ok(());
    };
    let trial = self.open.as_mut().and_then(|open| open.trial.take());
    self.close();
    let (Some(trial), Some(hardware)) = (trial, &self.plan.hardware) else {
      return Err(error);
    };
    hardware.gate.failed();
    if !hardware.replay {
      return Err(error);
    }
    tracing::warn!(target: "webcodecs", "Continuing in software: {error}");
    self.hardware_failed = true;
    for (frame, params) in trial.frames {
      self.submit(&frame, params, out)?;
    }
    if trial.draining {
      self.drain(out)?;
    }
    Ok(())
  }

  fn open_encoder(
    &self,
    format: AVPixelFormat,
    color: ColorTags,
  ) -> Result<OpenEncoder, SessionError> {
    if let Some(hardware) = &self.plan.hardware
      && !self.hardware_failed
      && let Some(permit) = hardware.gate.admit()
    {
      match OpenEncoder::open(hardware.encoder, &self.plan.settings, format, color) {
        Ok(mut open) => {
          open.trial = Some(Trial {
            gate: hardware.gate.clone(),
            frames: Vec::new(),
            draining: false,
          });
          open.permit = Some(permit);
          return Ok(open);
        }
        // Hardware is a preference, not a demand, and nothing is lost yet.
        Err(error) => {
          hardware.gate.failed();
          tracing::info!(target: "webcodecs", "Using software: {error}");
        }
      }
    }
    OpenEncoder::open(self.plan.software, &self.plan.settings, format, color)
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

  /// The rates inside `ts-parameters` are only read when the encoder is opened.
  fn takes_live_rate(&self, settings: &VideoEncoderSettings) -> bool {
    self.capabilities.live_rate
      && (settings.temporal_layers == 1
        || self.capabilities.temporal_layers == TemporalLayers::Native)
  }

  /// Frames a working hardware encoder may hold back before its first packet.
  fn longest_silence(&self, settings: &VideoEncoderSettings) -> usize {
    if settings.realtime {
      return 5;
    }
    match self.backend {
      // The lookahead plus all surfaces in flight.
      EncoderBackend::Nvenc | EncoderBackend::Qsv => 64,
      _ => 16,
    }
  }
}

/// The time until the first packet of a hardware encoder. Some open without an error and
/// then never return anything.
struct Trial {
  gate: Arc<dyn HardwareGate>,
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
  stream: Arc<StreamInfo>,
  /// Packets since the last key frame, for encoders that do not tell the layer.
  layer_index: usize,
  has_input: bool,
  trial: Option<Trial>,
  permit: Option<HardwarePermit>,
}

impl OpenEncoder {
  fn open(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
  ) -> Result<Self, SessionError> {
    Self::try_open(encoder, settings, format, color).map_err(|error| SessionError::Open {
      encoder: encoder.name,
      error,
    })
  }

  fn try_open(
    encoder: EncoderCandidate,
    settings: &VideoEncoderSettings,
    format: AVPixelFormat,
    color: ColorTags,
  ) -> CodecResult<Self> {
    let planar = settings.pixel_format();
    // NV12 and I420 hold the same samples. Hardware wants the first; software that reads
    // both gets what comes in.
    let nv12 = planar == AVPixelFormat::Yuv420p
      && (encoder.device.is_some() || (encoder.takes_nv12 && format == AVPixelFormat::Nv12));
    let input_format = if nv12 { AVPixelFormat::Nv12 } else { planar };

    let mut context = CodecContext::new_encoder_by_name(encoder.name)?;
    let rate = settings.frame_rate_or_default();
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
    let given = options::options(&encoder, settings, color, cores);
    options::apply(&mut context, &encoder, &given)?;
    let frames = match encoder.device {
      Some(device) => attach_device(&mut context, &encoder, device, settings)?,
      None => None,
    };
    context.open()?;
    tracing::debug!(
      target: "webcodecs",
      "Opened {} for {:?} {}x{}", encoder.name, settings.codec, settings.width, settings.height
    );

    Ok(Self {
      stream: Arc::new(StreamInfo {
        color,
        extradata: context.extradata().map(<[u8]>::to_vec),
      }),
      encoder,
      context,
      input_format,
      frames,
      layer_index: 0,
      has_input: false,
      trial: None,
      permit: None,
    })
  }

  fn set_rate(&mut self, settings: &VideoEncoderSettings) -> Result<(), SessionError> {
    let rate = settings.frame_rate_or_default();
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
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut Vec<EncodedPacket>,
  ) -> Result<(), SessionError> {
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
  /// decoded frame still carries the picture type and quality it was coded with, and an
  /// uploaded one carries nothing.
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
        ffctx_set_qmax(
          self.context.as_mut_ptr(),
          vp9_quantizer_for_q_index(quantizer),
        );
      },
      FrameQuantizer::Unsupported => {}
    }
    Ok(())
  }

  fn drain(
    &mut self,
    settings: &VideoEncoderSettings,
    timeline: &mut Timeline,
    out: &mut Vec<EncodedPacket>,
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
    out: &mut Vec<EncodedPacket>,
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
    out: &mut Vec<EncodedPacket>,
  ) {
    if let Some(trial) = self.trial.take() {
      trial.gate.succeeded();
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
      let extradata = packet.new_extradata().or_else(|| self.context.extradata());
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

/// The libvpx quantizer (0 to 63) for a q index, rounded up like in Chromium. libvpx turns it
/// into the q indexes 0, 4, 8 and so on to 244, then 249 and 255.
fn vp9_quantizer_for_q_index(q_index: i32) -> i32 {
  match q_index {
    ..=244 => (q_index + 3) / 4,
    245..=249 => 62,
    _ => 63,
  }
}

fn is_rgb(format: AVPixelFormat) -> bool {
  use AVPixelFormat::{
    Abgr, Argb, Bgr24, Bgra, Gbrp, Gbrp10le, Gbrp12le, Rgb24, Rgb48be, Rgba, Rgba64be,
  };
  matches!(
    format,
    Rgba | Bgra | Argb | Abgr | Rgb24 | Bgr24 | Rgb48be | Rgba64be | Gbrp | Gbrp10le | Gbrp12le
  )
}

/// A scaler and the colours it was set up for.
struct ColorScaler {
  scaler: Scaler,
  color: ColorTags,
}

/// A reference to `frame` in the size and format the encoder takes, converted only if needed.
fn convert(
  cache: &mut Option<ColorScaler>,
  frame: &Frame,
  params: &FrameParams,
  settings: &VideoEncoderSettings,
  format: AVPixelFormat,
) -> CodecResult<Frame> {
  let from = (frame.format(), frame.width(), frame.height());
  let to = (format, settings.width, settings.height);
  if from == to {
    return frame.shallow_clone();
  }
  let fits = |cached: &ColorScaler| {
    let scaler = &cached.scaler;
    from == (scaler.src_format(), scaler.src_width(), scaler.src_height())
      && to == (scaler.dst_format(), scaler.dst_width(), scaler.dst_height())
      && cached.color == params.color
  };
  if !cache.as_ref().is_some_and(fits) {
    *cache = None;
    let mut scaler = Scaler::new(
      from.1,
      from.2,
      from.0,
      to.1,
      to.2,
      to.0,
      ScaleAlgorithm::Bilinear,
    )?;
    let full = params.color.range == AVColorRange::Jpeg;
    scaler.set_color(params.color.matrix, full || is_rgb(from.0), full)?;
    *cache = Some(ColorScaler {
      scaler,
      color: params.color,
    });
  }
  match cache {
    Some(cached) => cached.scaler.scale_alloc(frame),
    None => frame.shallow_clone(),
  }
}

/// Give a hardware encoder its device and, where possible, a pool of device frames to upload
/// into. Without the pool only encoders that read NV12 from memory work.
fn attach_device(
  context: &mut CodecContext,
  encoder: &EncoderCandidate,
  device_type: AVHWDeviceType,
  settings: &VideoEncoderSettings,
) -> CodecResult<Option<HwFrameContext>> {
  let device = HwDeviceContext::new(device_type)?;
  let config = HwFrameConfig {
    width: settings.width,
    height: settings.height,
    sw_format: AVPixelFormat::Nv12,
    hw_format: None,
    pool_size: 20,
  };
  let frames = match HwFrameContext::new(&device, config) {
    Ok(frames) => {
      context.set_hw_frames(frames.clone());
      Some(frames)
    }
    Err(error) if encoder.takes_nv12 => {
      tracing::debug!(target: "webcodecs", "{} gets its frames from memory: {error}", encoder.name);
      None
    }
    Err(error) => return Err(error),
  };
  context.set_hw_device(device);
  Ok(frames)
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicUsize, Ordering};

  use super::*;
  use crate::codec::encoder::settings::test_settings;
  use crate::ffi::{AVColorPrimaries, AVColorSpace, AVColorTransferCharacteristic};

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
      for index in 0..3 {
        let packets = encode_all(&mut session, index..index + 1);
        assert_eq!(timestamps(&packets), [index as i64], "{codec:?}");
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
    let mut settings = test_settings(VideoCodec::H264);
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
    let mapped = [0, 1, 4, 5, 244, 245, 249, 250, 255].map(vp9_quantizer_for_q_index);
    assert_eq!(mapped, [0, 1, 1, 2, 61, 62, 62, 63, 63]);
  }

  #[derive(Default)]
  struct CountingGate {
    permits: Arc<AtomicUsize>,
    succeeded: AtomicUsize,
    failed: AtomicUsize,
    closed: bool,
  }

  struct CountedPermit(Arc<AtomicUsize>);

  impl Drop for CountedPermit {
    fn drop(&mut self) {
      self.0.fetch_sub(1, Ordering::SeqCst);
    }
  }

  impl HardwareGate for CountingGate {
    fn admit(&self) -> Option<HardwarePermit> {
      if self.closed {
        return None;
      }
      self.permits.fetch_add(1, Ordering::SeqCst);
      Some(Box::new(CountedPermit(self.permits.clone())))
    }
    fn succeeded(&self) {
      self.succeeded.fetch_add(1, Ordering::SeqCst);
    }
    fn failed(&self) {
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
      encoder,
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
    assert_eq!(session.encoder_name(), Some("libx264"));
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
      hardware.encoder.name = "no_such_encoder";
      let mut session = EncoderSession::new(plan);
      let out = encode_all(&mut session, 0..2);
      assert_eq!(timestamps(&out), [0, 1]);
      assert_eq!(count(&gate.failed), usize::from(!closed));
      assert_eq!(count(&gate.permits), 0);
    }
  }
}
