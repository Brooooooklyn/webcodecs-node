//! What a codec string asks of an encoder.

use crate::codec::encoder::{Chroma, LevelVariant, VideoCodec};
use crate::ffi::AVCodecID;
use crate::webcodecs::bitstream::CodecString;
use crate::webcodecs::bitstream::codec_string::{Av1String, AvcString, HevcString, Vp9String};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CodecSelection {
  pub codec: VideoCodec,
  pub profile: u8,
  /// `None` for the short names, which leave the level to the encoder.
  pub level: Option<u8>,
  pub level_variant: LevelVariant,
  pub bit_depth: u8,
  pub chroma: Chroma,
}

impl CodecSelection {
  fn new(codec: VideoCodec, profile: u8, bit_depth: u8, chroma: Chroma) -> Self {
    Self {
      codec,
      profile,
      level: None,
      level_variant: LevelVariant::Normal,
      bit_depth,
      chroma,
    }
  }

  /// `None` when the string is malformed or names something no encoder here produces. The
  /// colour fields are checked but not used: the colour space comes with the frames.
  pub fn parse(codec: &str) -> Option<Self> {
    match CodecString::parse(codec)? {
      // The short names mean the most common profile.
      CodecString::Short(codec) => {
        let (codec, profile) = match codec {
          AVCodecID::H264 => (VideoCodec::H264, 100),
          AVCodecID::Hevc => (VideoCodec::Hevc, 1),
          AVCodecID::Vp8 => (VideoCodec::Vp8, 0),
          AVCodecID::Vp9 => (VideoCodec::Vp9, 0),
          AVCodecID::Av1 => (VideoCodec::Av1, 0),
          _ => return None,
        };
        Some(Self::new(codec, profile, 8, Chroma::Yuv420))
      }
      CodecString::Avc(avc) => select_avc(avc),
      CodecString::Hevc(hevc) => select_hevc(hevc),
      CodecString::Vp9(vp9) => select_vp9(vp9),
      CodecString::Av1(av1) => select_av1(av1),
    }
  }
}

fn select_avc(avc: AvcString) -> Option<CodecSelection> {
  let AvcString {
    profile,
    constraints,
    level,
  } = avc;
  let constraint_set3 = constraints & 0x10 != 0;
  let (bit_depth, chroma) = match profile {
    66 | 77 | 100 => (8, Chroma::Yuv420),
    110 => (10, Chroma::Yuv420),
    122 => (10, Chroma::Yuv422),
    244 => (8, Chroma::Yuv444),
    _ => return None,
  };
  // In the profiles above High the flag means intra pictures only.
  if profile > 100 && constraint_set3 {
    return None;
  }
  let level_variant = match level {
    11 if profile < 100 && constraint_set3 => LevelVariant::H264Level1b,
    9 => LevelVariant::H264Level1b,
    _ => LevelVariant::Normal,
  };
  Some(CodecSelection {
    level: Some(level),
    level_variant,
    ..CodecSelection::new(VideoCodec::H264, profile, bit_depth, chroma)
  })
}

fn select_hevc(hevc: HevcString) -> Option<CodecSelection> {
  let HevcString { profile, level, .. } = hevc;
  if hevc.profile_space != 0 {
    return None;
  }
  let (bit_depth, chroma) = match profile {
    1 => (8, Chroma::Yuv420),
    2 => (10, Chroma::Yuv420),
    4 => range_extensions_format(&hevc.constraints)?,
    _ => return None,
  };
  if !matches!(
    level,
    30 | 60 | 63 | 90 | 93 | 120 | 123 | 150 | 153 | 156 | 180 | 183 | 186
  ) {
    return None;
  }
  let level_variant = match hevc.high_tier {
    false => LevelVariant::Normal,
    // There is no high tier below level 4.
    true if level >= 120 => LevelVariant::HevcHighTier,
    true => return None,
  };
  Some(CodecSelection {
    level: Some(level),
    level_variant,
    ..CodecSelection::new(VideoCodec::Hevc, profile, bit_depth, chroma)
  })
}

/// The format range extensions share one profile number. The constraint flags say what a
/// stream may use, and the encoder gets the most precise format they allow.
fn range_extensions_format(&[first, second, ..]: &[u8; 6]) -> Option<(u8, Chroma)> {
  const MAX_10_BIT: u8 = 0x04;
  const MAX_8_BIT: u8 = 0x02;
  const MAX_422: u8 = 0x01;
  const MAX_420: u8 = 0x80;
  const MONOCHROME_OR_INTRA: u8 = 0x70;
  if second & MONOCHROME_OR_INTRA != 0 {
    return None;
  }
  let bit_depth = if first & MAX_8_BIT != 0 {
    8
  } else if first & MAX_10_BIT != 0 {
    10
  } else {
    12
  };
  let chroma = if second & MAX_420 != 0 {
    Chroma::Yuv420
  } else if first & MAX_422 != 0 {
    Chroma::Yuv422
  } else {
    Chroma::Yuv444
  };
  Some((bit_depth, chroma))
}

fn select_vp9(vp9: Vp9String) -> Option<CodecSelection> {
  let Vp9String {
    profile,
    level,
    bit_depth,
    chroma,
    ..
  } = vp9;
  let wants_422_or_444 = profile == 1 || profile == 3;
  let chroma = match chroma {
    None if wants_422_or_444 => Chroma::Yuv444,
    None | Some(0 | 1) => Chroma::Yuv420,
    Some(2) => Chroma::Yuv422,
    Some(_) => Chroma::Yuv444,
  };
  let depth_fits = (bit_depth == 8) == (profile <= 1);
  if !depth_fits || wants_422_or_444 == (chroma == Chroma::Yuv420) {
    return None;
  }
  Some(CodecSelection {
    level: Some(level),
    ..CodecSelection::new(VideoCodec::Vp9, profile, bit_depth, chroma)
  })
}

fn select_av1(av1: Av1String) -> Option<CodecSelection> {
  let Av1String {
    profile,
    level,
    bit_depth,
    ..
  } = av1;
  // 24 to 30 are reserved, 31 is no limit.
  if av1.monochrome || (24..31).contains(&level) {
    return None;
  }
  let chroma = match av1.chroma {
    Some((true, true, _)) => Chroma::Yuv420,
    Some((true, false, _)) => Chroma::Yuv422,
    Some(_) => Chroma::Yuv444,
    None if profile == 1 => Chroma::Yuv444,
    // The registration of `av01` has 110 (4:2:0) as the default, which 8 and 10 bits rule out in
    // profile 2
    None if profile == 0 || bit_depth == 12 => Chroma::Yuv420,
    None => Chroma::Yuv422,
  };
  let valid = match (profile, bit_depth) {
    (0, 8 | 10) => chroma == Chroma::Yuv420,
    (1, 8 | 10) => chroma == Chroma::Yuv444,
    (2, 8 | 10) => chroma == Chroma::Yuv422,
    (2, 12) => true,
    _ => false,
  };
  valid.then_some(CodecSelection {
    level: Some(level),
    ..CodecSelection::new(VideoCodec::Av1, profile, bit_depth, chroma)
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn format(codec: &str) -> Option<(u8, Option<u8>, u8, Chroma)> {
    let selection = CodecSelection::parse(codec)?;
    let CodecSelection {
      profile,
      level,
      bit_depth,
      chroma,
      ..
    } = selection;
    Some((profile, level, bit_depth, chroma))
  }

  #[test]
  fn profiles_decide_depth_and_chroma() {
    use Chroma::{Yuv420, Yuv422, Yuv444};
    for (codec, expected) in [
      ("vp8", (0, None, 8, Yuv420)),
      ("vp9", (0, None, 8, Yuv420)),
      ("av01", (0, None, 8, Yuv420)),
      ("h264", (100, None, 8, Yuv420)),
      ("avc1.42001E", (66, Some(30), 8, Yuv420)),
      ("avc3.4d4028", (77, Some(40), 8, Yuv420)),
      ("avc1.6E0033", (110, Some(51), 10, Yuv420)),
      ("avc1.7A0033", (122, Some(51), 10, Yuv422)),
      ("avc1.F40033", (244, Some(51), 8, Yuv444)),
      ("hvc1.1.6.L93.B0", (1, Some(93), 8, Yuv420)),
      ("hev1.2.4.H120", (2, Some(120), 10, Yuv420)),
      ("hvc1.4.10.L93.9E.08", (4, Some(93), 8, Yuv444)),
      ("hvc1.4.10.L93.9D.08", (4, Some(93), 10, Yuv422)),
      ("hvc1.4.10.L93.98.88", (4, Some(93), 12, Yuv420)),
      ("vp09.00.10.08", (0, Some(10), 8, Yuv420)),
      ("vp09.00.10.08.01.01.01.01.00", (0, Some(10), 8, Yuv420)),
      ("vp09.01.10.08.03", (1, Some(10), 8, Yuv444)),
      ("vp09.01.10.08.02", (1, Some(10), 8, Yuv422)),
      ("vp09.02.10.12", (2, Some(10), 12, Yuv420)),
      ("vp09.03.10.10", (3, Some(10), 10, Yuv444)),
      ("av01.0.04M.10", (0, Some(4), 10, Yuv420)),
      ("av01.0.04M.08.0.112.09.16.09.0", (0, Some(4), 8, Yuv420)),
      ("av01.1.04H.08.0.000", (1, Some(4), 8, Yuv444)),
      ("av01.2.04M.10", (2, Some(4), 10, Yuv422)),
      ("av01.2.04M.12", (2, Some(4), 12, Yuv420)),
      ("av01.2.04M.12.0.000", (2, Some(4), 12, Yuv444)),
    ] {
      assert_eq!(format(codec), Some(expected), "{codec}");
    }
  }

  #[test]
  fn level_variants() {
    let variant = |codec| CodecSelection::parse(codec).unwrap().level_variant;
    assert_eq!(variant("avc1.42000B"), LevelVariant::Normal);
    assert_eq!(variant("avc1.42100B"), LevelVariant::H264Level1b);
    assert_eq!(variant("avc1.640009"), LevelVariant::H264Level1b);
    assert_eq!(variant("hvc1.1.6.L120"), LevelVariant::Normal);
    assert_eq!(variant("hvc1.1.6.H120"), LevelVariant::HevcHighTier);
  }

  #[test]
  fn strings_that_no_encoder_does() {
    for codec in [
      "",
      "vP8",
      "vp8.0",
      "vp08.00.10.08",
      " vp09.00.10.08 ",
      "vp09.00.10",
      "vp09.00.12.08",
      "vp09.00.10.10",
      "vp09.02.10.08",
      "vp09.04.10.08",
      "vp09.99.99.08",
      "vp09.01.10.08.01",
      "vp09.00.10.08.03",
      "vp09.00.10.08.01.01.01.01.00.00",
      "AVC1.42001E",
      "avc1.42001",
      "avc1.42001E0",
      "avc1.+2001E",
      "avc1.58001E",
      "avc1.FF000b",
      "avc1.420029.1",
      "avc1.42002D",
      "avc1.6E101E",
      "avc2.42001E",
      "hvc1.1.6",
      "hvc1.3.E.L93.B0",
      "hvc1.C99.6FFFFFF.L93",
      "hvc1.1.6.L94",
      "hvc1.1.6.H93",
      "hvc1.A1.6.L93",
      "hvc1.1.6.L93.B0.0.0.0.0.0.0",
      "hvc1.1..L93",
      "hvc1.4.10.L93.9E.28",
      "av01.0.04.08",
      "av01.0.4M.08",
      "av01.0.24M.08",
      "av01.0.04M.12",
      "av01.1.04M.08.0.110",
      "av01.0.04M.08.1.110",
      "av01.0.04M.08.0.010",
      "av01.3.04M.08",
      "av01.9.99M.08",
    ] {
      assert_eq!(CodecSelection::parse(codec), None, "{codec}");
    }
  }
}
