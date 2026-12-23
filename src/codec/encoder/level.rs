//! The levels of H.264 and HEVC.
//!
//! The level in a codec string limits the size of the pictures, as in Chrome. It does not limit
//! the bit rate or the frame rate: a stream that needs a higher level for them declares that one.

use super::settings::{LevelVariant, VideoCodec, VideoEncoderSettings};

/// Sizes are in macroblocks for H.264 and in luma samples for HEVC.
struct Level {
  idc: u8,
  picture: u32,
  per_second: u32,
  /// Of the Baseline and Main profiles in H.264, of the Main and High tiers in HEVC.
  kbps: [u32; 2],
}

const fn level(idc: u8, picture: u32, per_second: u32, main: u32, high: u32) -> Level {
  Level {
    idc,
    picture,
    per_second,
    kbps: [main, high],
  }
}

/// Table A-1 of the H.264 specification. Level 1b goes by the number that x264 and the High
/// profiles have for it.
const H264: [Level; 20] = [
  level(10, 99, 1_485, 64, 64),
  level(9, 99, 1_485, 128, 128),
  level(11, 396, 3_000, 192, 192),
  level(12, 396, 6_000, 384, 384),
  level(13, 396, 11_880, 768, 768),
  level(20, 396, 11_880, 2_000, 2_000),
  level(21, 792, 19_800, 4_000, 4_000),
  level(22, 1_620, 20_250, 4_000, 4_000),
  level(30, 1_620, 40_500, 10_000, 10_000),
  level(31, 3_600, 108_000, 14_000, 14_000),
  level(32, 5_120, 216_000, 20_000, 20_000),
  level(40, 8_192, 245_760, 20_000, 20_000),
  level(41, 8_192, 245_760, 50_000, 50_000),
  level(42, 8_704, 522_240, 50_000, 50_000),
  level(50, 22_080, 589_824, 135_000, 135_000),
  level(51, 36_864, 983_040, 240_000, 240_000),
  level(52, 36_864, 2_073_600, 240_000, 240_000),
  level(60, 139_264, 4_177_920, 240_000, 240_000),
  level(61, 139_264, 8_355_840, 480_000, 480_000),
  level(62, 139_264, 16_711_680, 800_000, 800_000),
];

/// Tables A.8 and A.9 of the HEVC specification.
const HEVC: [Level; 13] = [
  level(30, 36_864, 552_960, 128, 128),
  level(60, 122_880, 3_686_400, 1_500, 1_500),
  level(63, 245_760, 7_372_800, 3_000, 3_000),
  level(90, 552_960, 16_588_800, 6_000, 6_000),
  level(93, 983_040, 33_177_600, 10_000, 10_000),
  level(120, 2_228_224, 66_846_720, 12_000, 30_000),
  level(123, 2_228_224, 133_693_440, 20_000, 50_000),
  level(150, 8_912_896, 267_386_880, 25_000, 100_000),
  level(153, 8_912_896, 534_773_760, 40_000, 160_000),
  level(156, 8_912_896, 1_069_547_520, 60_000, 240_000),
  level(180, 35_651_584, 1_069_547_520, 60_000, 240_000),
  level(183, 35_651_584, 2_139_095_040, 120_000, 480_000),
  level(186, 35_651_584, 4_278_190_080, 240_000, 800_000),
];

/// HEVC demands coding tree units of 32 samples from level 5 on. x265 uses smaller ones for
/// pictures that are smaller on one side, and is told to for those that are 32 wide, so these have
/// to stay below that. It crashes where both apply.
const HIGHEST_NARROW: &Level = &HEVC[6];

fn is_narrow(settings: &VideoEncoderSettings) -> bool {
  settings.width <= 32 || settings.height < 32
}

/// The coded size of the picture in the unit of the levels. At its fastest preset x265 has no
/// blocks smaller than 16 samples either.
fn size(settings: &VideoEncoderSettings) -> (u32, u32) {
  let unit = if settings.codec == VideoCodec::H264 {
    1
  } else {
    16
  };
  let blocks = |length: u32| length.div_ceil(16) * unit;
  (blocks(settings.width), blocks(settings.height))
}

impl Level {
  /// Besides the area, the specifications limit the longer side.
  fn fits_size(&self, settings: &VideoEncoderSettings) -> bool {
    let (width, height) = size(settings);
    let longest = u64::from(width.max(height));
    u64::from(width) * u64::from(height) <= u64::from(self.picture)
      && longest * longest <= 8 * u64::from(self.picture)
  }

  fn fits(&self, settings: &VideoEncoderSettings, frame_rate: f64) -> bool {
    let (width, height) = size(settings);
    let per_second = f64::from(width) * f64::from(height) * frame_rate;
    let bit_rate = settings.rate_control.bit_rate().map_or(0.0, f64::from);
    let high = settings.level_variant == LevelVariant::HevcHighTier;
    let profile_factor = match (settings.codec, settings.profile) {
      (VideoCodec::H264, 100) => 1.25,
      (VideoCodec::H264, 110) => 3.0,
      (VideoCodec::H264, 122 | 244) => 4.0,
      _ => 1.0,
    };
    self.fits_size(settings)
      && per_second <= f64::from(self.per_second)
      && bit_rate <= 1e3 * profile_factor * f64::from(self.kbps[usize::from(high)])
  }
}

/// The levels from the one in the codec string up.
fn allowed(settings: &VideoEncoderSettings) -> &'static [Level] {
  let levels: &[Level] = match settings.codec {
    VideoCodec::H264 => &H264,
    VideoCodec::Hevc => &HEVC,
    VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1 => &[],
  };
  let idc = match (settings.level, settings.level_variant) {
    (_, LevelVariant::H264Level1b) => 9,
    (Some(idc), _) => idc,
    (None, _) => return levels,
  };
  let first = levels.iter().position(|level| level.idc == idc);
  &levels[first.unwrap_or(0)..]
}

/// Whether the level of the codec string allows the picture size, and x265 a narrow one.
pub fn fits_size(settings: &VideoEncoderSettings) -> bool {
  let narrow = settings.codec == VideoCodec::Hevc && is_narrow(settings);
  let level = settings.level.and_then(|_| allowed(settings).first());
  level.is_none_or(|level| level.fits_size(settings))
    && (!narrow || HIGHEST_NARROW.fits_size(settings))
}

/// The level_idc for an H.264 stream: the one of the codec string, or the lowest above it that the
/// stream fits. x264 only finds one by itself if it is given none, and then goes by its rate buffer.
pub fn h264_level(settings: &VideoEncoderSettings, frame_rate: f64) -> Option<u8> {
  let mut levels = allowed(settings).iter();
  let level = levels.find(|level| level.fits(settings, frame_rate));
  level.map(|level| level.idc)
}

/// The same for HEVC, with the tier. x265 refuses to open where a stream does not fit the level it
/// is told, so it is left to choose where there is none.
pub fn hevc_level(settings: &VideoEncoderSettings, frame_rate: f64) -> Option<(u8, bool)> {
  let narrow = is_narrow(settings);
  if settings.level.is_none() && !narrow {
    return None;
  }
  let high = settings.level_variant == LevelVariant::HevcHighTier;
  allowed(settings)
    .iter()
    .find(|level| level.fits(settings, frame_rate) && !(narrow && level.idc > HIGHEST_NARROW.idc))
    .map(|level| (level.idc, high && level.idc >= 120))
    .or(narrow.then_some((HIGHEST_NARROW.idc, true)))
}

/// The most frames a second that x265 can be told. It counts samples a second in 32 bits, and
/// narrow pictures need a level.
pub fn hevc_fastest(settings: &VideoEncoderSettings) -> f64 {
  let highest = if is_narrow(settings) {
    HIGHEST_NARROW
  } else {
    &HEVC[12]
  };
  let (width, height) = size(settings);
  f64::from(highest.per_second) / (f64::from(width) * f64::from(height))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::settings::RateControl;
  use crate::codec::encoder::settings::test_settings;

  fn settings(codec: VideoCodec, level: u8, width: u32, height: u32) -> VideoEncoderSettings {
    VideoEncoderSettings {
      level: Some(level),
      width,
      height,
      ..test_settings(codec)
    }
  }

  #[test]
  fn h264_declares_the_level_it_needs() {
    let level = |level, width, height, frame_rate, rate| {
      let mut settings = settings(VideoCodec::H264, level, width, height);
      settings.rate_control = RateControl::Variable(rate);
      h264_level(&settings, frame_rate)
    };
    assert_eq!(level(31, 1280, 720, 30.0, 2_000_000), Some(31));
    // The frame rate, then the bit rate, which the High profile raises by a quarter.
    assert_eq!(level(31, 1280, 720, 60.0, 2_000_000), Some(32));
    assert_eq!(level(31, 1280, 720, 30.0, 17_500_000), Some(31));
    assert_eq!(level(31, 1280, 720, 30.0, 17_500_001), Some(32));
    assert_eq!(level(10, 176, 144, 15.0, 100_000), Some(9));
    assert_eq!(level(10, 176, 144, 15.0, 300_000), Some(12));
    assert_eq!(level(62, 1280, 720, 30.0, 1_000_000_001), None);

    let mut short = settings(VideoCodec::H264, 0, 640, 360);
    short.level = None;
    assert_eq!(h264_level(&short, 20.0), Some(22));
    assert_eq!(h264_level(&short, 30.0), Some(30));
    let mut b = settings(VideoCodec::H264, 11, 176, 144);
    b.level_variant = LevelVariant::H264Level1b;
    b.rate_control = RateControl::Quantizer;
    assert_eq!(h264_level(&b, 15.0), Some(9));
    assert_eq!(h264_level(&b, 30.0), Some(11));
  }

  #[test]
  fn hevc_declares_the_level_and_the_tier_it_needs() {
    let mut settings = settings(VideoCodec::Hevc, 93, 1280, 720);
    assert_eq!(hevc_level(&settings, 30.0), Some((93, false)));
    assert_eq!(hevc_level(&settings, 60.0), Some((120, false)));
    settings.rate_control = RateControl::Constant(16_000_000);
    assert_eq!(hevc_level(&settings, 30.0), Some((123, false)));
    settings.level = Some(120);
    settings.level_variant = LevelVariant::HevcHighTier;
    assert_eq!(hevc_level(&settings, 30.0), Some((120, true)));
    settings.rate_control = RateControl::Constant(900_000_000);
    assert_eq!(hevc_level(&settings, 30.0), None);
    settings.level = None;
    assert_eq!(hevc_level(&settings, 30.0), None);
  }

  #[test]
  fn narrow_hevc_pictures_stay_below_level_5() {
    let mut settings = settings(VideoCodec::Hevc, 186, 64, 30);
    assert_eq!(hevc_level(&settings, 30.0), Some((123, true)));
    settings.level = Some(63);
    assert_eq!(hevc_level(&settings, 30.0), Some((63, false)));
    settings.rate_control = RateControl::Variable(90_000_000);
    assert_eq!(hevc_level(&settings, 30.0), Some((123, true)));
    settings.level = None;
    assert_eq!(hevc_level(&settings, 30.0), Some((123, true)));
    // 30 lines are coded as 32.
    assert_eq!(hevc_fastest(&settings).round(), 65_280.0);
    settings.height = 32;
    assert_eq!(hevc_level(&settings, 30.0), None);
    settings.level = Some(186);
    assert_eq!(hevc_level(&settings, 30.0), Some((186, false)));
    (settings.width, settings.height) = (32, 128);
    assert_eq!(hevc_level(&settings, 30.0), Some((123, true)));
  }

  #[test]
  fn sizes_fit_by_area_and_by_side() {
    let fits = |codec, level, width, height| fits_size(&settings(codec, level, width, height));
    assert!(fits(VideoCodec::H264, 30, 1808, 16));
    assert!(!fits(VideoCodec::H264, 30, 1824, 16));
    assert!(fits(VideoCodec::Hevc, 120, 1920, 1080));
    assert!(!fits(VideoCodec::Hevc, 93, 1920, 1080));
    let any = |width, height| {
      fits_size(&VideoEncoderSettings {
        level: None,
        ..settings(VideoCodec::Hevc, 0, width, height)
      })
    };
    assert!(any(4208, 16));
    assert!(!any(4210, 16));
    assert!(!fits(VideoCodec::Hevc, 186, 4224, 16));
    assert!(any(8192, 32));
  }
}
