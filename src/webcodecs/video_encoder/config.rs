//! Turns a VideoEncoderConfig into what the encoder session and the output need.
//! configure() and isConfigSupported() both ask here, so they cannot disagree.

use crate::codec::encoder::{
  ContentHint, EncoderCandidate, EncoderPlan, LevelVariant, RateControl, VideoCodec,
  VideoEncoderSettings,
};
use crate::ffi::AVRational;
use crate::webcodecs::{
  AlphaOption, AvcBitstreamFormat, HardwareAcceleration, HevcBitstreamFormat, LatencyMode,
  VideoEncoderBitrateMode, VideoEncoderConfig,
};

use super::codec::CodecSelection;
use super::hardware;
use super::output::OutputFormat;

pub(super) struct ResolvedConfig {
  pub plan: EncoderPlan,
  pub format: OutputFormat,
}

const MAX_DIMENSION: u32 = 16384;
/// VP8 stores sizes in 14 bits.
const MAX_VP8_DIMENSION: u32 = 16383;
/// The smallest coding tree unit of HEVC.
const MIN_HEVC_DIMENSION: u32 = 16;

/// Why the config is invalid, as opposed to not supported. The order of the checks is
/// Chrome's.
pub(super) fn type_error(config: &VideoEncoderConfig) -> Option<&'static str> {
  if config
    .codec
    .as_ref()
    .is_none_or(|codec| codec.trim().is_empty())
  {
    return Some("codec is required");
  }
  match config.width {
    None => return Some("width is required"),
    Some(0) => return Some("width must be greater than 0"),
    Some(_) => {}
  }
  match config.height {
    None => return Some("height is required"),
    Some(0) => return Some("height must be greater than 0"),
    Some(_) => {}
  }
  // An integer in WebIDL, so a fraction below 1 is 0.
  if config
    .bitrate
    .is_some_and(|bitrate| bitrate.is_nan() || bitrate < 1.0)
  {
    return Some("bitrate must be greater than 0");
  }
  // The output decoderConfig copies the display size to displayAspectWidth and
  // displayAspectHeight, which VideoDecoder also requires together.
  match (config.display_width, config.display_height) {
    (Some(_), None) | (None, Some(_)) => {
      Some("Invalid display size; both height and width must be set together.")
    }
    (Some(0), _) => Some("displayWidth must be greater than 0"),
    (_, Some(0)) => Some("displayHeight must be greater than 0"),
    _ => None,
  }
}

/// Resolve a config without type errors, or say why it is not supported.
pub(super) fn resolve(config: &VideoEncoderConfig) -> Result<ResolvedConfig, String> {
  let codec_string = config.codec.as_deref().unwrap_or_default();
  let selection = CodecSelection::parse(codec_string)
    .ok_or_else(|| format!("Unsupported codec: {codec_string}"))?;
  let (width, height) = (config.width.unwrap_or(0), config.height.unwrap_or(0));

  let frame_rate = match config.framerate {
    Some(value) => {
      Some(frame_rate(value).ok_or_else(|| format!("Unsupported framerate: {value}"))?)
    }
    None => None,
  };
  let temporal_layers = match config.scalability_mode.as_deref() {
    None | Some("L1T1") => 1,
    Some("L1T2") => 2,
    Some("L1T3") => 3,
    Some(mode) => return Err(format!("Unsupported scalability mode: {mode}")),
  };
  let length_prefixed = match selection.codec {
    VideoCodec::H264 => {
      let format = config.avc.as_ref().and_then(|avc| avc.format);
      format != Some(AvcBitstreamFormat::Annexb)
    }
    VideoCodec::Hevc => {
      let format = config.hevc.as_ref().and_then(|hevc| hevc.format);
      format != Some(HevcBitstreamFormat::Annexb)
    }
    VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1 => false,
  };

  let mut settings = VideoEncoderSettings {
    codec: selection.codec,
    profile: selection.profile,
    level: selection.level,
    level_variant: selection.level_variant,
    width,
    height,
    bit_depth: selection.bit_depth,
    chroma: selection.chroma,
    alpha: config.alpha == Some(AlphaOption::Keep),
    frame_rate,
    rate_control: RateControl::Quantizer,
    realtime: config.latency_mode == Some(LatencyMode::Realtime),
    temporal_layers,
    content: match config.content_hint.as_deref() {
      Some("detail" | "text") => ContentHint::Screen,
      _ => ContentHint::Camera,
    },
    // The av1C record needs the sequence header.
    global_header: length_prefixed || selection.codec == VideoCodec::Av1,
  };
  settings.rate_control = rate_control(config, &settings);

  let preference = config.hardware_acceleration.unwrap_or_default();
  if let Some(problem) = size_problem(&settings).or_else(|| alpha_problem(&settings, preference)) {
    return Err(problem);
  }
  let format = OutputFormat {
    codec_string: codec_string.to_string(),
    codec: selection.codec,
    width,
    height,
    display_size: config.display_width.zip(config.display_height),
    length_prefixed,
    alpha: settings.alpha,
  };
  Ok(ResolvedConfig {
    plan: EncoderPlan {
      software: EncoderCandidate::software(&settings)?,
      hardware: hardware::plan(&settings, preference),
      settings,
    },
    format,
  })
}

fn rate_control(config: &VideoEncoderConfig, settings: &VideoEncoderSettings) -> RateControl {
  let rate = match config.bitrate {
    // The conversion saturates.
    Some(bitrate) => bitrate as u32,
    None => VideoEncoderSettings::default_bitrate(
      settings.width,
      settings.height,
      settings.frame_rate_or_default(),
    ),
  };
  match config.bitrate_mode.unwrap_or_default() {
    VideoEncoderBitrateMode::Constant => RateControl::Constant(rate),
    VideoEncoderBitrateMode::Variable => RateControl::Variable(rate),
    VideoEncoderBitrateMode::Quantizer => RateControl::Quantizer,
  }
}

/// A frame rate as a fraction with as many decimals as an int holds. Chrome has the same
/// limits.
fn frame_rate(value: f64) -> Option<AVRational> {
  if !(0.0001..=1e9).contains(&value) {
    return None;
  }
  let den = match value {
    ..2e3 => 1_000_000,
    ..2e6 => 1_000,
    _ => 1,
  };
  let num = (value * f64::from(den)).round() as i32;
  let (mut a, mut b) = (num, den);
  while b != 0 {
    (a, b) = (b, a % b);
  }
  Some(AVRational::new(num / a, den / a))
}

fn size_problem(settings: &VideoEncoderSettings) -> Option<String> {
  let (width, height) = (settings.width, settings.height);
  let limit = match settings.codec {
    VideoCodec::Vp8 => MAX_VP8_DIMENSION,
    _ => MAX_DIMENSION,
  };
  if width > limit || height > limit {
    return Some("Dimensions exceed maximum supported size".into());
  }
  if !matches!(settings.codec, VideoCodec::H264 | VideoCodec::Hevc) {
    return None;
  }
  if width % 2 != 0 || height % 2 != 0 {
    return Some(format!(
      "{:?} needs an even width and height",
      settings.codec
    ));
  }
  if settings.codec == VideoCodec::Hevc && width.min(height) < MIN_HEVC_DIMENSION {
    return Some("The picture is smaller than a HEVC coding tree unit".into());
  }
  let level = settings.level?;
  let fits = if settings.codec == VideoCodec::H264 {
    fits_h264_level(settings, level)
  } else {
    fits_hevc_level(settings, level)
  };
  (!fits).then(|| format!("{width}x{height} is too large for the level in the codec string"))
}

/// Table A-1 of the H.264 specification. Like Chrome, only the picture size counts: the frame
/// rate is a hint, and frames may come at any pace.
fn fits_h264_level(settings: &VideoEncoderSettings, level: u8) -> bool {
  let max_macroblocks: u32 = match level {
    _ if settings.level_variant == LevelVariant::H264Level1b => 99,
    ..=10 => 99,
    11..=20 => 396,
    21 => 792,
    22 | 30 => 1620,
    31 => 3600,
    32 => 5120,
    40 | 41 => 8192,
    42 => 8704,
    50 => 22_080,
    51 | 52 => 36_864,
    _ => 139_264,
  };
  let (width, height) = (settings.width.div_ceil(16), settings.height.div_ceil(16));
  width * height <= max_macroblocks && width.max(height).pow(2) <= 8 * max_macroblocks
}

/// Table A.8 and A.9 of the HEVC specification. x265 refuses to open beyond them.
fn fits_hevc_level(settings: &VideoEncoderSettings, level: u8) -> bool {
  let (max_samples, max_samples_per_second): (u64, u64) = match level {
    ..=30 => (36_864, 552_960),
    31..=60 => (122_880, 3_686_400),
    61..=63 => (245_760, 7_372_800),
    64..=90 => (552_960, 16_588_800),
    91..=93 => (983_040, 33_177_600),
    94..=120 => (2_228_224, 66_846_720),
    121..=123 => (2_228_224, 133_693_440),
    124..=150 => (8_912_896, 267_386_880),
    151..=153 => (8_912_896, 534_773_760),
    154..=156 => (8_912_896, 1_069_547_520),
    157..=180 => (35_651_584, 1_069_547_520),
    181..=183 => (35_651_584, 2_139_095_040),
    _ => (35_651_584, 4_278_190_080),
  };
  let (width, height) = (u64::from(settings.width), u64::from(settings.height));
  let samples = width * height;
  let rate = settings.frame_rate_or_default().as_f64();
  samples <= max_samples
    && width.max(height).pow(2) <= 8 * max_samples
    && samples as f64 * rate <= max_samples_per_second as f64
}

fn alpha_problem(
  settings: &VideoEncoderSettings,
  preference: HardwareAcceleration,
) -> Option<String> {
  if !settings.alpha {
    return None;
  }
  match (settings.codec, settings.profile) {
    (VideoCodec::Hevc, 1 | 2) if preference == HardwareAcceleration::PreferHardware => Some(
      "HEVC alpha encoding requires software encoder. Set hardwareAcceleration to \
       'prefer-software'"
        .into(),
    ),
    (VideoCodec::Vp8, _) | (VideoCodec::Vp9, 0) | (VideoCodec::Hevc, 1 | 2) => None,
    (codec, profile) => Some(format!(
      "{codec:?} profile {profile} cannot keep the alpha channel"
    )),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::Frame;
  use crate::codec::encoder::{EncoderSession, FrameParams};

  fn config(codec: &str, width: u32, height: u32) -> VideoEncoderConfig {
    VideoEncoderConfig {
      codec: Some(codec.into()),
      width: Some(width),
      height: Some(height),
      display_width: None,
      display_height: None,
      bitrate: None,
      framerate: None,
      hardware_acceleration: Some(HardwareAcceleration::PreferSoftware),
      latency_mode: None,
      bitrate_mode: None,
      alpha: None,
      scalability_mode: None,
      content_hint: None,
      avc: None,
      hevc: None,
    }
  }

  /// Whether the config is supported, plus proof that its encoder opens and works.
  fn is_supported(config: &VideoEncoderConfig) -> bool {
    let Ok(resolved) = resolve(config) else {
      return false;
    };
    let settings = &resolved.plan.settings;
    let frame = Frame::new_video(settings.width, settings.height, settings.pixel_format()).unwrap();
    let mut session = EncoderSession::new(resolved.plan.clone());
    let mut packets = Vec::new();
    session
      .encode(&frame, FrameParams::default(), &mut packets)
      .and_then(|()| session.flush(&mut packets))
      .unwrap_or_else(|error| panic!("{config:?}: {error}"));
    assert_eq!(packets.len(), 1);
    true
  }

  #[test]
  fn type_errors() {
    let valid = config("vp8", 64, 64);
    assert_eq!(type_error(&valid), None);
    let error = |change: fn(&mut VideoEncoderConfig)| {
      let mut config = valid.clone();
      change(&mut config);
      type_error(&config).unwrap()
    };
    assert_eq!(error(|c| c.codec = None), "codec is required");
    assert_eq!(error(|c| c.codec = Some(" ".into())), "codec is required");
    assert_eq!(error(|c| c.width = None), "width is required");
    assert_eq!(error(|c| c.width = Some(0)), "width must be greater than 0");
    assert_eq!(error(|c| c.height = None), "height is required");
    for bitrate in [0.0, 0.5, -1.0, f64::NAN] {
      let mut config = valid.clone();
      config.bitrate = Some(bitrate);
      assert_eq!(type_error(&config), Some("bitrate must be greater than 0"));
    }
    let pair = "Invalid display size; both height and width must be set together.";
    assert_eq!(error(|c| c.display_width = Some(0)), pair);
    assert_eq!(error(|c| c.display_height = Some(5)), pair);
    let zero = |c: &mut VideoEncoderConfig| {
      c.display_width = Some(1);
      c.display_height = Some(0);
    };
    assert_eq!(error(zero), "displayHeight must be greater than 0");
  }

  #[test]
  fn frame_rates_become_fractions() {
    let rate = |value| frame_rate(value).map(|rate| (rate.num, rate.den));
    assert_eq!(rate(30.0), Some((30, 1)));
    assert_eq!(rate(29.97), Some((2997, 100)));
    assert_eq!(rate(0.5), Some((1, 2)));
    assert_eq!(rate(0.0001), Some((1, 10_000)));
    assert_eq!(rate(1e9), Some((1_000_000_000, 1)));
    for value in [0.0, -1.0, 0.00001, 2e9, f64::NAN, f64::INFINITY] {
      assert_eq!(rate(value), None, "{value}");
    }
  }

  #[test]
  fn defaults_follow_the_specification() {
    let settings = resolve(&config("vp8", 1280, 720)).unwrap().plan.settings;
    assert_eq!(settings.rate_control, RateControl::Variable(2_000_000));
    assert!(!settings.realtime);
    assert_eq!(settings.temporal_layers, 1);
  }

  fn av1_is_encoded_by_rav1e() -> bool {
    let plan = resolve(&config("av1", 64, 64)).unwrap().plan;
    plan.software.name == "librav1e"
  }

  #[test]
  fn tiny_and_odd_sizes_encode() {
    for (codec, size) in [
      ("vp8", 1),
      ("vp9", 1),
      ("av1", 1),
      ("av1", 17),
      ("h264", 2),
      ("h264", 18),
      ("hevc", 16),
      ("hevc", 18),
    ] {
      for mode in [LatencyMode::Quality, LatencyMode::Realtime] {
        let mut config = config(codec, size, size);
        config.latency_mode = Some(mode);
        // rav1e needs 16 pixels.
        let expected = codec != "av1" || size >= 16 || !av1_is_encoded_by_rav1e();
        assert_eq!(is_supported(&config), expected, "{codec} {size}");
      }
    }
    assert!(!is_supported(&config("h264", 17, 16)));
    assert!(!is_supported(&config("hevc", 14, 64)));
  }

  #[test]
  fn sizes_have_to_fit_the_level() {
    for (codec, width, height, fits) in [
      ("avc1.42000A", 176, 144, true),
      ("avc1.42000A", 192, 144, false),
      ("avc1.42001E", 720, 576, true),
      ("avc1.42001E", 1280, 720, false),
      // Within the area, but too long: the limit is 113 macroblocks.
      ("avc1.42001E", 1808, 16, true),
      ("avc1.42001E", 1824, 16, false),
      ("avc1.640028", 1920, 1080, true),
      ("avc1.640028", 2560, 1440, false),
      ("hvc1.1.6.L93.B0", 1280, 720, true),
      ("hvc1.1.6.L93.B0", 1920, 1080, false),
      ("hvc1.1.6.L120.B0", 1920, 1080, true),
      ("hvc1.1.6.H120.B0", 1920, 1080, true),
      ("vp09.00.10.08", 1920, 1080, true),
    ] {
      assert_eq!(is_supported(&config(codec, width, height)), fits, "{codec}");
    }
    let mut fast = config("hvc1.1.6.L93.B0", 1280, 720);
    fast.framerate = Some(60.0);
    assert!(!is_supported(&fast));
  }

  #[test]
  fn alpha_is_kept_or_refused() {
    for (codec, supported) in [
      ("vp8", true),
      ("vp09.00.10.08", true),
      ("vp09.02.10.10", false),
      ("hvc1.1.6.L93.B0", true),
      ("hvc1.2.4.L93.B0", true),
      ("hvc1.4.10.L93.9E.08", false),
      ("avc1.42001E", false),
      ("av01.0.04M.08", false),
    ] {
      let mut config = config(codec, 64, 64);
      config.alpha = Some(AlphaOption::Keep);
      assert_eq!(is_supported(&config), supported, "{codec}");
    }
  }

  #[test]
  fn extreme_frame_rates_and_bit_rates_encode() {
    for codec in ["vp8", "vp9", "av1", "h264", "hevc"] {
      for (framerate, bitrate) in [(0.0001, 1.0), (0.5, 1e6), (240.0, 1.0), (1e6, 1e15)] {
        for mode in [
          VideoEncoderBitrateMode::Constant,
          VideoEncoderBitrateMode::Variable,
        ] {
          let mut config = config(codec, 64, 64);
          config.framerate = Some(framerate);
          config.bitrate = Some(bitrate);
          config.bitrate_mode = Some(mode);
          assert!(is_supported(&config));
        }
      }
    }
  }
}
