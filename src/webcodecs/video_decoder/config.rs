//! What a VideoDecoderConfig means: whether it is valid, and the [`DecoderPlan`] configure() opens
//! a decoder from. isConfigSupported() resolves and opens the same plan, so the two agree.

use crate::codec::Frame;
use crate::ffi::{AVCodecID, AVHWDeviceType};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use crate::webcodecs::{HardwareAcceleration, VideoDecoderConfig, VideoFrame, VideoPixelFormat};
use napi::bindgen_prelude::Result;

use super::bitstream::{
  H264Sps, NalFraming, is_annexb_description, parse_avcc, parse_h264_sps, parse_hvcc,
};

/// Chrome's limits for a coded size (media::limits::kMaxDimension and kMaxCanvas).
const MAX_DIMENSION: u32 = (1 << 15) - 1;
const MAX_AREA: u64 = 1 << 28;

/// The hardware a decoder of the platform may run on, best first.
pub(crate) const DEVICES: &[AVHWDeviceType] = if cfg!(target_os = "macos") {
  &[AVHWDeviceType::Videotoolbox]
} else if cfg!(target_os = "linux") {
  // In the order of the encoders.
  &[AVHWDeviceType::Cuda, AVHWDeviceType::Vaapi]
} else if cfg!(target_os = "windows") {
  // Direct3D works with the GPU of every vendor.
  &[AVHWDeviceType::D3d11va, AVHWDeviceType::Cuda]
} else {
  &[]
};

/// Why the config is not a valid VideoDecoderConfig, for the TypeError configure() throws and
/// isConfigSupported() rejects with. The checks, their order and the messages are Chrome's.
pub(super) fn invalid_config(config: &VideoDecoderConfig) -> Option<String> {
  // The WebIDL conversion of the config (e.g. [EnforceRange]) comes before its validation.
  if let Some(message) = &config.conversion_error {
    return Some(message.clone());
  }
  if config
    .codec
    .as_deref()
    .is_none_or(|codec| codec.trim().is_empty())
  {
    return Some("Invalid codec; codec is required.".into());
  }
  if config.description_detached {
    return Some("Invalid config, description is detached.".into());
  }
  match (config.coded_width, config.coded_height) {
    (Some(_), None) => {
      return Some("Invalid config, codedWidth specified without codedHeight.".into());
    }
    (None, Some(_)) => {
      return Some("Invalid config, codedHeight specified without codedWidth.".into());
    }
    (Some(width), Some(height)) if width == 0 || height == 0 => {
      return Some(format!("Invalid coded size ({width}, {height})."));
    }
    _ => {}
  }
  match (config.display_aspect_width, config.display_aspect_height) {
    (Some(_), None) => {
      Some("Invalid config, displayAspectWidth specified without displayAspectHeight.".into())
    }
    (None, Some(_)) => {
      Some("Invalid config, displayAspectHeight specified without displayAspectWidth.".into())
    }
    (Some(width), Some(height)) if width == 0 || height == 0 => {
      Some(format!("Invalid display aspect ({width}, {height})."))
    }
    _ => None,
  }
}

/// How the config labels every frame it outputs.
#[derive(Debug, Clone, Default)]
pub(super) struct Presentation {
  /// The config's rotation, already converted like Chrome 155 (unsigned long).
  rotation: u32,
  flip: bool,
  color_space: Option<VideoColorSpaceInit>,
  display_aspect: Option<(u32, u32)>,
}

impl Presentation {
  pub(super) fn wrap(
    &self,
    frame: Frame,
    format: VideoPixelFormat,
    timestamp: i64,
    duration: Option<i64>,
  ) -> Result<VideoFrame> {
    let frame = VideoFrame::from_internal_with_orientation(
      frame,
      format,
      timestamp,
      duration,
      f64::from(self.rotation),
      self.flip,
      self.color_space.as_ref(),
    );
    if let Some((width, height)) = self.display_aspect {
      frame.apply_display_aspect(width, height)?;
    }
    Ok(frame)
  }
}

/// Everything needed to open a decoder, resolved from a valid config.
#[derive(Debug, Clone)]
pub(super) struct DecoderPlan {
  pub(super) codec: AVCodecID,
  /// How chunks reach the decoder. Always `AnnexB` for a codec without NAL units.
  pub(super) framing: NalFraming,
  pub(super) description: Option<Vec<u8>>,
  /// H.264: what the SPS in the description says.
  pub(super) sps: Option<H264Sps>,
  pub(super) coded_size: Option<(u32, u32)>,
  pub(super) low_delay: bool,
  /// The hardware to try before software, best first.
  pub(super) hardware: &'static [AVHWDeviceType],
  pub(super) presentation: Presentation,
}

impl DecoderPlan {
  /// Resolves a valid config. The error is why no decoder supports it.
  pub(super) fn resolve(config: &VideoDecoderConfig) -> std::result::Result<Self, String> {
    let codec_string = config.codec.as_deref().unwrap_or_default();
    let codec = parse_codec_string(codec_string)
      .ok_or_else(|| format!("Unknown or ambiguous codec name: {codec_string}"))?;

    let coded_size = config.coded_width.zip(config.coded_height);
    if let Some((width, height)) = coded_size
      && (width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_AREA)
    {
      return Err(format!("Unsupported coded size {width}x{height}."));
    }

    let description = config
      .description
      .clone()
      .filter(|description| !description.is_empty());
    let mut framing = NalFraming::AnnexB;
    let mut sps = None;
    // Chrome takes only avcC and hvcC here. Parameter sets with start codes are also accepted:
    // they go to the decoder as they are, and the chunks stay in Annex B format.
    if let Some(description) = description.as_deref()
      && !is_annexb_description(description)
    {
      let sets = match codec {
        AVCodecID::H264 => Some(parse_avcc(description).ok_or("Failed to parse avcC.")?),
        AVCodecID::Hevc => Some(parse_hvcc(description).ok_or("Failed to parse hvcC.")?),
        _ => None,
      };
      if let Some(sets) = sets {
        framing = NalFraming::LengthPrefixed(sets.length_size);
        if codec == AVCodecID::H264 {
          sps = combine_sps(&sets.sps);
        }
      }
    }

    Ok(Self {
      codec,
      framing,
      description,
      sps,
      coded_size,
      low_delay: config.optimize_for_latency.unwrap_or(false),
      // Only for those who ask for it, like the hardware encoders that nobody has validated.
      hardware: match config.hardware_acceleration {
        Some(HardwareAcceleration::PreferHardware) => DEVICES,
        _ => &[],
      },
      presentation: Presentation {
        rotation: config.rotation.unwrap_or(0),
        flip: config.flip.unwrap_or(false),
        color_space: config.color_space.clone(),
        display_aspect: config
          .display_aspect_width
          .zip(config.display_aspect_height),
      },
    })
  }
}

/// One answer for every SPS of an avcC: the chunks may use any of them.
fn combine_sps(nals: &[&[u8]]) -> Option<H264Sps> {
  let sets = nals
    .iter()
    .map(|nal| parse_h264_sps(nal))
    .collect::<Option<Vec<_>>>()?;
  let mut combined = *sets.first()?;
  for sps in &sets[1..] {
    combined.width = combined.width.max(sps.width);
    combined.height = combined.height.max(sps.height);
    combined.reorder_depth = combined
      .reorder_depth
      .zip(sps.reorder_depth)
      .map(|(a, b)| a.max(b));
  }
  Some(combined)
}

/// The decoder for a codec string (WebCodecs codec registry), or `None` when the string is
/// malformed or names something FFmpeg's decoder for it cannot do. Case-sensitive, like Chrome.
///
/// The short names are ambiguous and Chrome rejects them. They stay accepted here: the profile
/// is in the bitstream, so a decoder does not need it.
pub(super) fn parse_codec_string(codec: &str) -> Option<AVCodecID> {
  match codec {
    "h264" | "avc1" | "avc3" => return Some(AVCodecID::H264),
    "h265" | "hevc" | "hvc1" | "hev1" => return Some(AVCodecID::Hevc),
    "vp8" => return Some(AVCodecID::Vp8),
    "vp9" => return Some(AVCodecID::Vp9),
    "av1" | "av01" => return Some(AVCodecID::Av1),
    _ => {}
  }
  let (four_cc, parameters) = codec.split_once('.')?;
  let fields: Vec<&str> = parameters.split('.').collect();
  match four_cc {
    "avc1" | "avc3" => is_supported_avc(&fields).then_some(AVCodecID::H264),
    "hvc1" | "hev1" => is_supported_hevc(&fields).then_some(AVCodecID::Hevc),
    "vp09" => is_supported_vp9(&fields).then_some(AVCodecID::Vp9),
    "av01" => is_supported_av1(&fields).then_some(AVCodecID::Av1),
    _ => None,
  }
}

fn decimal(field: &str) -> Option<u8> {
  field
    .bytes()
    .all(|byte| byte.is_ascii_digit())
    .then(|| field.parse().ok())
    .flatten()
}

fn hex(field: &str, max_digits: usize) -> Option<u32> {
  (field.len() <= max_digits && field.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| u32::from_str_radix(field, 16).ok())
    .flatten()
}

/// `PPCCLL`: profile_idc, constraint flags and level_idc in hexadecimal.
fn is_supported_avc(fields: &[&str]) -> bool {
  let [parameters] = fields else { return false };
  let Some(value) = (parameters.len() == 6)
    .then(|| hex(parameters, 6))
    .flatten()
  else {
    return false;
  };
  let [_, profile, _, level] = value.to_be_bytes();
  // Baseline, Main, Extended, High, High 10, High 4:2:2, High 4:4:4 Predictive
  matches!(profile, 66 | 77 | 88 | 100 | 110 | 122 | 244)
    // 9 is level 1b
    && matches!(level, 9..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52 | 60..=62)
}

/// `[A-C]P.compatibility.{L,H}level[.constraint]{0,6}` (ISO/IEC 14496-15, E.3)
fn is_supported_hevc(fields: &[&str]) -> bool {
  let [profile, compatibility, tier_level, constraints @ ..] = fields else {
    return false;
  };
  let profile = profile.strip_prefix(['A', 'B', 'C']).unwrap_or(profile);
  // Main, Main 10, Main Still Picture, RExt. FFmpeg's software decoder has no SCC or high
  // throughput tools.
  matches!(decimal(profile), Some(1..=4))
    && hex(compatibility, 8).is_some()
    && tier_level
      .strip_prefix(['L', 'H'])
      .is_some_and(|level| decimal(level).is_some())
    && constraints.len() <= 6
    && constraints.iter().all(|byte| hex(byte, 2).is_some())
}

/// `PP.LL.DD[.CC.cp.tc.mc.FF]`
fn is_supported_vp9(fields: &[&str]) -> bool {
  let Some(values) = fields
    .iter()
    .map(|field| decimal(field))
    .collect::<Option<Vec<u8>>>()
  else {
    return false;
  };
  let [profile, level, bit_depth, optional @ ..] = values.as_slice() else {
    return false;
  };
  let optional_ok = match optional {
    [chroma, color @ ..] => *chroma <= 3 && is_valid_color(color),
    [] => true,
  };
  *profile <= 3
    && matches!(level, 10 | 11 | 20 | 21 | 30 | 31 | 40 | 41 | 50..=52 | 60..=62)
    && matches!(bit_depth, 8 | 10 | 12)
    && optional_ok
}

/// `P.LLT.DD[.M.CCC.cp.tc.mc.F]`, every field with a fixed number of digits.
fn is_supported_av1(fields: &[&str]) -> bool {
  const DIGITS: [usize; 9] = [1, 2, 2, 1, 3, 2, 2, 2, 1];
  if !(3..=9).contains(&fields.len()) {
    return false;
  }
  let Some(level) = fields[1].strip_suffix(['M', 'H']) else {
    return false;
  };
  let mut fields = fields.to_vec();
  fields[1] = level;
  if fields
    .iter()
    .zip(DIGITS)
    .any(|(field, digits)| field.len() != digits)
  {
    return false;
  }
  let Some(values) = fields
    .iter()
    .map(|field| decimal(field))
    .collect::<Option<Vec<u8>>>()
  else {
    return false;
  };
  let (profile, level, bit_depth) = (values[0], values[1], values[2]);
  // Monochrome does not exist in the High profile.
  let monochrome_ok = values
    .get(3)
    .is_none_or(|mono| *mono == 0 || (*mono == 1 && profile != 1));
  // subsampling_x, subsampling_y, chroma_sample_position
  let chroma_ok = fields.get(4).is_none_or(|chroma| match chroma.as_bytes() {
    [b'1', b'1', position] => (b'0'..=b'3').contains(position),
    [b'0' | b'1', b'0' | b'1', position] => *position == b'0',
    _ => false,
  });
  profile <= 2
    && level <= 31
    && matches!(bit_depth, 8 | 10 | 12)
    && monochrome_ok
    && chroma_ok
    && values.get(5..).is_none_or(is_valid_color)
}

/// Optional colour primaries, transfer characteristics, matrix coefficients (ITU-T H.273) and
/// video full range flag, in that order.
fn is_valid_color(values: &[u8]) -> bool {
  let valid = |index: usize, check: fn(u8) -> bool| values.get(index).is_none_or(|v| check(*v));
  values.len() <= 4
    && valid(0, |primaries| matches!(primaries, 1 | 2 | 4..=12 | 22))
    && valid(1, |transfer| matches!(transfer, 1 | 2 | 4..=18))
    && valid(2, |matrix| matches!(matrix, 0..=2 | 4..=17))
    && valid(3, |full_range| full_range <= 1)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn codec_strings_are_accepted_when_a_decoder_can_do_them() {
    for (codec, id) in [
      ("avc1.42001E", AVCodecID::H264),
      ("avc3.64001f", AVCodecID::H264),
      ("avc1.F4000A", AVCodecID::H264),
      ("hev1.1.6.L93.B0", AVCodecID::Hevc),
      ("hvc1.4.10.H120.9D.8", AVCodecID::Hevc),
      ("hvc1.2.4.L153", AVCodecID::Hevc),
      ("vp8", AVCodecID::Vp8),
      ("vp9", AVCodecID::Vp9),
      ("vp09.00.10.08", AVCodecID::Vp9),
      ("vp09.02.10.10.01.09.16.09.01", AVCodecID::Vp9),
      ("av01.0.04M.08", AVCodecID::Av1),
      ("av01.0.31H.10.0.112.09.16.09.0", AVCodecID::Av1),
      ("av01.2.15M.10.0.100", AVCodecID::Av1),
      ("av01.0.04M.08.1", AVCodecID::Av1),
      ("av1", AVCodecID::Av1),
      ("hevc", AVCodecID::Hevc),
      ("h264", AVCodecID::H264),
    ] {
      assert_eq!(parse_codec_string(codec), Some(id), "{codec}");
    }
  }

  #[test]
  fn codec_strings_no_decoder_can_do_are_rejected() {
    for codec in [
      "",
      "bogus",
      "VP8",
      "vp8 ",
      " vp09.00.10.08",
      "vp08.00.10.08",
      "video/webm; codecs=\"vp8\"",
      // AVC: malformed, unknown profile, level 2.9
      "avc1.42001",
      "avc1.42001E.1",
      "avc1.42 01E",
      "avc1.+2001E",
      "avc1.FF000b",
      "avc1.4D401D",
      "AVC1.42001E",
      // HEVC: missing fields, SCC, multiview, malformed level and constraints
      "hvc1.1",
      "hvc1.1.6",
      "hvc1.9.200.L93",
      "hvc1.6.40.L93",
      "hvc1.C99.6FFFFFF.L93",
      "hev1.1.6.93.B0",
      "hev1.1.6.L999",
      "hev1.1.6.L93.B0.0.0.0.0.0.0",
      "hev1.1.6.L93.100",
      // VP9: missing fields, unknown profile, level, depth, chroma, colour
      "vp09",
      "vp09.00.10",
      "vp09.04.10.08",
      "vp09.99.99.08",
      "vp09.00.12.08",
      "vp09.00.10.09",
      "vp09.00.10.08.04",
      "vp09.00.10.08.01.03",
      "vp09.00.10.08.01.01.01.03",
      "vp09.00.10.08.01.01.01.01.02",
      "vp09.00.10.08.01.01.01.01.00.00",
      "vp09.00..08",
      // AV1: missing fields, unknown profile, level, tier, depth, bad widths
      "av01.0.04M",
      "av01.3.04M.08",
      "av01.9.99M.08",
      "av01.0.32M.08",
      "av01.0.04.08",
      "av01.0.4M.08",
      "av01.0.04M.8",
      "av01.0.04M.09",
      "av01.00.04M.08",
      "av01.1.04M.08.1",
      "av01.0.04M.08.0.113.01.01.01.2",
      "av01.0.04M.08.0.101",
      "av01.0.04M.08.0.11",
    ] {
      assert_eq!(parse_codec_string(codec), None, "{codec:?}");
    }
  }

  fn config(codec: &str) -> VideoDecoderConfig {
    VideoDecoderConfig {
      codec: Some(codec.into()),
      ..Default::default()
    }
  }

  #[test]
  fn half_a_size_is_invalid() {
    let mut half = config("vp8");
    assert_eq!(invalid_config(&half), None);
    half.coded_width = Some(64);
    assert_eq!(
      invalid_config(&half).as_deref(),
      Some("Invalid config, codedWidth specified without codedHeight.")
    );
    half.coded_height = Some(0);
    assert_eq!(
      invalid_config(&half).as_deref(),
      Some("Invalid coded size (64, 0).")
    );
    half.coded_height = Some(48);
    assert_eq!(invalid_config(&half), None);
    half.display_aspect_height = Some(9);
    assert_eq!(
      invalid_config(&half).as_deref(),
      Some("Invalid config, displayAspectHeight specified without displayAspectWidth.")
    );
  }

  #[test]
  fn sizes_follow_chromes_limits() {
    for (width, height, supported) in [
      (16384, 16384, true),
      (32767, 8192, true),
      (32768, 16, false),
      (16, 32768, false),
      (32767, 8193, false),
    ] {
      let mut config = config("av01.0.04M.08");
      config.coded_width = Some(width);
      config.coded_height = Some(height);
      assert_eq!(
        DecoderPlan::resolve(&config).is_ok(),
        supported,
        "{width}x{height}"
      );
    }
  }

  #[test]
  fn the_description_sets_the_framing() {
    // avcC of a 320x240 Baseline stream with 2-byte NAL lengths
    let avcc = [
      1, 0x42, 0x00, 0x1e, 0xfd, 0xe1, 0, 9, 0x67, 0x42, 0x00, 0x1e, 0xda, 0x05, 0x07, 0xe4, 0x40,
      1, 0, 4, 0x68, 0xce, 0x3c, 0x80,
    ];
    let mut h264 = config("avc1.42001E");
    h264.description = Some(avcc.to_vec());
    let plan = DecoderPlan::resolve(&h264).unwrap();
    assert_eq!(plan.framing, NalFraming::LengthPrefixed(2));
    assert_eq!(
      plan.sps,
      Some(H264Sps {
        width: 320,
        height: 240,
        reorder_depth: Some(0)
      })
    );

    h264.description = Some(vec![0, 0, 0, 1, 0x67, 0x42]);
    assert_eq!(
      DecoderPlan::resolve(&h264).unwrap().framing,
      NalFraming::AnnexB
    );
    h264.description = Some(vec![1, 2, 3]);
    assert_eq!(
      DecoderPlan::resolve(&h264).unwrap_err(),
      "Failed to parse avcC."
    );
    h264.codec = Some("hvc1.1.6.L93.B0".into());
    assert_eq!(
      DecoderPlan::resolve(&h264).unwrap_err(),
      "Failed to parse hvcC."
    );
    // No NAL units: whatever the description is, the chunks are passed on as they are.
    h264.codec = Some("vp8".into());
    assert_eq!(
      DecoderPlan::resolve(&h264).unwrap().framing,
      NalFraming::AnnexB
    );
  }
}
