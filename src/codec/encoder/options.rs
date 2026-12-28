//! Translates settings into AVOptions, one function per encoder.
//!
//! `options()` is pure, so what an encoder is told can be tested without opening it.

use std::ffi::CString;

use crate::codec::{CodecContext, CodecError, CodecResult};
use crate::ffi::avutil::{av_opt_set, opt_flag};
use crate::ffi::check_error;

use super::backend::{EncoderBackend, EncoderCandidate, FrameQuantizer, TemporalLayers};
use super::level;
use super::settings::{ColorTags, ContentHint, RateControl, VideoCodec, VideoEncoderSettings};
use super::x264_rate;

mod hardware;

use hardware::hardware;
pub use hardware::vaapi_low_power;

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

/// All options for opening `encoder` with `settings` for frames with the colour `color`. The
/// description of the stream has the rates and the level of `declared`.
pub fn options(
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  declared: &VideoEncoderSettings,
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
    EncoderBackend::X264 => x264(&mut options, encoder, settings, declared),
    EncoderBackend::X265 => x265(&mut options, encoder, settings, declared),
    EncoderBackend::Vpx8 => vpx8(&mut options, encoder, settings, cores),
    EncoderBackend::Vpx9 => vpx9(&mut options, encoder, settings, cores),
    EncoderBackend::Aom => aom(&mut options, encoder, settings, cores),
    EncoderBackend::Rav1e => rav1e(&mut options, settings, declared, cores),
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
  let rate = settings.rate_control.bit_rate()?;
  Some(bitrate_in_range(rate, settings))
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

fn x264(
  options: &mut Options,
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  declared: &VideoEncoderSettings,
) {
  options.set("preset", "superfast");
  if !settings.realtime {
    // Up to 0.5 dB, and about 1 dB on screens, for 1.4 times the time (Baseline: 1.1 times and up to
    // 0.4 dB). The slower presets take 1.4 to 4 times as long, and without a lookahead some pictures
    // at 1080p get worse with them.
    options.set("partitions", "i8x8,i4x4,p8x8");
    // Baseline has no CABAC, and only that has SIMD code for the trellis: Baseline would take 1.5 to
    // 2.2 times as long with it, for nothing in camera pictures and 0.4 dB on screens.
    if settings.profile != 66 {
      options.set("trellis", 1);
    }
  }
  // In both latency modes: Chrome's H.264 streams never have B-frames, and applications hand
  // the chunks to muxers that need ascending timestamps. Many also wait for the chunk of a frame
  // before they send the next, which rules out a lookahead (0.2 to 0.6 dB) and frame threads.
  options.set("tune", "zerolatency");
  // x264 picks its own number of threads from the cores and the picture height.
  options.set("threads", 0);
  options.set("forced-idr", 1);
  options.set("profile", h264_profile_name(settings.profile));
  if let Some(level) = level::h264_level(declared, declared.encoder_frame_rate().as_f64()) {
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

/// The base quantizer of an encoder that is told the wanted one frame by frame, or moved there by a
/// region of interest. x264 writes it into the picture parameter set, and takes the same when it
/// keeps a rate, so the description stays when `bitrateMode` changes.
pub const BASE_QP: i32 = 26;

fn whole_frame_quantizer(options: &mut Options, encoder: &EncoderCandidate) {
  match encoder.capabilities.frame_quantizer {
    FrameQuantizer::FrameQp => {
      options
        .set("crf", BASE_QP)
        .set("aq-mode", 0)
        .set("frame_qp", 1);
    }
    FrameQuantizer::RegionOfInterest => {
      // Regions work through adaptive quantization: a strength of 0 would turn both off.
      options
        .set("crf", BASE_QP)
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

/// Whether the pictures have a size that x265 cannot use `cutree` with.
///
/// The AVX code behind it always writes four numbers, into a buffer with one for every 16 pixels
/// of the width. And above 720p x265 expects 2.5 times the bits with it that the pictures then
/// take, and corrects that only after 75 frames: short clips had two thirds of their rate.
fn cutree_fails(settings: &VideoEncoderSettings) -> bool {
  settings.width <= 48 || settings.width.div_ceil(16) * settings.height.div_ceil(16) > 3600
}

/// Whether pictures come out in another order than they are shown in.
fn x265_reorders(settings: &VideoEncoderSettings) -> bool {
  // B-frames need the bits of a new page before it is sharp.
  let shows_pages = settings.content == ContentHint::Screen && settings.holds_rate();
  !settings.is_low_delay() && !shows_pages
}

/// Whether x265 writes the same parameter sets with both settings of a stream, apart from a level
/// and the timing in the SPS, which it derives from the rates. No picture refers to these two.
pub fn x265_describes_same(a: &VideoEncoderSettings, b: &VideoEncoderSettings) -> bool {
  let decides = |settings: &VideoEncoderSettings| {
    let has_quantizers = settings.rate_control == RateControl::Quantizer;
    (
      has_quantizers,
      settings.is_low_delay(),
      x265_reorders(settings),
    )
  };
  decides(a) == decides(b)
}

fn x265(
  options: &mut Options,
  encoder: &EncoderCandidate,
  settings: &VideoEncoderSettings,
  declared: &VideoEncoderSettings,
) {
  // x265 writes to stderr on its own; errors are the only thing worth that.
  // Its open GOPs start with a CRA picture, which is no key frame for WebCodecs.
  let mut params = vec!["log-level=error".to_string(), "open-gop=0".to_string()];
  if settings.width == 32 {
    // x265 without our patches fails to extend the right border of a picture that is one coding tree
    // unit wide, and what it predicts from there gets worse with every picture. 16 samples have no
    // smaller unit.
    params.push("ctu=16".into());
  }

  // One frame thread. More of them save about 10 % of the time on 4 cores, but the first pictures
  // of a clip get 1 to 2 dB worse. x265 can also miss a wakeup then while it drains and wait for
  // ever, once in some thousand flushes. Wavefronts still use the other cores.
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
        options.set("crf", BASE_QP);
        params.extend(["aq-mode=1", "aq-strength=0.001", "ipratio=1", "qcomp=1"].map(String::from));
      }
      FrameQuantizer::FrameQp => {
        options.set("crf", DEFAULT_QP).set("frame_qp", 1);
        params.push("aq-mode=0".into());
      }
      FrameQuantizer::MaxQuantizer | FrameQuantizer::Unsupported => {}
    }
  } else {
    // Not with quantizers: a level would add the rate buffer that overrides them. This is not the
    // level of the first encoder, because x265 lowers the bit rate to what its level allows.
    let frame_rate = encoder.frame_rate(settings, declared).as_f64();
    if let Some((level, high_tier)) = level::hevc_level(settings, frame_rate) {
      params.push(format!("level-idc={}", level / 3));
      params.push(format!("high-tier={}", i32::from(high_tier)));
    }
    if !settings.is_low_delay() {
      if cutree_fails(settings) {
        // It implies this qcomp, which gives the first pictures the bits that later ones build on.
        params.push("cutree=0:qcomp=1".into());
      }
      if !x265_reorders(settings) {
        options.set("bf", 0);
      }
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
    // Three times the work for 0.1 to 1.3 dB at the same rate, and 3 to 6 dB on screens. The good
    // deadline takes twice as long again for less than half of that, and misses the rate.
    .set("cpu-used", if settings.realtime { 7 } else { 4 })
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
  if !settings.has_open_ended_gop() {
    // The distance of x264 and x265. The default is 128 frames, and a variable rate never saves
    // the bits of a key frame elsewhere.
    options.set("g", 250);
  }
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
    // With three layers in realtime mode, libaom 3.13 counts the neighbours for warped motion before
    // it merges blocks. Decoders count them after that, and lose their place in the stream.
    params.push("enable-warped-motion=0");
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
  let bit_rate = settings.rate_control.bit_rate().map_or(0.0, f64::from);
  let samples = width * height;
  let rate = samples * settings.encoder_frame_rate().as_f64();
  let needs = [samples, width, height, rate, bit_rate];
  let fits = |(_, limits): &&Av1Level| needs.iter().zip(limits).all(|(need, limit)| need <= limit);
  AV1_LEVELS.iter().find(fits).map(|(index, _)| *index)
}

fn rav1e(
  options: &mut Options,
  settings: &VideoEncoderSettings,
  declared: &VideoEncoderSettings,
  cores: usize,
) {
  let threads = settings.thread_count(cores);
  options
    .set("speed", if settings.realtime { 10 } else { 8 })
    .set("threads", threads)
    .set("tiles", threads);
  let mut params = Vec::new();
  // rav1e writes the level without limits unless it is told one, which players may refuse. Nothing
  // else in the sequence header depends on the rates, and rav1e does not limit them to the level.
  if let Some(level) = av1_level(declared) {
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
  use crate::codec::encoder::settings::{LevelVariant, test_settings};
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

  pub const STOCK: EncoderCapabilities = EncoderCapabilities {
    live_rate: false,
    live_frame_rate: false,
    live_rate_option: false,
    frame_quantizer: FrameQuantizer::Unsupported,
    temporal_layers: TemporalLayers::Unsupported,
    resumes_after_flush: false,
    flush_option: false,
  };

  pub fn encoder(backend: EncoderBackend, capabilities: EncoderCapabilities) -> EncoderCandidate {
    EncoderCandidate {
      name: "test",
      backend,
      capabilities,
      takes_nv12: false,
    }
  }

  pub struct Given(Vec<EncoderOption>);

  impl Given {
    pub fn new(encoder: EncoderCandidate, settings: &VideoEncoderSettings) -> Self {
      Self::again(encoder, settings, settings)
    }

    /// For an encoder that is opened again in a stream that started with `declared`.
    pub fn again(
      encoder: EncoderCandidate,
      settings: &VideoEncoderSettings,
      declared: &VideoEncoderSettings,
    ) -> Self {
      Self(options(
        &encoder,
        settings,
        declared,
        ColorTags::default(),
        8,
      ))
    }

    /// The value that counts: the last one.
    pub fn get(&self, name: &str) -> Option<&str> {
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
  fn periodic_key_frames_are_for_quality_only() {
    for (codec, backend, distance) in [
      (VideoCodec::H264, EncoderBackend::X264, None),
      (VideoCodec::Hevc, EncoderBackend::X265, None),
      (VideoCodec::Vp8, EncoderBackend::Vpx8, None),
      (VideoCodec::Vp9, EncoderBackend::Vpx9, Some("250")),
      (VideoCodec::Av1, EncoderBackend::Aom, None),
      (VideoCodec::Av1, EncoderBackend::Rav1e, None),
      (VideoCodec::H264, EncoderBackend::Vaapi, None),
    ] {
      let mut settings = test_settings(codec);
      let given = Given::new(encoder(backend, STOCK), &settings);
      assert_eq!(given.get("g"), Some("536870912"), "{backend:?}");
      settings.realtime = false;
      let given = Given::new(encoder(backend, STOCK), &settings);
      assert_eq!(given.get("g"), distance, "{backend:?}");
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
  fn x265_has_one_frame_thread() {
    let mut settings = test_settings(VideoCodec::Hevc);
    for capabilities in [STOCK, PATCHED] {
      for realtime in [true, false] {
        settings.realtime = realtime;
        let given = Given::new(encoder(EncoderBackend::X265, capabilities), &settings);
        assert_eq!(given.get("threads"), Some("1"));
      }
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
  fn x265_does_without_cutree_above_720p() {
    let mut settings = test_settings(VideoCodec::Hevc);
    for (realtime, width, height, without) in [
      (false, 1280, 720, false),
      (false, 1296, 720, true),
      (false, 1080, 1920, true),
      // The low delay turns it off anyway
      (true, 1920, 1080, false),
    ] {
      settings.realtime = realtime;
      (settings.width, settings.height) = (width, height);
      let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
      let params = given.get("x265-params").unwrap();
      assert_eq!(params.contains("cutree=0:qcomp=1"), without, "{params}");
    }
  }

  #[test]
  fn x265_shows_a_screen_without_b_frames_at_a_constant_rate() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.realtime = false;
    settings.content = ContentHint::Screen;
    for (rate_control, b_frames) in [
      (RateControl::Constant(1_000_000), Some("0")),
      (RateControl::Variable(1_000_000), None),
    ] {
      settings.rate_control = rate_control;
      let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
      assert_eq!(given.get("bf"), b_frames);
    }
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
  fn x264_and_vp9_take_more_time_in_quality_mode() {
    for (codec, backend, name, [realtime, quality]) in [
      (
        VideoCodec::H264,
        EncoderBackend::X264,
        "trellis",
        [None, Some("1")],
      ),
      (
        VideoCodec::Vp9,
        EncoderBackend::Vpx9,
        "cpu-used",
        [Some("7"), Some("4")],
      ),
    ] {
      let mut settings = test_settings(codec);
      for (is_realtime, expected) in [(true, realtime), (false, quality)] {
        settings.realtime = is_realtime;
        let given = Given::new(encoder(backend, STOCK), &settings);
        assert_eq!(given.get(name), expected, "{backend:?}");
      }
    }
  }

  #[test]
  fn x264_has_no_trellis_in_baseline() {
    let mut settings = test_settings(VideoCodec::H264);
    settings.realtime = false;
    for (profile, trellis) in [
      (66, None),
      (77, Some("1")),
      (100, Some("1")),
      (110, Some("1")),
    ] {
      settings.profile = profile;
      let given = Given::new(encoder(EncoderBackend::X264, STOCK), &settings);
      assert_eq!(given.get("trellis"), trellis, "{profile}");
      assert_eq!(given.get("partitions"), Some("i8x8,i4x4,p8x8"));
    }
  }

  #[test]
  fn x265_has_two_columns_in_a_picture_of_32_samples() {
    let mut settings = test_settings(VideoCodec::Hevc);
    for (width, expected) in [(16, false), (32, true), (34, false), (320, false)] {
      settings.width = width;
      let given = Given::new(encoder(EncoderBackend::X265, STOCK), &settings);
      let params = given.get("x265-params").unwrap();
      assert_eq!(params.contains("ctu=16"), expected, "{width}");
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
  fn an_encoder_that_is_opened_again_keeps_to_the_description() {
    for (codec, backend, name) in [
      (VideoCodec::H264, EncoderBackend::X264, "level"),
      (VideoCodec::Av1, EncoderBackend::Rav1e, "rav1e-params"),
    ] {
      let mut first = test_settings(codec);
      (first.width, first.height, first.realtime) = (1280, 720, false);
      let encoder = encoder(backend, STOCK);
      let level = Given::new(encoder, &first).get(name).unwrap().to_owned();
      let mut faster = first.clone();
      faster.frame_rate = Some(AVRational::new(240, 1));
      faster.rate_control = RateControl::Variable(30_000_000);
      assert_ne!(Given::new(encoder, &faster).get(name), Some(&*level));
      let given = Given::again(encoder, &faster, &first);
      assert_eq!(given.get(name), Some(&*level), "{backend:?}");
      assert_eq!(given.get("b"), Some("30000000"));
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

  pub const HARDWARE: [EncoderBackend; 7] = [
    EncoderBackend::VideoToolbox,
    EncoderBackend::Nvenc,
    EncoderBackend::Vaapi,
    EncoderBackend::Qsv,
    EncoderBackend::Amf,
    EncoderBackend::MediaFoundation,
    EncoderBackend::V4l2m2m,
  ];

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
              let given = options(&encoder, &settings, &settings, ColorTags::default(), 4);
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
      let levels: &[Option<u8>] = match codec {
        VideoCodec::H264 => &[None, Some(31)],
        VideoCodec::Hevc => &[None, Some(120)],
        VideoCodec::Av1 => &[None, Some(4), Some(31)],
        VideoCodec::Vp8 | VideoCodec::Vp9 => &[None],
      };
      let profiles: &[u8] = match codec {
        VideoCodec::H264 => &[66, 77, 100],
        VideoCodec::Hevc => &[1],
        VideoCodec::Av1 | VideoCodec::Vp8 | VideoCodec::Vp9 => &[0],
      };
      for &level in levels {
        for &profile in profiles {
          for rate_control in [
            RateControl::Constant(300_000),
            RateControl::Variable(300_000),
          ] {
            for realtime in [true, false] {
              let mut settings = test_settings(codec);
              settings.profile = profile;
              settings.level = level;
              settings.rate_control = rate_control;
              settings.realtime = realtime;
              for backend in HARDWARE {
                let Some(encoder) = EncoderCandidate::hardware(&settings, backend) else {
                  continue;
                };
                found += 1;
                let mut context = CodecContext::new_encoder_by_name(encoder.name).unwrap();
                for option in options(&encoder, &settings, &settings, ColorTags::default(), 4) {
                  let set = set_option(&mut context, &option);
                  assert!(set.is_ok(), "{} {option:?}: {set:?}", encoder.name);
                }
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
