//! What a VideoDecoderConfig means: whether it is valid, and the [`DecoderPlan`] configure() opens
//! a decoder from. isConfigSupported() resolves and opens the same plan, so the two agree.

use crate::codec::Frame;
use crate::ffi::{AVCodecID, AVHWDeviceType};
use crate::webcodecs::bitstream::h264::{Avcc, H264Sps};
use crate::webcodecs::bitstream::hevc::Hvcc;
use crate::webcodecs::bitstream::nal::has_start_code;
use crate::webcodecs::bitstream::{CodecString, NalFraming};
use crate::webcodecs::{HardwareAcceleration, VideoDecoderConfig, VideoFrame, VideoPixelFormat};
use napi::bindgen_prelude::Result;

use super::color::DeclaredColor;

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
  pub(super) color: DeclaredColor,
  pub(super) presentation: Presentation,
}

impl DecoderPlan {
  /// Resolves a valid config. The error is why no decoder supports it.
  pub(super) fn resolve(config: &VideoDecoderConfig) -> std::result::Result<Self, String> {
    let codec_string = config.codec.as_deref().unwrap_or_default();
    let string = CodecString::parse(codec_string)
      .filter(has_decoder)
      .ok_or_else(|| format!("Unknown or ambiguous codec name: {codec_string}"))?;
    let codec = string.codec();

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
      && !has_start_code(description)
    {
      match codec {
        AVCodecID::H264 => {
          let avcc = Avcc::parse(description).ok_or("Failed to parse avcC.")?;
          framing = NalFraming::LengthPrefixed(avcc.length_size);
          sps = combine_sps(&avcc.sps);
        }
        AVCodecID::Hevc => {
          let hvcc = Hvcc::parse(description).ok_or("Failed to parse hvcC.")?;
          framing = NalFraming::LengthPrefixed(hvcc.length_size);
        }
        _ => {}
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
      color: DeclaredColor {
        config: config.color_space.clone(),
        codec_string: string.color(),
      },
      presentation: Presentation {
        rotation: config.rotation.unwrap_or(0),
        flip: config.flip.unwrap_or(false),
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
    .map(|nal| H264Sps::parse(nal))
    .collect::<Option<Vec<_>>>()?;
  let mut combined = *sets.first()?;
  for sps in &sets[1..] {
    combined.width = combined.width.max(sps.width);
    combined.height = combined.height.max(sps.height);
    combined.reorder_depth = combined
      .reorder_depth
      .zip(sps.reorder_depth)
      .map(|(a, b)| a.max(b));
    combined.max_reorder_depth = combined.max_reorder_depth.max(sps.max_reorder_depth);
    combined.max_ref_frames = combined.max_ref_frames.max(sps.max_ref_frames);
    combined.frames_only &= sps.frames_only;
  }
  Some(combined)
}

/// Whether FFmpeg has a decoder for what a codec string names.
///
/// The short names are ambiguous and Chrome rejects them. They stay accepted here: the profile
/// is in the bitstream, so a decoder does not need it.
fn has_decoder(codec: &CodecString) -> bool {
  match codec {
    // Baseline, Main, Extended, High, High 10, High 4:2:2, High 4:4:4 Predictive
    CodecString::Avc(avc) => matches!(avc.profile, 66 | 77 | 88 | 100 | 110 | 122 | 244),
    // Main, Main 10, Main Still Picture, RExt. FFmpeg's software decoder has no SCC or high
    // throughput tools.
    CodecString::Hevc(hevc) => matches!(hevc.profile, 1..=4),
    CodecString::Short(_) | CodecString::Vp9(_) | CodecString::Av1(_) => true,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn profiles_without_a_decoder() {
    for (codec, id) in [
      ("avc3.64001f", AVCodecID::H264),
      ("hvc1.4.10.H120.9D.8", AVCodecID::Hevc),
      ("vp09.02.10.10.01.09.16.09.01", AVCodecID::Vp9),
      ("av01.2.15M.10.0.100", AVCodecID::Av1),
      ("vp8", AVCodecID::Vp8),
    ] {
      let plan = DecoderPlan::resolve(&config(codec));
      assert_eq!(plan.unwrap().codec, id, "{codec}");
    }
    for codec in [
      "bogus",
      "avc1.42001E ",
      // Multiview and an unknown one
      "avc1.80001E",
      "avc1.FF000b",
      // SCC, multiview, an unknown one
      "hvc1.9.200.L93",
      "hvc1.6.40.L93",
      "hvc1.0.6.L93",
    ] {
      assert!(DecoderPlan::resolve(&config(codec)).is_err(), "{codec}");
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
    let sps = plan.sps.unwrap();
    assert_eq!((sps.width, sps.height), (320, 240));
    assert_eq!(sps.reorder_depth, Some(0));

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
