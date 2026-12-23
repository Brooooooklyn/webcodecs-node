//! What a codec string asks of an encoder.

use crate::codec::encoder::{Chroma, LevelVariant, VideoCodec};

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
    // Chrome calls the short names of codecs with profiles ambiguous. They stay for
    // compatibility and mean the most common profile.
    match codec {
      "vp8" => return Some(Self::new(VideoCodec::Vp8, 0, 8, Chroma::Yuv420)),
      "vp9" => return Some(Self::new(VideoCodec::Vp9, 0, 8, Chroma::Yuv420)),
      "av1" | "av01" => return Some(Self::new(VideoCodec::Av1, 0, 8, Chroma::Yuv420)),
      "h264" | "avc1" | "avc3" => {
        return Some(Self::new(VideoCodec::H264, 100, 8, Chroma::Yuv420));
      }
      "h265" | "hevc" | "hvc1" | "hev1" => {
        return Some(Self::new(VideoCodec::Hevc, 1, 8, Chroma::Yuv420));
      }
      _ => {}
    }
    let (name, fields) = codec.split_once('.')?;
    let fields: Vec<&str> = fields.split('.').collect();
    match name {
      "avc1" | "avc3" => parse_avc(&fields),
      "hvc1" | "hev1" => parse_hevc(&fields),
      "vp09" => parse_vp9(&fields),
      "av01" => parse_av1(&fields),
      _ => None,
    }
  }
}

fn decimal(field: &str, digits: usize) -> Option<u8> {
  let valid = field.len() == digits && field.bytes().all(|byte| byte.is_ascii_digit());
  valid.then(|| field.parse().ok())?
}

fn hex(field: &str) -> Option<u8> {
  let valid = matches!(field.len(), 1 | 2) && field.bytes().all(|byte| byte.is_ascii_hexdigit());
  valid.then(|| u8::from_str_radix(field, 16).ok())?
}

/// `PPCCLL`: profile_idc, constraint flags and level_idc in hexadecimal.
fn parse_avc(fields: &[&str]) -> Option<CodecSelection> {
  let &[field] = fields else { return None };
  if field.len() != 6 {
    return None;
  }
  let profile = hex(field.get(0..2)?)?;
  let constraints = hex(field.get(2..4)?)?;
  let level = hex(field.get(4..6)?)?;
  let constraint_set3 = constraints & 0x10 != 0;

  let (bit_depth, chroma) = match profile {
    66 | 77 | 100 => (8, Chroma::Yuv420),
    110 => (10, Chroma::Yuv420),
    122 => (10, Chroma::Yuv422),
    244 => (8, Chroma::Yuv444),
    _ => return None,
  };
  let mut selection = CodecSelection::new(VideoCodec::H264, profile, bit_depth, chroma);
  // In the profiles above High the flag means intra pictures only.
  if profile > 100 && constraint_set3 {
    return None;
  }
  selection.level_variant = match level {
    11 if profile < 100 && constraint_set3 => LevelVariant::H264Level1b,
    9 => LevelVariant::H264Level1b,
    10..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52 | 60..=62 => LevelVariant::Normal,
    _ => return None,
  };
  selection.level = Some(level);
  Some(selection)
}

/// `P.C.TL[.X]*` of ISO/IEC 14496-15: profile, compatibility flags, tier and level, and up to
/// six bytes of constraint flags.
fn parse_hevc(fields: &[&str]) -> Option<CodecSelection> {
  let &[profile, compatibility, tier_level, ref constraints @ ..] = fields else {
    return None;
  };
  let is_hex = |field: &str| field.bytes().all(|byte| byte.is_ascii_hexdigit());
  if !(1..=8).contains(&compatibility.len()) || !is_hex(compatibility) || constraints.len() > 6 {
    return None;
  }
  let constraints: Vec<u8> = constraints
    .iter()
    .map(|field| hex(field))
    .collect::<Option<_>>()?;

  let profile = decimal(profile, profile.len())?;
  let (bit_depth, chroma) = match profile {
    1 => (8, Chroma::Yuv420),
    2 => (10, Chroma::Yuv420),
    4 => range_extensions_format(&constraints)?,
    _ => return None,
  };
  let mut selection = CodecSelection::new(VideoCodec::Hevc, profile, bit_depth, chroma);

  let level = tier_level.get(1..)?;
  let level = decimal(level, level.len())?;
  if !matches!(
    level,
    30 | 60 | 63 | 90 | 93 | 120 | 123 | 150 | 153 | 156 | 180 | 183 | 186
  ) {
    return None;
  }
  selection.level = Some(level);
  selection.level_variant = match tier_level.as_bytes()[0] {
    b'L' => LevelVariant::Normal,
    // There is no high tier below level 4.
    b'H' if level >= 120 => LevelVariant::HevcHighTier,
    _ => return None,
  };
  Some(selection)
}

/// The format range extensions share one profile number. The constraint flags say what a
/// stream may use, and the encoder gets the most precise format they allow.
fn range_extensions_format(constraints: &[u8]) -> Option<(u8, Chroma)> {
  let first = constraints.first().copied().unwrap_or(0);
  let second = constraints.get(1).copied().unwrap_or(0);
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

/// Profile, level, bit depth, chroma, three colour fields and the range, all but the first
/// three optional.
fn parse_vp9(fields: &[&str]) -> Option<CodecSelection> {
  let fields: Vec<u8> = fields
    .iter()
    .map(|field| decimal(field, 2))
    .collect::<Option<_>>()?;
  let &[profile, level, bit_depth, ref optional @ ..] = fields.as_slice() else {
    return None;
  };
  if optional.len() > 5
    || !matches!(
      level,
      10 | 11 | 20 | 21 | 30 | 31 | 40 | 41 | 50 | 51 | 52 | 60 | 61 | 62
    )
  {
    return None;
  }
  let wants_422_or_444 = profile == 1 || profile == 3;
  let chroma = match optional.first() {
    None if wants_422_or_444 => Chroma::Yuv444,
    None | Some(0 | 1) => Chroma::Yuv420,
    Some(2) => Chroma::Yuv422,
    Some(3) => Chroma::Yuv444,
    Some(_) => return None,
  };
  let depth_fits = match profile {
    0 | 1 => bit_depth == 8,
    2 | 3 => bit_depth == 10 || bit_depth == 12,
    _ => false,
  };
  if !depth_fits || wants_422_or_444 == (chroma == Chroma::Yuv420) {
    return None;
  }
  let selection = CodecSelection::new(VideoCodec::Vp9, profile, bit_depth, chroma);
  Some(CodecSelection {
    level: Some(level),
    ..selection
  })
}

/// Profile, level and tier, bit depth, monochrome, chroma, three colour fields and the range,
/// all but the first three optional.
fn parse_av1(fields: &[&str]) -> Option<CodecSelection> {
  let &[profile, level_tier, bit_depth, ref optional @ ..] = fields else {
    return None;
  };
  let profile = decimal(profile, 1)?;
  let level = decimal(level_tier.strip_suffix(['M', 'H'])?, 2)?;
  let bit_depth = decimal(bit_depth, 2)?;
  if level > 23 && level != 31 {
    return None;
  }
  const OPTIONAL_DIGITS: [usize; 6] = [1, 3, 2, 2, 2, 1];
  if optional.len() > OPTIONAL_DIGITS.len() {
    return None;
  }
  for (field, digits) in optional.iter().zip(OPTIONAL_DIGITS) {
    decimal(field, digits)?;
  }
  if optional
    .first()
    .is_some_and(|monochrome| *monochrome != "0")
  {
    return None;
  }
  let default_chroma = match profile {
    0 => Chroma::Yuv420,
    1 => Chroma::Yuv444,
    _ => Chroma::Yuv422,
  };
  // Subsampling in x and y, then the position of the chroma samples.
  let chroma = match optional.get(1).and_then(|field| field.get(..2)) {
    None => default_chroma,
    Some("11") => Chroma::Yuv420,
    Some("10") => Chroma::Yuv422,
    Some("00") => Chroma::Yuv444,
    Some(_) => return None,
  };
  let valid = match (profile, bit_depth) {
    (0, 8 | 10) => chroma == Chroma::Yuv420,
    (1, 8 | 10) => chroma == Chroma::Yuv444,
    (2, 8 | 10) => chroma == Chroma::Yuv422,
    (2, 12) => true,
    _ => false,
  };
  if !valid {
    return None;
  }
  let selection = CodecSelection::new(VideoCodec::Av1, profile, bit_depth, chroma);
  Some(CodecSelection {
    level: Some(level),
    ..selection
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
  fn malformed_and_unsupported_strings() {
    for codec in [
      "",
      "vP8",
      "vp8.0",
      "vp08.00.10.08",
      " vp09.00.10.08 ",
      "vp09.00.10",
      "vp09.0.10.08",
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
      "hvc1.1.6.M93",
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
