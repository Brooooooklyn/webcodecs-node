//! Translates settings into AVOptions, one function per encoder.
//!
//! `options()` is pure, so what an encoder is told can be tested without opening it.

use std::ffi::CString;

use crate::codec::{CodecContext, CodecError, CodecResult};
use crate::ffi::avutil::{av_opt_set, opt_flag};
use crate::ffi::check_error;

use super::backend::{EncoderBackend, EncoderCandidate, FrameQuantizer, TemporalLayers};
use super::level;
use super::settings::{
  ColorTags, ContentHint, LevelVariant, RateControl, VideoCodec, VideoEncoderSettings,
};
use super::x264_rate;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderOption {
  pub name: &'static str,
  pub value: String,
}

#[derive(Default)]
struct Options(Vec<EncoderOption>);

impl Options {
  fn set(&mut self, name: &'static str, value: impl ToString) -> &mut Self {
    self.0.push(EncoderOption {
      name,
      value: value.to_string(),
    });
    self
  }
}

/// A key-frame distance no stream reaches, below the limits of all encoders (the lowest is
/// i32::MAX / 3 in rav1e).
const NO_PERIODIC_KEY_FRAMES: i32 = 1 << 29;

/// The quantizer of a frame that comes without one in quantizer mode, on the 0 to 51 scale.
pub const DEFAULT_QP: u8 = 23;

/// The same on the 0 to 255 scale of VP9 and AV1.
pub const DEFAULT_Q_INDEX: u8 = 92;

/// A bit rate all encoders take. They count in kbit/s, where less than one means no rate control
/// or an error, and each temporal layer has to add at least one. The upper end is a plain int in
/// most of them, and has to hold the 2x peak rate.
fn bitrate_in_range(rate: u32, settings: &VideoEncoderSettings) -> u32 {
  rate.clamp(
    1000 * u32::from(settings.temporal_layers),
    i32::MAX as u32 / 2,
  )
}

/// All options for opening `encoder` with `settings` for frames with the colour `color`.
pub fn options(
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  color: ColorTags,
  cores: usize,
) -> Vec<EncoderOption> {
  let mut options = Options::default();
  options
    .set(
      "flags",
      if settings.global_header {
        "+frame_duration+global_header"
      } else {
        "+frame_duration"
      },
    )
    .set("color_primaries", color.primaries as i32)
    .set("color_trc", color.transfer as i32)
    .set("colorspace", color.matrix as i32)
    .set("color_range", color.range as i32);

  match encoder.backend {
    EncoderBackend::X264 => x264(&mut options, encoder, settings),
    EncoderBackend::X265 => x265(&mut options, encoder, settings),
    EncoderBackend::Vpx8 => vpx8(&mut options, encoder, settings, cores),
    EncoderBackend::Vpx9 => vpx9(&mut options, encoder, settings, cores),
    EncoderBackend::Aom => aom(&mut options, encoder, settings, cores),
    EncoderBackend::Rav1e => rav1e(&mut options, settings, cores),
    EncoderBackend::VideoToolbox
    | EncoderBackend::Nvenc
    | EncoderBackend::Vaapi
    | EncoderBackend::Qsv
    | EncoderBackend::Amf
    | EncoderBackend::MediaFoundation
    | EncoderBackend::V4l2m2m => hardware(&mut options, encoder.backend, settings),
  }

  let capabilities = &encoder.capabilities;
  if capabilities.live_rate_option {
    options.set("live_config", 1);
  }
  if capabilities.flush_option {
    options.set("encoder_flush", 1);
  }
  options.0
}

/// The options that carry the bit rate. Encoders with `live_rate` also accept them between
/// two frames.
pub fn rate_options(settings: &VideoEncoderSettings) -> Vec<EncoderOption> {
  let mut options = Options::default();
  rate(&mut options, settings);
  options.0
}

/// The bit rate to tell an encoder. `None` in quantizer mode.
pub fn target_rate(settings: &VideoEncoderSettings) -> Option<u32> {
  match settings.rate_control {
    RateControl::Constant(rate) | RateControl::Variable(rate) => {
      Some(bitrate_in_range(rate, settings))
    }
    RateControl::Quantizer => None,
  }
}

/// The buffer holds one second (two at a variable rate, whose peak is twice the target) and
/// starts 60 % full, like Chromium's 600 and 1000 ms.
fn rate(options: &mut Options, settings: &VideoEncoderSettings) {
  let Some(rate) = target_rate(settings) else {
    options.set("b", 0);
    return;
  };
  let (minimum, peak) = if settings.holds_rate() {
    (rate, rate)
  } else {
    (0, rate * 2)
  };
  let buffer = match settings.rate_control {
    RateControl::Constant(_) => rate,
    _ => rate * 2,
  };
  options
    .set("b", rate)
    .set("minrate", minimum)
    .set("maxrate", peak)
    .set("bufsize", buffer)
    .set("rc_init_occupancy", u64::from(buffer) * 6 / 10);
}

/// The rate buffer of x264 in seconds. The rate evens out over this time. More seconds would serve
/// busy scenes better, but a new rate would take as many to arrive.
pub fn x264_buffer(settings: &VideoEncoderSettings) -> f64 {
  match settings.rate_control {
    RateControl::Constant(_) => 1.0,
    _ if settings.realtime => 2.0,
    _ => 4.0,
  }
}

/// x264 always gets a peak that is equal to the rate: only then can the rate change later. How far
/// it may vary is up to the buffer.
fn x264_rate(options: &mut Options, settings: &VideoEncoderSettings) {
  let Some(rate) = target_rate(settings) else {
    options.set("b", 0);
    return;
  };
  let buffer = (f64::from(rate) * x264_buffer(settings)).min(x264_rate::MOST_BITS);
  options
    .set("b", rate)
    .set("maxrate", rate)
    .set("bufsize", buffer as u32)
    .set("rc_init_occupancy", (buffer * 0.6) as u32);
}

fn key_frame_interval(options: &mut Options, settings: &VideoEncoderSettings) {
  if settings.has_open_ended_gop() {
    options.set("g", NO_PERIODIC_KEY_FRAMES);
    // libvpx places no key frames of its own when both distances are equal. They would break
    // the layer pattern.
    if settings.temporal_layers > 1 {
      options.set("keyint_min", NO_PERIODIC_KEY_FRAMES);
    }
  }
}

fn x264(options: &mut Options, encoder: &EncoderCandidate, settings: &VideoEncoderSettings) {
  options.set("preset", "superfast");
  // In both latency modes: Chrome's H.264 streams never have B-frames, and applications hand
  // the chunks to muxers that need ascending timestamps. Without B-frames, lookahead and frame
  // threads would only add delay.
  options.set("tune", "zerolatency");
  // x264 picks its own number of threads from the cores and the picture height.
  options.set("threads", 0);
  options.set("forced-idr", 1);
  options.set("profile", h264_profile_name(settings.profile));
  if let Some(level) = level::h264_level(settings, settings.encoder_frame_rate().as_f64()) {
    options.set("level", level);
  }
  key_frame_interval(options, settings);
  x264_rate(options, settings);
  if settings.rate_control == RateControl::Quantizer {
    options.set("mbtree", 0);
    whole_frame_quantizer(options, encoder);
    if encoder.capabilities.frame_quantizer == FrameQuantizer::RegionOfInterest {
      // No offset between I and P frames, and none for blocks that motion makes blurry.
      options.set("i_qfactor", 1).set("qcomp", 1);
    }
  }
  if settings.temporal_layers > 1 {
    options
      .set("temporal_layers", settings.temporal_layers)
      .set("sc_threshold", 0);
  }
}

/// The base quantizer of an encoder that is moved to the wanted one by a region of interest.
pub const ROI_BASE_QP: i32 = 26;

fn whole_frame_quantizer(options: &mut Options, encoder: &EncoderCandidate) {
  match encoder.capabilities.frame_quantizer {
    FrameQuantizer::FrameQp => {
      options
        .set("crf", DEFAULT_QP)
        .set("aq-mode", 0)
        .set("frame_qp", 1);
    }
    FrameQuantizer::RegionOfInterest => {
      // Regions work through adaptive quantization: a strength of 0 would turn both off.
      options
        .set("crf", ROI_BASE_QP)
        .set("aq-mode", 1)
        .set("aq-strength", 0.001);
    }
    FrameQuantizer::MaxQuantizer | FrameQuantizer::Unsupported => {}
  }
}

fn h264_profile_name(profile_idc: u8) -> &'static str {
  match profile_idc {
    66 => "baseline",
    77 => "main",
    110 => "high10",
    122 => "high422",
    244 => "high444",
    _ => "high",
  }
}

/// The AVX code behind `cutree` always writes four numbers, into a buffer with one for every 16
/// pixels of the width.
const CUTREE_OVERFLOWS: u32 = 48;

fn x265(options: &mut Options, encoder: &EncoderCandidate, settings: &VideoEncoderSettings) {
  // x265 writes to stderr on its own; errors are the only thing worth that.
  // Its open GOPs start with a CRA picture, which is no key frame for WebCodecs.
  let mut params = vec!["log-level=error".to_string(), "open-gop=0".to_string()];

  // With more frame threads, x265 can miss a wakeup while it drains and wait for ever, once in
  // some thousand flushes. Wavefronts still use the other cores.
  options.set("preset", "ultrafast").set("threads", 1);
  if settings.is_low_delay() {
    options.set("tune", "zerolatency");
  }
  options.set("forced-idr", 1);
  key_frame_interval(options, settings);
  rate(options, settings);
  if settings.rate_control == RateControl::Quantizer {
    params.push("cutree=0".into());
    match encoder.capabilities.frame_quantizer {
      FrameQuantizer::RegionOfInterest => {
        options.set("crf", ROI_BASE_QP);
        params.extend(["aq-mode=1", "aq-strength=0.001", "ipratio=1", "qcomp=1"].map(String::from));
      }
      FrameQuantizer::FrameQp => {
        options.set("crf", DEFAULT_QP).set("frame_qp", 1);
        params.push("aq-mode=0".into());
      }
      FrameQuantizer::MaxQuantizer | FrameQuantizer::Unsupported => {}
    }
  } else {
    // Not with quantizers: a level would add the rate buffer that overrides them.
    let frame_rate = encoder.frame_rate(settings).as_f64();
    if let Some((level, high_tier)) = level::hevc_level(settings, frame_rate) {
      params.push(format!("level-idc={}", level / 3));
      params.push(format!("high-tier={}", i32::from(high_tier)));
    }
    if settings.width <= CUTREE_OVERFLOWS {
      params.push("cutree=0".into());
    }
  }
  options.set("x265-params", params.join(":"));
}

/// Realtime links save bits on a shared screen. In quality mode, that would keep text from getting
/// as sharp as the rate allows.
fn shares_screen(settings: &VideoEncoderSettings) -> bool {
  settings.realtime && settings.content == ContentHint::Screen
}

/// Quantizer limits and tolerances of Chromium's libvpx encoders.
fn vpx_rate_limits(options: &mut Options, settings: &VideoEncoderSettings) {
  let coarse = settings.codec == VideoCodec::Vp8 && shares_screen(settings);
  options
    .set("qmin", if coarse { 12 } else { 2 })
    .set("qmax", 58)
    .set("undershoot-pct", 50)
    .set("overshoot-pct", 50);
}

fn vpx_layers(options: &mut Options, encoder: &EncoderCandidate, settings: &VideoEncoderSettings) {
  let layers = settings.temporal_layers;
  if layers < 2 {
    return;
  }
  // Without error resilience the droppable frames would still adapt the entropy contexts
  // that the frames below them use.
  options.set("error-resilient", 1);
  match encoder.capabilities.temporal_layers {
    TemporalLayers::Native => {
      options.set("temporal_layers", layers);
    }
    TemporalLayers::TsParameters => {
      options.set("ts-parameters", ts_parameters(layers, settings));
    }
    TemporalLayers::Unsupported => {}
  }
}

/// Layer rates are cumulative and in kbit/s. The mode has to come last: it copies the rates.
fn ts_parameters(layers: u8, settings: &VideoEncoderSettings) -> String {
  let kbps = target_rate(settings).map_or(1000, |rate| rate / 1000);
  let (shares, mode): (&[u32], u8) = if layers == 2 {
    (&[60, 100], 2)
  } else {
    (&[50, 70, 100], 3)
  };
  let rates: Vec<String> = shares
    .iter()
    .map(|share| (u64::from(kbps) * u64::from(*share) / 100).to_string())
    .collect();
  format!(
    "ts_number_layers={layers}:ts_target_bitrate={}:ts_layering_mode={mode}",
    rates.join(",")
  )
}

/// The threads of libvpx's VP8 encoder wait for each other in a spin loop: with four of them on
/// four busy cores 1080p takes five to ten times as long as with one, which codes 60 pictures a
/// second in realtime mode. So only more work than that gets more, and only a quarter of the
/// cores. Quality mode takes about four times as long.
fn vp8_threads(settings: &VideoEncoderSettings, cores: usize) -> usize {
  let effort = if settings.realtime { 1 } else { 4 };
  if u64::from(settings.width) * u64::from(settings.height) * effort <= 1920 * 1088 {
    return 1;
  }
  settings.thread_count(cores / 4)
}

fn vpx8(
  options: &mut Options,
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  cores: usize,
) {
  if settings.realtime {
    options
      .set("deadline", "realtime")
      .set("cpu-used", -6)
      .set("max-intra-rate", 600);
  } else {
    // The fastest speed that codes a key frame again when its size is off. Without that, many
    // get a fraction of the bits they may have, and the pictures of a second suffer.
    options
      .set("deadline", "good")
      .set("cpu-used", 3)
      .set("max-intra-rate", 1200);
  }
  options
    .set("threads", vp8_threads(settings, cores))
    // libvpx makes use of a lookahead and of alternate reference frames in two passes only.
    .set("lag-in-frames", 0)
    .set("auto-alt-ref", 0)
    .set(
      "static-thresh",
      if shares_screen(settings) { 100 } else { 1 },
    );
  if settings.content == ContentHint::Screen {
    options.set("screen-content-mode", 1);
  }
  key_frame_interval(options, settings);
  rate(options, settings);
  vpx_rate_limits(options, settings);
  vpx_layers(options, encoder, settings);
}

fn vpx9(
  options: &mut Options,
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  cores: usize,
) {
  let tile_columns = settings.width.div_ceil(256).max(1).ilog2().min(6);
  options
    .set("deadline", "realtime")
    .set("cpu-used", 7)
    .set("row-mt", 1)
    .set("threads", settings.thread_count(cores))
    .set("tile-columns", tile_columns)
    .set("max-intra-rate", 600)
    .set("profile", settings.profile)
    // In quality mode too, like Chromium. With a lookahead, a variable rate ends up at almost
    // twice the target and gives no better picture for its bits. It also overflows a buffer of
    // libvpx at sizes below 8 pixels.
    .set("lag-in-frames", 0);
  if settings.content == ContentHint::Screen {
    options.set("tune-content", "screen");
  }
  key_frame_interval(options, settings);
  rate(options, settings);
  if settings.rate_control == RateControl::Quantizer {
    options.set("qmin", 0).set("qmax", 63).set("aq-mode", 0);
    match encoder.capabilities.frame_quantizer {
      FrameQuantizer::FrameQp => {
        options.set("crf", 63).set("frame_qp", 1);
      }
      FrameQuantizer::MaxQuantizer => {
        options.set("crf", 63);
      }
      FrameQuantizer::RegionOfInterest | FrameQuantizer::Unsupported => {}
    }
  } else {
    vpx_rate_limits(options, settings);
    if settings.holds_rate() {
      options.set("aq-mode", 3);
    }
  }
  vpx_layers(options, encoder, settings);
}

fn aom(
  options: &mut Options,
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  cores: usize,
) {
  let threads = settings.thread_count(cores);
  let (tile_columns, tile_rows) = match threads {
    16.. => (2, 2),
    8.. => (2, 1),
    4.. => (1, 1),
    _ => (threads.max(1).ilog2(), 0),
  };
  // A tile is at most 4096 samples wide and at least one superblock wide and high.
  let fewest_columns = settings.width.div_ceil(4096).next_power_of_two().ilog2();
  let most = |length: u32| length.div_ceil(64).ilog2();
  let tile_columns = tile_columns.max(fewest_columns).min(most(settings.width));
  let tile_rows = tile_rows.min(most(settings.height));
  // The limit for key frames that libaom has by itself only in builds for realtime use. Without
  // it, one can take the bits of seconds.
  let mut params = vec!["max-intra-rate=300"];
  // The option stops at 8 in stock FFmpeg; the parameter list goes to libaom unchecked.
  if settings.realtime {
    params.push("cpu-used=9");
  }
  if settings.content == ContentHint::Screen {
    params.push("tune-content=screen");
    options.set("enable-palette", 1);
  }
  options
    .set("usage", "realtime")
    .set("cpu-used", if settings.realtime { 8 } else { 7 })
    .set("lag-in-frames", 0)
    .set("row-mt", 1)
    .set("threads", threads)
    .set("tile-columns", tile_columns)
    .set("tile-rows", tile_rows)
    .set("profile", settings.profile);
  key_frame_interval(options, settings);
  rate(options, settings);
  match settings.rate_control {
    RateControl::Quantizer => {
      options
        .set("qmin", 0)
        .set("qmax", 63)
        .set("aq-mode", 0)
        .set("crf", DEFAULT_Q_INDEX / 4);
      if encoder.capabilities.frame_quantizer == FrameQuantizer::FrameQp {
        options.set("frame_qp", 1);
      }
    }
    RateControl::Constant(_) | RateControl::Variable(_) => {
      options
        .set("qmin", 10)
        .set("qmax", 56)
        .set("undershoot-pct", 50)
        .set("overshoot-pct", 50)
        .set("aq-mode", 3);
      // Realtime usage means a constant rate unless a quality floor is given.
      if !settings.holds_rate() {
        options.set("crf", 10);
      }
    }
  }
  if settings.temporal_layers > 1 {
    options.set("temporal_layers", settings.temporal_layers);
  }
  options.set("aom-params", params.join(":"));
}

/// A level index with the largest picture, width, height, samples per second and bits per second
/// that it allows in the Main tier: Annex A of the AV1 specification.
type Av1Level = (u8, [f64; 5]);

const AV1_LEVELS: [Av1Level; 12] = [
  (0, [147_456.0, 2048.0, 1152.0, 4_423_680.0, 1.5e6]),
  (1, [278_784.0, 2816.0, 1584.0, 8_363_520.0, 3e6]),
  (4, [665_856.0, 4352.0, 2448.0, 19_975_680.0, 6e6]),
  (5, [1_065_024.0, 5504.0, 3096.0, 31_950_720.0, 10e6]),
  (8, [2_359_296.0, 6144.0, 3456.0, 70_778_880.0, 12e6]),
  (9, [2_359_296.0, 6144.0, 3456.0, 141_557_760.0, 20e6]),
  (12, [8_912_896.0, 8192.0, 4352.0, 267_386_880.0, 30e6]),
  (13, [8_912_896.0, 8192.0, 4352.0, 534_773_760.0, 40e6]),
  (14, [8_912_896.0, 8192.0, 4352.0, 1_069_547_520.0, 60e6]),
  (16, [35_651_584.0, 16384.0, 8704.0, 1_069_547_520.0, 60e6]),
  (17, [35_651_584.0, 16384.0, 8704.0, 2_139_095_040.0, 100e6]),
  (18, [35_651_584.0, 16384.0, 8704.0, 4_278_190_080.0, 160e6]),
];

/// The lowest level the stream fits, or none.
fn av1_level(settings: &VideoEncoderSettings) -> Option<u8> {
  let [width, height] = [settings.width, settings.height].map(f64::from);
  let bit_rate = match settings.rate_control {
    RateControl::Constant(rate) | RateControl::Variable(rate) => f64::from(rate),
    RateControl::Quantizer => 0.0,
  };
  let samples = width * height;
  let rate = samples * settings.encoder_frame_rate().as_f64();
  let needs = [samples, width, height, rate, bit_rate];
  let fits = |(_, limits): &&Av1Level| needs.iter().zip(limits).all(|(need, limit)| need <= limit);
  AV1_LEVELS.iter().find(fits).map(|(index, _)| *index)
}

fn rav1e(options: &mut Options, settings: &VideoEncoderSettings, cores: usize) {
  let threads = settings.thread_count(cores);
  options
    .set("speed", if settings.realtime { 10 } else { 8 })
    .set("threads", threads)
    .set("tiles", threads);
  let mut params = Vec::new();
  // rav1e writes the level without limits unless it is told one, which players may refuse.
  if let Some(level) = av1_level(settings) {
    params.push(format!("level={}.{}", level / 4 + 2, level % 4));
  }
  if settings.is_low_delay() {
    params.push("low_latency=true:rdo_lookahead_frames=1".to_string());
  }
  // rav1e has one rate mode, which evens out the rate over 240 frames. At a constant rate it gets
  // the same second as the buffer of the others.
  if matches!(settings.rate_control, RateControl::Constant(_)) {
    let second = settings.encoder_frame_rate().as_f64().clamp(12.0, 240.0);
    params.push(format!("reservoir_frame_delay={second:.0}"));
  }
  if !params.is_empty() {
    options.set("rav1e-params", params.join(":"));
  }
  key_frame_interval(options, settings);
  rate(options, settings);
}

/// The level is left to encoders that find the lowest one for the stream: some refuse to open when
/// the bit rate does not fit the one they are given.
fn hardware(options: &mut Options, backend: EncoderBackend, settings: &VideoEncoderSettings) {
  let realtime = settings.realtime;
  let constant = matches!(settings.rate_control, RateControl::Constant(_));
  let baseline = settings.codec == VideoCodec::H264 && settings.profile == 66;
  if settings.has_open_ended_gop() {
    options.set("g", hardware_open_ended_gop(backend));
  }
  rate(options, settings);
  hardware_profile(options, backend, settings);
  // For the reasons x264 has none. Many chips cannot reorder HEVC and AV1 at all, and some
  // wrappers have B-frames by default.
  options.set("bf", 0);
  match backend {
    EncoderBackend::VideoToolbox => {
      options.set("allow_sw", 0);
      if realtime {
        options.set("realtime", 1);
      } else {
        // FFmpeg's own default is a key frame every 12 frames.
        options.set("g", 0);
        if !baseline {
          options.set("bf", 2);
        }
      }
    }
    EncoderBackend::Nvenc => {
      options.set("forced-idr", 1);
      options.set("rc", if constant { "cbr" } else { "vbr" });
      if realtime {
        options
          .set("preset", "p1")
          .set("tune", "ll")
          .set("rc-lookahead", 0)
          .set("delay", 0)
          .set("zerolatency", 1);
      } else {
        options
          .set("preset", "p4")
          .set("tune", "hq")
          .set("rc-lookahead", 20)
          .set("spatial-aq", 1);
      }
    }
    EncoderBackend::Vaapi => {
      // The rate control mode follows from the rates. Naming one is an error on drivers without it.
      options.set("compression_level", if realtime { 6 } else { 2 });
      if realtime {
        options.set("async_depth", 1);
      }
    }
    EncoderBackend::Qsv => {
      // Not `look_ahead`: it is a rate control of its own, which ignores a constant rate and the
      // peak, and newer chips do not have it.
      options
        .set("preset", if realtime { "veryfast" } else { "medium" })
        .set("forced_idr", 1);
      if realtime {
        options.set("async_depth", 1);
      }
    }
    EncoderBackend::Amf => {
      options
        .set("quality", if realtime { "speed" } else { "balanced" })
        .set("forced_idr", 1);
      // Without a level AMF writes a fixed one: 4.2 for H.264, 6.2 for HEVC.
      if let Some(level) = settings.level {
        // It has no name for 1b, which is 9 in some codec strings.
        options.set("level", level.max(10));
      }
      if settings.codec == VideoCodec::Hevc {
        let high = settings.level_variant == LevelVariant::HevcHighTier;
        options.set("profile_tier", if high { "high" } else { "main" });
      }
      if realtime {
        // The flag has the wrapper ask for the packet of the last frame, and the depth wait for it.
        options
          .set("usage", "lowlatency")
          .set("flags", "+low_delay")
          .set("async_depth", 1);
      }
    }
    EncoderBackend::MediaFoundation => {
      // Only ever the encoders of the device. Windows has a software one too.
      options.set("hw_encoding", 1);
      options.set("rate_control", if constant { "cbr" } else { "pc_vbr" });
      if realtime {
        options.set("flags", "+low_delay");
      }
    }
    EncoderBackend::V4l2m2m => {
      if !realtime {
        options.set("g", 250);
      }
    }
    EncoderBackend::X264
    | EncoderBackend::X265
    | EncoderBackend::Vpx8
    | EncoderBackend::Vpx9
    | EncoderBackend::Aom
    | EncoderBackend::Rav1e => {}
  }
}

/// The key-frame distance that asks a hardware encoder for no periodic key frames.
fn hardware_open_ended_gop(backend: EncoderBackend) -> i32 {
  match backend {
    // The runtime of Intel, which also is behind Media Foundation, has 16 bits for it. A longer
    // distance would lose its upper bits, and 0 lets the runtime choose.
    EncoderBackend::Qsv | EncoderBackend::MediaFoundation => i32::from(u16::MAX),
    // The longest distance is 1000, and 0 means none.
    EncoderBackend::Amf => 0,
    _ => NO_PERIODIC_KEY_FRAMES,
  }
}

/// Newer Intel chips have nothing but the low power entry point of VAAPI, where the FFmpeg encoder
/// only looks when it is told to.
pub fn vaapi_low_power() -> EncoderOption {
  EncoderOption {
    name: "low_power",
    value: "1".into(),
  }
}

/// VP9 and AV1 encoders derive the profile from the pixel format.
fn hardware_profile(
  options: &mut Options,
  backend: EncoderBackend,
  settings: &VideoEncoderSettings,
) {
  match backend {
    EncoderBackend::V4l2m2m => return,
    // It has no names for them, and H.264 is baseline unless the number says otherwise.
    EncoderBackend::MediaFoundation => {
      if settings.codec == VideoCodec::H264 {
        options.set("profile", settings.profile);
      }
      return;
    }
    _ => {}
  }
  let name = match (settings.codec, settings.profile) {
    (VideoCodec::H264, 66) if matches!(backend, EncoderBackend::Nvenc | EncoderBackend::Qsv) => {
      "baseline"
    }
    (VideoCodec::H264, 66) => "constrained_baseline",
    (VideoCodec::H264, 77) => "main",
    (VideoCodec::H264, _) => "high",
    (VideoCodec::Hevc, _) => "main",
    (VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1, _) => return,
  };
  options.set("profile", name);
}

/// Hand options to a codec context. A software encoder must take all of them. Device APIs
/// differ by driver and version, so there a refused option is only reported.
pub fn apply(
  context: &mut CodecContext,
  encoder: &EncoderCandidate,
  options: &[EncoderOption],
) -> CodecResult<()> {
  for option in options {
    if let Err(error) = set_option(context, option) {
      let message = format!(
        "{} refused {}={}: {error}",
        encoder.name, option.name, option.value
      );
      if !encoder.backend.is_hardware() {
        return Err(CodecError::InvalidConfig(message));
      }
      tracing::warn!(target: "webcodecs", "{message}");
    }
  }
  Ok(())
}

fn set_option(context: &mut CodecContext, option: &EncoderOption) -> CodecResult<()> {
  let invalid = |_| CodecError::InvalidConfig("NUL in option".into());
  let name = CString::new(option.name).map_err(invalid)?;
  let value = CString::new(option.value.as_str()).map_err(invalid)?;
  let result = unsafe {
    av_opt_set(
      context.as_mut_ptr().cast(),
      name.as_ptr(),
      value.as_ptr(),
      opt_flag::SEARCH_CHILDREN,
    )
  };
  check_error(result)?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::backend::EncoderCapabilities;
  use crate::codec::encoder::settings::test_settings;
  use crate::ffi::{
    AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic, AVRational,
  };

  const PATCHED: EncoderCapabilities = EncoderCapabilities {
    live_rate: true,
    live_frame_rate: true,
    live_rate_option: true,
    frame_quantizer: FrameQuantizer::FrameQp,
    temporal_layers: TemporalLayers::Native,
    resumes_after_flush: true,
    flush_option: true,
  };

  const STOCK: EncoderCapabilities = EncoderCapabilities {
    live_rate: false,
    live_frame_rate: false,
    live_rate_option: false,
    frame_quantizer: FrameQuantizer::Unsupported,
    temporal_layers: TemporalLayers::Unsupported,
    resumes_after_flush: false,
    flush_option: false,
  };

  fn encoder(backend: EncoderBackend, capabilities: EncoderCapabilities) -> EncoderCandidate {
    EncoderCandidate {
      name: "test",
      backend,
      capabilities,
      takes_nv12: false,
    }
  }

  struct Given(Vec<EncoderOption>);

  impl Given {
    fn new(encoder: EncoderCandidate, settings: &VideoEncoderSettings) -> Self {
      Self(options(&encoder, settings, ColorTags::default(), 8))
    }

    /// The value that counts: the last one.
    fn get(&self, name: &str) -> Option<&str> {
      let option = self.0.iter().rev().find(|option| option.name == name)?;
      Some(&option.value)
    }
  }

  #[test]
  fn constant_rate_has_a_minimum_and_variable_a_peak() {
    let mut settings = test_settings(VideoCodec::Vp9);
    settings.rate_control = RateControl::Constant(1_000_000);
    let given = Given::new(encoder(EncoderBackend::Vpx9, STOCK), &settings);
    for name in ["b", "minrate", "maxrate", "bufsize"] {
      assert_eq!(given.get(name), Some("1000000"));
    }
    assert_eq!(given.get("rc_init_occupancy"), Some("600000"));
    assert_eq!(given.get("aq-mode"), Some("3"));

    settings.rate_control = RateControl::Variable(1_000_000);
    let given = Given::new(encoder(EncoderBackend::Vpx9, STOCK), &settings);
    assert_eq!(given.get("minrate"), Some("0"));
    assert_eq!(given.get("maxrate"), Some("2000000"));
    assert_eq!(given.get("aq-mode"), None);
  }

  #[test]
  fn x264_always_gets_a_peak_equal_to_the_rate() {
    let mut settings = test_settings(VideoCodec::H264);
    for (rate_control, realtime, buffer) in [
      (RateControl::Constant(1_000_000), false, "1000000"),
      (RateControl::Variable(1_000_000), true, "2000000"),
      (RateControl::Variable(1_000_000), false, "4000000"),
      (RateControl::Variable(u32::MAX), false, "2000000000"),
    ] {
      settings.rate_control = rate_control;
      settings.realtime = realtime;
      let given = Given::new(encoder(EncoderBackend::X264, STOCK), &settings);
      assert_eq!(given.get("maxrate"), given.get("b"));
      assert_eq!(given.get("bufsize"), Some(buffer));
    }
  }

  #[test]
  fn layers_hold_their_rate_in_both_modes() {
    let mut settings = test_settings(VideoCodec::Vp9);
    settings.temporal_layers = 3;
    let given = Given::new(encoder(EncoderBackend::Vpx9, PATCHED), &settings);
    for name in ["b", "minrate", "maxrate"] {
      assert_eq!(given.get(name), Some("500000"));
    }
    assert_eq!(given.get("bufsize"), Some("1000000"));
    assert_eq!(given.get("aq-mode"), Some("3"));
    let given = Given::new(encoder(EncoderBackend::Aom, PATCHED), &settings);
    assert_eq!(given.get("minrate"), Some("500000"));
    assert_eq!(given.get("crf"), None);
  }

  #[test]
  fn huge_rates_stay_ints() {
    let mut settings = test_settings(VideoCodec::H264);
    settings.rate_control = RateControl::Variable(u32::MAX);
    for option in rate_options(&settings) {
      let value: i64 = option.value.parse().unwrap();
      assert!(value <= i64::from(i32::MAX), "{option:?}");
    }
  }

  #[test]
  fn realtime_has_no_periodic_key_frames_and_quality_keeps_the_defaults() {
    for (codec, backend) in [
      (VideoCodec::H264, EncoderBackend::X264),
      (VideoCodec::Hevc, EncoderBackend::X265),
      (VideoCodec::Vp8, EncoderBackend::Vpx8),
      (VideoCodec::Vp9, EncoderBackend::Vpx9),
      (VideoCodec::Av1, EncoderBackend::Aom),
      (VideoCodec::Av1, EncoderBackend::Rav1e),
      (VideoCodec::H264, EncoderBackend::Vaapi),
    ] {
      let mut settings = test_settings(codec);
      let given = Given::new(encoder(backend, STOCK), &settings);
      assert_eq!(given.get("g"), Some("536870912"), "{backend:?}");
      settings.realtime = false;
      let given = Given::new(encoder(backend, STOCK), &settings);
      assert_eq!(given.get("g"), None, "{backend:?}");
    }
  }

  #[test]
  fn x264_follows_the_codec_string() {
    let mut settings = test_settings(VideoCodec::H264);
    settings.profile = 66;
    settings.level = Some(31);
    let given = Given::new(encoder(EncoderBackend::X264, STOCK), &settings);
    assert_eq!(given.get("profile"), Some("baseline"));
    assert_eq!(given.get("level"), Some("31"));
    assert_eq!(given.get("tune"), Some("zerolatency"));
    assert_eq!(given.get("forced-idr"), Some("1"));

    settings.level = Some(11);
    settings.level_variant = LevelVariant::H264Level1b;
    settings.realtime = false;
    settings.rate_control = RateControl::Variable(100_000);
    (settings.width, settings.height) = (128, 96);
    let given = Given::new(encoder(EncoderBackend::X264, STOCK), &settings);
    assert_eq!(given.get("level"), Some("9"));
    assert_eq!(given.get("tune"), Some("zerolatency"));
  }

  #[test]
  fn x264_and_x265_quantizers_without_and_with_the_patch() {
    let mut settings = test_settings(VideoCodec::H264);
    settings.rate_control = RateControl::Quantizer;
    settings.realtime = false;
    let roi = EncoderCapabilities {
      frame_quantizer: FrameQuantizer::RegionOfInterest,
      ..STOCK
    };
    let given = Given::new(encoder(EncoderBackend::X264, roi), &settings);
    assert_eq!(given.get("b"), Some("0"));
    assert_eq!(given.get("crf"), Some("26"));
    assert_eq!(given.get("aq-strength"), Some("0.001"));
    assert_eq!(given.get("tune"), Some("zerolatency"));
    let given = Given::new(encoder(EncoderBackend::X264, PATCHED), &settings);
    assert_eq!(given.get("frame_qp"), Some("1"));
    assert_eq!(given.get("aq-mode"), Some("0"));

    settings = test_settings(VideoCodec::Hevc);
    settings.rate_control = RateControl::Quantizer;
    settings.level = Some(93);
    let given = Given::new(encoder(EncoderBackend::X265, roi), &settings);
    let params = given.get("x265-params").unwrap();
    assert!(params.contains("aq-strength=0.001"));
    assert!(!params.contains("level-idc"));
  }

  #[test]
  fn x265_gets_level_tier_and_low_delay() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.level = Some(123);
    settings.level_variant = LevelVariant::HevcHighTier;
    let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
    let params = given.get("x265-params").unwrap();
    assert!(params.contains("level-idc=41:high-tier=1"));
    assert_eq!(given.get("tune"), Some("zerolatency"));
    settings.realtime = false;
    let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
    assert_eq!(given.get("tune"), None);
  }

  #[test]
  fn x265_has_no_frame_threads_that_could_wait_for_ever() {
    let mut settings = test_settings(VideoCodec::Hevc);
    for realtime in [true, false] {
      settings.realtime = realtime;
      let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
      assert_eq!(given.get("threads"), Some("1"));
    }
  }

  #[test]
  fn x265_is_kept_from_what_crashes_it_in_small_pictures() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.level = Some(150);
    settings.realtime = false;
    let mut params = |width, height| {
      (settings.width, settings.height) = (width, height);
      let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
      given.get("x265-params").unwrap().to_owned()
    };
    assert!(params(320, 24).contains("level-idc=41:"));
    assert!(params(320, 32).contains("level-idc=50:"));
    assert!(params(48, 64).contains("cutree=0"));
    assert!(!params(50, 64).contains("cutree=0"));
  }

  #[test]
  fn vpx_layers_split_the_rate() {
    let mut settings = test_settings(VideoCodec::Vp8);
    settings.rate_control = RateControl::Constant(1_000_000);
    settings.temporal_layers = 3;
    settings.realtime = false;
    let stock = EncoderCapabilities {
      temporal_layers: TemporalLayers::TsParameters,
      ..STOCK
    };
    let given = Given::new(encoder(EncoderBackend::Vpx8, stock), &settings);
    assert_eq!(
      given.get("ts-parameters"),
      Some("ts_number_layers=3:ts_target_bitrate=500,700,1000:ts_layering_mode=3")
    );
    assert_eq!(given.get("error-resilient"), Some("1"));
    assert_eq!(given.get("keyint_min"), given.get("g"));

    settings.temporal_layers = 2;
    let given = Given::new(encoder(EncoderBackend::Vpx8, stock), &settings);
    assert_eq!(
      given.get("ts-parameters"),
      Some("ts_number_layers=2:ts_target_bitrate=600,1000:ts_layering_mode=2")
    );
    let given = Given::new(encoder(EncoderBackend::Vpx8, PATCHED), &settings);
    assert_eq!(given.get("ts-parameters"), None);
    assert_eq!(given.get("temporal_layers"), Some("2"));
  }

  #[test]
  fn vp8_gets_threads_for_huge_pictures_only() {
    let mut settings = test_settings(VideoCodec::Vp8);
    (settings.width, settings.height) = (1920, 1080);
    assert_eq!(vp8_threads(&settings, 64), 1);
    (settings.width, settings.height) = (3840, 2160);
    assert_eq!(vp8_threads(&settings, 4), 1);
    assert_eq!(vp8_threads(&settings, 16), 4);
    assert_eq!(vp8_threads(&settings, 1), 1);

    settings.realtime = false;
    (settings.width, settings.height) = (640, 360);
    assert_eq!(vp8_threads(&settings, 64), 1);
    (settings.width, settings.height) = (1920, 1080);
    assert_eq!(vp8_threads(&settings, 4), 1);
    assert_eq!(vp8_threads(&settings, 8), 2);
  }

  #[test]
  fn vp8_takes_its_time_in_quality_mode_only() {
    let mut settings = test_settings(VideoCodec::Vp8);
    settings.content = ContentHint::Screen;
    for (realtime, expected) in [
      (true, ["realtime", "-6", "12", "100"]),
      (false, ["good", "3", "2", "1"]),
    ] {
      settings.realtime = realtime;
      let given = Given::new(encoder(EncoderBackend::Vpx8, STOCK), &settings);
      let names = ["deadline", "cpu-used", "qmin", "static-thresh"];
      assert_eq!(names.map(|name| given.get(name).unwrap()), expected);
    }
  }

  #[test]
  fn vp9_tiles_follow_the_width() {
    let mut settings = test_settings(VideoCodec::Vp9);
    for (width, columns) in [
      (160, "0"),
      (640, "1"),
      (1280, "2"),
      (1920, "3"),
      (3840, "3"),
    ] {
      settings.width = width;
      let given = Given::new(encoder(EncoderBackend::Vpx9, STOCK), &settings);
      assert_eq!(given.get("tile-columns"), Some(columns), "{width}");
      assert_eq!(given.get("max-intra-rate"), Some("600"));
    }
  }

  #[test]
  fn aom_runs_at_chromiums_speeds() {
    let mut settings = test_settings(VideoCodec::Av1);
    let given = Given::new(encoder(EncoderBackend::Aom, STOCK), &settings);
    assert_eq!(given.get("usage"), Some("realtime"));
    assert_eq!(given.get("cpu-used"), Some("8"));
    assert_eq!(
      given.get("aom-params"),
      Some("max-intra-rate=300:cpu-used=9")
    );
    assert_eq!(given.get("crf"), Some("10"));

    settings.realtime = false;
    settings.rate_control = RateControl::Constant(1_000_000);
    settings.content = ContentHint::Screen;
    (settings.width, settings.height) = (1920, 1080);
    let given = Given::new(encoder(EncoderBackend::Aom, STOCK), &settings);
    assert_eq!(given.get("usage"), Some("realtime"));
    assert_eq!(given.get("cpu-used"), Some("7"));
    assert_eq!(
      given.get("aom-params"),
      Some("max-intra-rate=300:tune-content=screen")
    );
    assert_eq!(given.get("crf"), None);
    assert_eq!(given.get("threads"), Some("8"));
    assert_eq!(given.get("tile-columns"), Some("2"));
    assert_eq!(given.get("tile-rows"), Some("1"));
  }

  #[test]
  fn aom_tiles_fit_long_pictures() {
    let mut settings = test_settings(VideoCodec::Av1);
    for (width, height, columns, rows) in [
      (4096, 16, "0", "0"),
      (4097, 2, "1", "0"),
      (16_384, 60, "2", "0"),
      (60, 16_384, "0", "1"),
      (1280, 720, "1", "1"),
    ] {
      (settings.width, settings.height) = (width, height);
      let given = Given(options(
        &encoder(EncoderBackend::Aom, STOCK),
        &settings,
        ColorTags::default(),
        4,
      ));
      let tiles = (given.get("tile-columns"), given.get("tile-rows"));
      assert_eq!(tiles, (Some(columns), Some(rows)), "{width}x{height}");
    }
  }

  #[test]
  fn rav1e_is_told_to_be_fast() {
    let mut settings = test_settings(VideoCodec::Av1);
    (settings.width, settings.height) = (1280, 720);
    let given = Given::new(encoder(EncoderBackend::Rav1e, STOCK), &settings);
    assert_eq!(given.get("speed"), Some("10"));
    assert_eq!(given.get("tiles"), Some("4"));
    assert!(
      given
        .get("rav1e-params")
        .unwrap()
        .contains("low_latency=true")
    );
    settings.realtime = false;
    let given = Given::new(encoder(EncoderBackend::Rav1e, STOCK), &settings);
    assert_eq!(given.get("speed"), Some("8"));
    assert_eq!(given.get("rav1e-params"), Some("level=3.1"));
  }

  #[test]
  fn rav1e_is_told_the_lowest_level_that_fits() {
    let mut settings = test_settings(VideoCodec::Av1);
    for (width, height, frame_rate, bit_rate, level) in [
      (320, 192, 30, 1_500_000, Some(0)),
      (320, 192, 30, 1_500_001, Some(1)),
      (320, 192, 1000, 500_000, Some(8)),
      (1920, 1080, 30, 5_000_000, Some(8)),
      (1920, 1080, 60, 5_000_000, Some(9)),
      (3840, 2160, 60, 25_000_000, Some(13)),
      (64, 4104, 30, 500_000, Some(12)),
      (7680, 4320, 120, 25_000_000, Some(18)),
      (64, 16_384, 30, 500_000, None),
      (320, 192, 30, 160_000_001, None),
    ] {
      (settings.width, settings.height) = (width, height);
      settings.frame_rate = Some(AVRational::new(frame_rate, 1));
      settings.rate_control = RateControl::Variable(bit_rate);
      assert_eq!(av1_level(&settings), level, "{width}x{height}");
    }
  }

  #[test]
  fn rav1e_evens_out_a_constant_rate_over_a_second() {
    let mut settings = test_settings(VideoCodec::Av1);
    settings.realtime = false;
    settings.rate_control = RateControl::Constant(1_000_000);
    for (num, den, frames) in [(30, 1, 30), (30_000, 1001, 30), (1, 2, 12), (1000, 1, 240)] {
      settings.frame_rate = Some(AVRational::new(num, den));
      let given = Given::new(encoder(EncoderBackend::Rav1e, STOCK), &settings);
      let expected = format!(":reservoir_frame_delay={frames}");
      assert!(given.get("rav1e-params").unwrap().ends_with(&expected));
    }
  }

  const HARDWARE: [EncoderBackend; 7] = [
    EncoderBackend::VideoToolbox,
    EncoderBackend::Nvenc,
    EncoderBackend::Vaapi,
    EncoderBackend::Qsv,
    EncoderBackend::Amf,
    EncoderBackend::MediaFoundation,
    EncoderBackend::V4l2m2m,
  ];

  #[test]
  fn hardware_in_realtime_never_waits_for_later_frames() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let settings = test_settings(codec);
      let given = |backend| Given::new(encoder(backend, STOCK), &settings);
      for backend in HARDWARE {
        assert_eq!(given(backend).get("bf"), Some("0"), "{backend:?}");
      }
      assert_eq!(given(EncoderBackend::Nvenc).get("delay"), Some("0"));
      for backend in [
        EncoderBackend::Vaapi,
        EncoderBackend::Qsv,
        EncoderBackend::Amf,
      ] {
        let given = given(backend);
        assert_eq!(given.get("async_depth"), Some("1"), "{backend:?}");
      }
      for backend in [EncoderBackend::Amf, EncoderBackend::MediaFoundation] {
        assert_eq!(given(backend).get("flags"), Some("+low_delay"));
      }
    }
  }

  #[test]
  fn hardware_reorders_nothing_except_on_macos() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let mut settings = test_settings(codec);
      settings.realtime = false;
      for backend in HARDWARE {
        let given = Given::new(encoder(backend, STOCK), &settings);
        let frames = if backend == EncoderBackend::VideoToolbox {
          "2"
        } else {
          "0"
        };
        assert_eq!(given.get("bf"), Some(frames), "{backend:?}");
      }
    }
  }

  #[test]
  fn hardware_key_frame_distances_fit_their_fields() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let settings = test_settings(codec);
      let distance = |backend| {
        let given = Given::new(encoder(backend, STOCK), &settings);
        given.get("g").unwrap().parse::<i32>().unwrap()
      };
      // mfxU16 GopPicSize
      assert_eq!(distance(EncoderBackend::Qsv), 65535);
      assert_eq!(distance(EncoderBackend::MediaFoundation), 65535);
      assert_eq!(distance(EncoderBackend::Amf), 0);
      assert_eq!(distance(EncoderBackend::Nvenc), 1 << 29);
      assert_eq!(distance(EncoderBackend::Vaapi), 1 << 29);
    }
  }

  #[test]
  fn hardware_follows_the_bitrate_mode() {
    let mut settings = test_settings(VideoCodec::H264);
    for (rate_control, nvenc, media_foundation, maxrate) in [
      (RateControl::Constant(1_000_000), "cbr", "cbr", "1000000"),
      (RateControl::Variable(1_000_000), "vbr", "pc_vbr", "2000000"),
    ] {
      settings.rate_control = rate_control;
      let given = Given::new(encoder(EncoderBackend::Nvenc, STOCK), &settings);
      assert_eq!(given.get("rc"), Some(nvenc));
      let given = Given::new(encoder(EncoderBackend::MediaFoundation, STOCK), &settings);
      assert_eq!(given.get("rate_control"), Some(media_foundation));
      assert_eq!(given.get("hw_encoding"), Some("1"));
      // The mode of the others follows from the rates.
      for backend in HARDWARE {
        let given = Given::new(encoder(backend, STOCK), &settings);
        assert_eq!(given.get("maxrate"), Some(maxrate), "{backend:?}");
        assert_eq!(given.get("look_ahead"), None, "{backend:?}");
      }
    }
  }

  #[test]
  fn hardware_writes_the_profile_of_the_codec_string() {
    let mut settings = test_settings(VideoCodec::H264);
    for (profile, short, long, number) in [
      (66, "baseline", "constrained_baseline", "66"),
      (77, "main", "main", "77"),
      (100, "high", "high", "100"),
    ] {
      settings.profile = profile;
      let profile = |backend| {
        let given = Given::new(encoder(backend, STOCK), &settings);
        given.get("profile").map(str::to_owned)
      };
      for backend in [EncoderBackend::Nvenc, EncoderBackend::Qsv] {
        assert_eq!(profile(backend).as_deref(), Some(short));
      }
      for backend in [EncoderBackend::Vaapi, EncoderBackend::Amf] {
        assert_eq!(profile(backend).as_deref(), Some(long));
      }
      let media_foundation = profile(EncoderBackend::MediaFoundation);
      assert_eq!(media_foundation.as_deref(), Some(number));
    }
  }

  #[test]
  fn amf_gets_the_level_it_would_not_find_itself() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.level = Some(120);
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("level"), Some("120"));
    assert_eq!(given.get("profile_tier"), Some("main"));
    settings.level_variant = LevelVariant::HevcHighTier;
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("profile_tier"), Some("high"));

    settings = test_settings(VideoCodec::H264);
    settings.level = Some(9);
    settings.level_variant = LevelVariant::H264Level1b;
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("level"), Some("10"));
    let given = Given::new(encoder(EncoderBackend::Nvenc, STOCK), &settings);
    assert_eq!(given.get("level"), None);
  }

  #[test]
  fn patched_switches_are_only_set_when_present() {
    let settings = test_settings(VideoCodec::Vp9);
    let given = Given::new(encoder(EncoderBackend::Vpx9, STOCK), &settings);
    assert_eq!(given.get("live_config"), None);
    assert_eq!(given.get("encoder_flush"), None);
    let given = Given::new(encoder(EncoderBackend::Vpx9, PATCHED), &settings);
    assert_eq!(given.get("live_config"), Some("1"));
    assert_eq!(given.get("encoder_flush"), Some("1"));
  }

  #[test]
  fn colour_and_headers_are_passed_on() {
    let mut settings = test_settings(VideoCodec::H264);
    settings.global_header = true;
    let color = ColorTags {
      primaries: AVColorPrimaries::Bt2020,
      transfer: AVColorTransferCharacteristic::Smpte2084,
      matrix: AVColorSpace::Bt2020Ncl,
      range: AVColorRange::Jpeg,
    };
    let given = Given(options(
      &encoder(EncoderBackend::X264, STOCK),
      &settings,
      color,
      8,
    ));
    assert_eq!(given.get("color_primaries"), Some("9"));
    assert_eq!(given.get("color_trc"), Some("16"));
    assert_eq!(given.get("colorspace"), Some("9"));
    assert_eq!(given.get("color_range"), Some("2"));
    assert_eq!(given.get("flags"), Some("+frame_duration+global_header"));
  }

  /// Every software encoder of this build must know every option it is given.
  #[test]
  fn software_encoders_accept_all_their_options() {
    for codec in [
      VideoCodec::H264,
      VideoCodec::Hevc,
      VideoCodec::Vp8,
      VideoCodec::Vp9,
      VideoCodec::Av1,
    ] {
      for rate_control in [
        RateControl::Constant(300_000),
        RateControl::Variable(300_000),
        RateControl::Quantizer,
      ] {
        for content in [ContentHint::Camera, ContentHint::Screen] {
          for temporal_layers in 1..=3 {
            for realtime in [true, false] {
              let mut settings = test_settings(codec);
              settings.rate_control = rate_control;
              settings.content = content;
              settings.temporal_layers = temporal_layers;
              settings.realtime = realtime;
              let Ok(encoder) = EncoderCandidate::software(&settings) else {
                continue;
              };
              let mut context = CodecContext::new_encoder_by_name(encoder.name).unwrap();
              let given = options(&encoder, &settings, ColorTags::default(), 4);
              apply(&mut context, &encoder, &given).unwrap();
            }
          }
        }
      }
    }
  }

  /// What FFmpeg refuses for a hardware encoder is only a warning at run time, so every hardware
  /// encoder of this build has to know every option here. Applying them needs no device.
  #[test]
  fn hardware_encoders_know_all_their_options() {
    let mut found = 0;
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      for profile in [66, 77, 100] {
        for rate_control in [
          RateControl::Constant(300_000),
          RateControl::Variable(300_000),
        ] {
          for realtime in [true, false] {
            let mut settings = test_settings(codec);
            if codec == VideoCodec::H264 {
              settings.profile = profile;
              settings.level = Some(31);
            }
            settings.rate_control = rate_control;
            settings.realtime = realtime;
            for backend in HARDWARE {
              let Some(encoder) = EncoderCandidate::hardware(&settings, backend) else {
                continue;
              };
              found += 1;
              let mut context = CodecContext::new_encoder_by_name(encoder.name).unwrap();
              for option in options(&encoder, &settings, ColorTags::default(), 4) {
                let set = set_option(&mut context, &option);
                assert!(set.is_ok(), "{} {option:?}: {set:?}", encoder.name);
              }
            }
          }
        }
      }
    }
    // The archives of the package have at least one hardware API on every platform but these.
    let without = cfg!(target_arch = "arm") || cfg!(target_env = "musl");
    assert!(found > 0 || without);
  }

  #[test]
  fn a_refused_option_is_an_error_for_software() {
    let settings = test_settings(VideoCodec::H264);
    let encoder = EncoderCandidate::software(&settings).unwrap();
    let mut context = CodecContext::new_encoder_by_name(encoder.name).unwrap();
    let refused = [EncoderOption {
      name: "no-such-option",
      value: "1".into(),
    }];
    let error = apply(&mut context, &encoder, &refused).unwrap_err();
    assert!(error.to_string().contains("no-such-option"));
  }
}
