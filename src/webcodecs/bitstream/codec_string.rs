//! The video codec strings of the WebCodecs codec registry: one parser for encoder, decoder and
//! muxers, and the writer for the streams of a container.
//!
//! Parsing accepts what the codec's own specification defines, with the leniency Chrome has.
//! Whether an encoder or a decoder can do it is their question.

use std::fmt::{Display, Formatter, Result as FmtResult};

use super::av1::Av1Config;
use super::hevc::is_hvcc;
use crate::ffi::AVCodecID;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecString {
  /// A name without parameters. Chrome calls the ones of codecs with profiles ambiguous; here
  /// they stay for compatibility.
  Short(AVCodecID),
  Avc(AvcString),
  Hevc(HevcString),
  Vp9(Vp9String),
  Av1(Av1String),
}

/// `avc1.PPCCLL` or `avc3.PPCCLL`: profile_idc, constraint flags and level_idc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvcString {
  pub profile: u8,
  pub constraints: u8,
  pub level: u8,
}

/// `hvc1.P.C.TL[.X]*` or `hev1.…` (ISO/IEC 14496-15, E.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcString {
  pub profile_space: u8,
  pub profile: u8,
  /// In the order of the bitstream: the flag of profile 0 is the highest bit.
  pub compatibility: u32,
  pub high_tier: bool,
  pub level: u8,
  pub constraints: [u8; 6],
}

/// `vp09.PP.LL.DD[.CC[.cp[.tc[.mc[.FF]]]]]` ("VP Codec ISO Media File Format Binding").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9String {
  pub profile: u8,
  pub level: u8,
  pub bit_depth: u8,
  /// 0 and 1: 4:2:0, 2: 4:2:2, 3: 4:4:4. `None` is 4:2:0, or left to the profile.
  pub chroma: Option<u8>,
  pub color: ColorFields,
}

/// `av01.P.LLT.DD[.M[.CCC[.cp[.tc[.mc[.F]]]]]]` ("AV1 Codec ISO Media File Format Binding").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1String {
  pub profile: u8,
  /// seq_level_idx
  pub level: u8,
  pub high_tier: bool,
  pub bit_depth: u8,
  pub monochrome: bool,
  /// subsampling_x, subsampling_y and chroma_sample_position. `None` is left to the profile.
  pub chroma: Option<(bool, bool, u8)>,
  pub color: ColorFields,
}

/// Colour primaries, transfer characteristics, matrix coefficients (ITU-T H.273) and full range
/// flag. Left out, they mean BT.709 in limited range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorFields {
  pub primaries: u8,
  pub transfer: u8,
  pub matrix: u8,
  pub full_range: bool,
}

impl Default for ColorFields {
  fn default() -> Self {
    Self {
      primaries: 1,
      transfer: 1,
      matrix: 1,
      full_range: false,
    }
  }
}

impl ColorFields {
  /// The colours of a stream. A value that is reserved or not known becomes the default.
  pub fn of_codes(primaries: i32, transfer: i32, matrix: i32, full_range: bool) -> Self {
    const UNSPECIFIED: u8 = 2;
    let default = Self::default();
    let valid = |code: i32, is_valid: fn(u8) -> bool, default: u8| {
      let code = u8::try_from(code).ok();
      code
        .filter(|&code| code != UNSPECIFIED && is_valid(code))
        .unwrap_or(default)
    };
    Self {
      primaries: valid(primaries, is_primaries, default.primaries),
      transfer: valid(transfer, is_transfer, default.transfer),
      matrix: valid(matrix, is_matrix, default.matrix),
      full_range,
    }
  }

  /// The optional last fields of a VP9 or AV1 string.
  fn parse(values: &[u8]) -> Option<Self> {
    let mut color = Self::default();
    let mut values = values.iter().copied();
    if let Some(primaries) = values.next() {
      color.primaries = Some(primaries).filter(|&code| is_primaries(code))?;
    }
    if let Some(transfer) = values.next() {
      color.transfer = Some(transfer).filter(|&code| is_transfer(code))?;
    }
    if let Some(matrix) = values.next() {
      color.matrix = Some(matrix).filter(|&code| is_matrix(code))?;
    }
    if let Some(full_range) = values.next() {
      color.full_range = Some(full_range).filter(|&flag| flag <= 1)? == 1;
    }
    values.next().is_none().then_some(color)
  }
}

fn is_primaries(code: u8) -> bool {
  matches!(code, 1 | 2 | 4..=12 | 22)
}

fn is_transfer(code: u8) -> bool {
  matches!(code, 1 | 2 | 4..=18)
}

fn is_matrix(code: u8) -> bool {
  matches!(code, 0..=2 | 4..=17)
}

/// The codec a string names, whatever its parameters are. For the muxers, which do not care.
pub fn codec_of(codec: &str) -> Option<AVCodecID> {
  let codec = codec.to_ascii_lowercase();
  match codec.split_once('.') {
    None => short_name(&codec),
    Some(("vp09", _)) => Some(AVCodecID::Vp9),
    Some((name @ ("avc1" | "avc3" | "hvc1" | "hev1" | "av01"), _)) => short_name(name),
    Some(_) => None,
  }
}

fn short_name(name: &str) -> Option<AVCodecID> {
  Some(match name {
    "h264" | "avc1" | "avc3" => AVCodecID::H264,
    "h265" | "hevc" | "hvc1" | "hev1" => AVCodecID::Hevc,
    "vp8" => AVCodecID::Vp8,
    "vp9" => AVCodecID::Vp9,
    "av1" | "av01" => AVCodecID::Av1,
    _ => return None,
  })
}

impl CodecString {
  /// `None` for a string that is malformed or of another codec. Case-sensitive, like Chrome.
  pub fn parse(codec: &str) -> Option<Self> {
    if let Some(codec) = short_name(codec) {
      return Some(Self::Short(codec));
    }
    let (four_cc, parameters) = codec.split_once('.')?;
    let fields: Vec<&str> = parameters.split('.').collect();
    match four_cc {
      "avc1" | "avc3" => AvcString::parse(&fields).map(Self::Avc),
      "hvc1" | "hev1" => HevcString::parse(&fields).map(Self::Hevc),
      "vp09" => Vp9String::parse(&fields).map(Self::Vp9),
      "av01" => Av1String::parse(&fields).map(Self::Av1),
      _ => None,
    }
  }

  pub fn codec(&self) -> AVCodecID {
    match self {
      Self::Short(codec) => *codec,
      Self::Avc(_) => AVCodecID::H264,
      Self::Hevc(_) => AVCodecID::Hevc,
      Self::Vp9(_) => AVCodecID::Vp9,
      Self::Av1(_) => AVCodecID::Av1,
    }
  }

  /// The colours it declares: BT.709 when it says nothing about them.
  pub fn color(&self) -> ColorFields {
    match self {
      Self::Vp9(vp9) => vp9.color,
      Self::Av1(av1) => av1.color,
      Self::Short(_) | Self::Avc(_) | Self::Hevc(_) => ColorFields::default(),
    }
  }
}

fn decimal(field: &str) -> Option<u8> {
  let digits = field.bytes().all(|byte| byte.is_ascii_digit());
  digits.then(|| field.parse().ok())?
}

/// A decimal number of exactly `digits` digits.
fn fixed_decimal(field: &str, digits: usize) -> Option<u8> {
  (field.len() == digits).then(|| decimal(field))?
}

fn hex(field: &str, max_digits: usize) -> Option<u32> {
  let valid = field.len() <= max_digits && field.bytes().all(|byte| byte.is_ascii_hexdigit());
  valid.then(|| u32::from_str_radix(field, 16).ok())?
}

impl AvcString {
  fn parse(fields: &[&str]) -> Option<Self> {
    let &[field] = fields else { return None };
    if field.len() != 6 {
      return None;
    }
    let [_, profile, constraints, level] = hex(field, 6)?.to_be_bytes();
    // 9 is level 1b.
    let is_level = matches!(level, 9..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52 | 60..=62);
    is_level.then_some(Self {
      profile,
      constraints,
      level,
    })
  }

  /// What an avcC record says.
  pub fn from_record(record: &[u8]) -> Option<Self> {
    match *record {
      [1, profile, constraints, level, ..] => Some(Self {
        profile,
        constraints,
        level,
      }),
      _ => None,
    }
  }
}

impl HevcString {
  fn parse(fields: &[&str]) -> Option<Self> {
    let &[profile, compatibility, tier_level, ref constraints @ ..] = fields else {
      return None;
    };
    let (profile_space, profile) = match profile.as_bytes().first()? {
      letter @ b'A'..=b'C' => (letter - b'A' + 1, &profile[1..]),
      _ => (0, profile),
    };
    let (high_tier, level) = match tier_level.strip_prefix('H') {
      Some(level) => (true, level),
      None => (false, tier_level.strip_prefix('L')?),
    };
    let mut parsed = Self {
      profile_space,
      profile: decimal(profile).filter(|&profile| profile < 32)?,
      compatibility: hex(compatibility, 8)?.reverse_bits(),
      high_tier,
      level: decimal(level)?,
      constraints: [0; 6],
    };
    if constraints.len() > parsed.constraints.len() {
      return None;
    }
    for (field, byte) in constraints.iter().zip(&mut parsed.constraints) {
      *byte = hex(field, 2)? as u8;
    }
    Some(parsed)
  }

  /// What an hvcC record says.
  pub fn from_record(record: &[u8]) -> Option<Self> {
    let record = record.first_chunk::<13>().filter(|_| is_hvcc(record))?;
    Some(Self {
      profile_space: record[1] >> 6,
      profile: record[1] & 0x1f,
      compatibility: u32::from_be_bytes([record[2], record[3], record[4], record[5]]),
      high_tier: record[1] & 0x20 != 0,
      level: record[12],
      constraints: *record[6..].first_chunk()?,
    })
  }
}

impl Vp9String {
  fn parse(fields: &[&str]) -> Option<Self> {
    let values: Vec<u8> = fields
      .iter()
      .map(|field| decimal(field))
      .collect::<Option<_>>()?;
    let &[profile, level, bit_depth, ref optional @ ..] = values.as_slice() else {
      return None;
    };
    let (chroma, color) = match optional {
      [] => (None, &[][..]),
      [chroma, color @ ..] => (Some(*chroma), color),
    };
    let valid = profile <= 3
      && matches!(level, 10 | 11 | 20 | 21 | 30 | 31 | 40 | 41 | 50..=52 | 60..=62)
      && matches!(bit_depth, 8 | 10 | 12)
      && chroma.is_none_or(|chroma| chroma <= 3);
    valid.then_some(Self {
      profile,
      level,
      bit_depth,
      chroma,
      color: ColorFields::parse(color)?,
    })
  }
}

impl Av1String {
  fn parse(fields: &[&str]) -> Option<Self> {
    /// Digits of the monochrome, chroma and colour fields
    const OPTIONAL_DIGITS: [usize; 6] = [1, 3, 2, 2, 2, 1];
    let &[profile, level_tier, bit_depth, ref optional @ ..] = fields else {
      return None;
    };
    if optional.len() > OPTIONAL_DIGITS.len() {
      return None;
    }
    let optional: Vec<u8> = optional
      .iter()
      .zip(OPTIONAL_DIGITS)
      .map(|(field, digits)| fixed_decimal(field, digits))
      .collect::<Option<_>>()?;
    let (high_tier, level) = match level_tier.strip_suffix('H') {
      Some(level) => (true, level),
      None => (false, level_tier.strip_suffix('M')?),
    };
    let profile = fixed_decimal(profile, 1).filter(|&profile| profile <= 2)?;
    let level = fixed_decimal(level, 2).filter(|&level| level <= 31)?;
    let bit_depth = fixed_decimal(bit_depth, 2).filter(|depth| matches!(depth, 8 | 10 | 12))?;
    let monochrome = match optional.first() {
      None | Some(0) => false,
      // The High profile has no monochrome.
      Some(1) if profile != 1 => true,
      Some(_) => return None,
    };
    let chroma = match optional.get(1) {
      None => None,
      Some(digits @ 110..=113) => Some((true, true, digits % 10)),
      Some(100) => Some((true, false, 0)),
      Some(0) => Some((false, false, 0)),
      Some(_) => return None,
    };
    Some(Self {
      profile,
      level,
      high_tier,
      bit_depth,
      monochrome,
      chroma,
      color: ColorFields::parse(optional.get(2..).unwrap_or_default())?,
    })
  }

  /// What an av1C record says, and the colours of the stream.
  pub fn from_config(config: &Av1Config, color: ColorFields) -> Self {
    Self {
      profile: config.profile,
      level: config.level,
      high_tier: config.high_tier,
      bit_depth: config.bit_depth,
      monochrome: config.monochrome,
      chroma: Some((
        config.subsampling_x,
        config.subsampling_y,
        config.chroma_sample_position,
      )),
      color,
    }
  }
}

impl Display for AvcString {
  fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
    let Self {
      profile,
      constraints,
      level,
    } = self;
    write!(f, "avc1.{profile:02X}{constraints:02X}{level:02X}")
  }
}

impl Display for HevcString {
  fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
    let space = ["", "A", "B", "C"][usize::from(self.profile_space & 3)];
    let tier = if self.high_tier { 'H' } else { 'L' };
    write!(
      f,
      "hev1.{space}{}.{:X}.{tier}{}",
      self.profile,
      self.compatibility.reverse_bits(),
      self.level
    )?;
    // Zero bytes at the end are left out.
    let used = self.constraints.iter().rposition(|&byte| byte != 0);
    for byte in &self.constraints[..used.map_or(0, |last| last + 1)] {
      write!(f, ".{byte:X}")?;
    }
    Ok(())
  }
}

impl Display for Vp9String {
  /// The optional fields are left out for 4:2:0 in the default colours.
  fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
    let Self {
      profile,
      level,
      bit_depth,
      chroma,
      color,
    } = self;
    write!(f, "vp09.{profile:02}.{level:02}.{bit_depth:02}")?;
    if let Some(chroma) = chroma.or((*color != ColorFields::default()).then_some(1)) {
      write!(
        f,
        ".{chroma:02}.{:02}.{:02}.{:02}.{:02}",
        color.primaries,
        color.transfer,
        color.matrix,
        u8::from(color.full_range)
      )?;
    }
    Ok(())
  }
}

impl Display for Av1String {
  /// The optional fields are left out for 4:2:0 in the default colours.
  fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
    let Self {
      profile,
      level,
      high_tier,
      bit_depth,
      monochrome,
      chroma,
      color,
    } = self;
    let tier = if *high_tier { 'H' } else { 'M' };
    write!(f, "av01.{profile}.{level:02}{tier}.{bit_depth:02}")?;
    let (x, y, position) = chroma.unwrap_or(match profile {
      0 => (true, true, 0),
      1 => (false, false, 0),
      _ => (true, false, 0),
    });
    let is_420 = x && y;
    if *monochrome || !is_420 || *color != ColorFields::default() {
      write!(
        f,
        ".{}.{}{}{position}.{:02}.{:02}.{:02}.{}",
        u8::from(*monochrome),
        u8::from(x),
        u8::from(y),
        color.primaries,
        color.transfer,
        color.matrix,
        u8::from(color.full_range)
      )?;
    }
    Ok(())
  }
}

impl Display for CodecString {
  fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
    match self {
      Self::Short(codec) => f.write_str(match codec {
        AVCodecID::H264 => "avc1",
        AVCodecID::Hevc => "hev1",
        AVCodecID::Vp8 => "vp8",
        AVCodecID::Vp9 => "vp9",
        _ => "av01",
      }),
      Self::Avc(avc) => avc.fmt(f),
      Self::Hevc(hevc) => hevc.fmt(f),
      Self::Vp9(vp9) => vp9.fmt(f),
      Self::Av1(av1) => av1.fmt(f),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn valid_strings_name_their_codec() {
    for (codec, id) in [
      ("avc1.42001E", AVCodecID::H264),
      ("avc3.64001f", AVCodecID::H264),
      ("avc1.F4000A", AVCodecID::H264),
      ("hev1.1.6.L93.B0", AVCodecID::Hevc),
      ("hvc1.4.10.H120.9D.8", AVCodecID::Hevc),
      ("hvc1.A4.10.H120.9D.0.8", AVCodecID::Hevc),
      ("hvc1.2.4.L153", AVCodecID::Hevc),
      ("vp8", AVCodecID::Vp8),
      ("vp9", AVCodecID::Vp9),
      ("vp09.00.10.08", AVCodecID::Vp9),
      ("vp09.0.10.8", AVCodecID::Vp9),
      ("vp09.02.10.10.01.09.16.09.01", AVCodecID::Vp9),
      ("av01.0.04M.08", AVCodecID::Av1),
      ("av01.0.31H.10.0.112.09.16.09.0", AVCodecID::Av1),
      ("av01.2.15M.10.0.100", AVCodecID::Av1),
      ("av01.0.04M.08.1", AVCodecID::Av1),
      ("av1", AVCodecID::Av1),
      ("hevc", AVCodecID::Hevc),
      ("h264", AVCodecID::H264),
    ] {
      let parsed = CodecString::parse(codec).unwrap_or_else(|| panic!("{codec}"));
      assert_eq!(parsed.codec(), id, "{codec}");
      assert_eq!(codec_of(codec), Some(id), "{codec}");
      assert_eq!(codec_of(&codec.to_uppercase()), Some(id), "{codec}");
      // What is written says the same.
      let written = CodecString::parse(&parsed.to_string()).unwrap();
      assert_eq!(written.to_string(), parsed.to_string(), "{codec}");
      assert_eq!(written.codec(), id, "{codec}");
    }
    for codec in [
      "",
      "vp",
      "vp09",
      "vp8x",
      "vp8.0",
      "avc10.42001E",
      "unknown-codec",
    ] {
      assert_eq!(codec_of(codec), None, "{codec}");
    }
  }

  #[test]
  fn malformed_strings() {
    for codec in [
      "",
      "bogus",
      "VP8",
      "vp8 ",
      "vp8.0",
      " vp09.00.10.08",
      "vp08.00.10.08",
      "video/webm; codecs=\"vp8\"",
      // AVC: a digit too few or too many, level 2.9
      "avc1.42001",
      "avc1.42001E0",
      "avc1.42001E.1",
      "avc1.42 01E",
      "avc1.+2001E",
      "avc1.4D401D",
      "AVC1.42001E",
      "avc2.42001E",
      // HEVC: missing fields, malformed level and constraints
      "hvc1.1",
      "hvc1.1.6",
      "hvc1.1..L93",
      "hvc1..6.L93",
      "hvc1.D1.6.L93",
      "hvc1.1.123456789.L93",
      "hev1.1.6.93.B0",
      "hev1.1.6.M93",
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
      // AV1: missing fields, unknown profile, level, tier, depth, chroma, colour, bad widths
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
      "av01.0.04M.08.2",
      "av01.0.04M.08.0.113.01.01.01.2",
      "av01.0.04M.08.0.113.03",
      "av01.0.04M.08.0.101",
      "av01.0.04M.08.0.114",
      "av01.0.04M.08.0.010",
      "av01.0.04M.08.0.11",
      "av01.0.04M.08.0.110.01.01.01.0.0",
    ] {
      assert_eq!(CodecString::parse(codec), None, "{codec:?}");
    }
  }

  #[test]
  fn fields() {
    let parse = |codec| CodecString::parse(codec).unwrap();
    assert_eq!(
      parse("avc1.4D401F"),
      CodecString::Avc(AvcString {
        profile: 77,
        constraints: 0x40,
        level: 31
      })
    );
    assert_eq!(
      parse("hvc1.A4.10.H120.9D.0.8"),
      CodecString::Hevc(HevcString {
        profile_space: 1,
        profile: 4,
        // general_profile_compatibility_flag[4]
        compatibility: 1 << 27,
        high_tier: true,
        level: 120,
        constraints: [0x9d, 0, 8, 0, 0, 0],
      })
    );
    let hdr = ColorFields {
      primaries: 9,
      transfer: 16,
      matrix: 9,
      full_range: true,
    };
    assert_eq!(
      parse("vp09.02.10.10.01.09.16.09.01"),
      CodecString::Vp9(Vp9String {
        profile: 2,
        level: 10,
        bit_depth: 10,
        chroma: Some(1),
        color: hdr,
      })
    );
    assert_eq!(
      parse("av01.0.13H.10.0.112.09.16.09.1"),
      CodecString::Av1(Av1String {
        profile: 0,
        level: 13,
        high_tier: true,
        bit_depth: 10,
        monochrome: false,
        chroma: Some((true, true, 2)),
        color: hdr,
      })
    );
    // Fields that are not there have their defaults.
    let CodecString::Av1(short) = parse("av01.0.04M.08.0.110.09") else {
      panic!("AV1");
    };
    assert_eq!(
      short.color,
      ColorFields {
        primaries: 9,
        ..Default::default()
      }
    );
  }

  #[test]
  fn colours_that_no_string_can_have() {
    let color = ColorFields::of_codes(9, 16, 9, true);
    assert_eq!((color.primaries, color.transfer, color.matrix), (9, 16, 9));
    for unknown in [-1, 2, 3, 23, 1000] {
      let color = ColorFields::of_codes(unknown, unknown, unknown, false);
      assert_eq!(color, ColorFields::default(), "{unknown}");
    }
    assert_eq!(ColorFields::of_codes(1, 13, 0, true).matrix, 0);
  }
}
