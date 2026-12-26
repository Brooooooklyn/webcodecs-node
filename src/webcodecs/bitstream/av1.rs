//! AV1: open bitstream units, the av1C record and what makes a key frame.

use super::bits::{BitReader, Bytes};
use std::borrow::Cow;

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_METADATA: u8 = 5;
const OBU_FRAME: u8 = 6;
const OBU_PADDING: u8 = 15;

const FORBIDDEN: u8 = 0x80;
const HAS_EXTENSION: u8 = 0b100;
const HAS_SIZE: u8 = 0b10;

/// An open bitstream unit.
#[derive(Debug, Clone, Copy)]
struct Obu<'a> {
  header: u8,
  extension: Option<u8>,
  payload: &'a [u8],
  /// The whole unit.
  data: &'a [u8],
}

impl Obu<'_> {
  fn kind(&self) -> u8 {
    self.header >> 3 & 0xf
  }

  /// The unit with its size. Only the last one of a temporal unit may be without.
  fn with_size(&self) -> Vec<u8> {
    if self.header & HAS_SIZE != 0 {
      return self.data.to_vec();
    }
    let mut data = vec![self.header | HAS_SIZE];
    data.extend(self.extension);
    let mut size = self.payload.len();
    while size > 0x7f {
      data.push(size as u8 | 0x80);
      size >>= 7;
    }
    data.push(size as u8);
    data.extend(self.payload);
    data
  }
}

/// The units of a chunk as dav1d reads them, up to the first broken one. It does not look at the
/// forbidden bit, so what keeps something away from it must not do so either.
fn obus(data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
  let mut bytes = Bytes(data);
  std::iter::from_fn(move || {
    let start = bytes.0;
    let header = bytes.u8()?;
    let extension = match header & HAS_EXTENSION {
      0 => None,
      _ => Some(bytes.u8()?),
    };
    let size = match header & HAS_SIZE {
      0 => bytes.0.len(),
      _ => bytes.leb128()?,
    };
    Some(Obu {
      header,
      extension,
      payload: bytes.take(size)?,
      data: &start[..start.len() - bytes.0.len()],
    })
  })
}

/// The units up to the first one that is broken or has the forbidden bit: what others than dav1d
/// read, as FFmpeg's muxers and Chrome where it looks for a key frame.
fn valid_obus(data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
  obus(data).take_while(|obu| obu.header & FORBIDDEN == 0)
}

/// Whether a chunk consists of whole units.
pub fn is_well_formed(data: &[u8]) -> bool {
  valid_obus(data).map(|obu| obu.data.len()).sum::<usize>() == data.len()
}

/// The first sequence header OBU, with its size.
pub fn sequence_header(data: &[u8]) -> Option<Vec<u8>> {
  let header = valid_obus(data).find(|obu| obu.kind() == OBU_SEQUENCE_HEADER)?;
  Some(header.with_size())
}

/// A temporal unit with a sequence header in front, behind the temporal delimiter if it has one.
pub fn with_sequence_header(unit: &[u8], header: &[u8]) -> Vec<u8> {
  let delimiter = obus(unit)
    .next()
    .filter(|obu| obu.kind() == OBU_TEMPORAL_DELIMITER)
    .map_or(0, |obu| obu.data.len());
  let (delimiter, rest) = unit.split_at(delimiter);
  [delimiter, header, rest].concat()
}

/// The start of an AV1CodecConfigurationRecord ("AV1 Codec ISO Media File Format Binding",
/// 2.3.3), which repeats parts of the sequence header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1Config {
  pub profile: u8,
  /// seq_level_idx
  pub level: u8,
  pub high_tier: bool,
  pub bit_depth: u8,
  pub monochrome: bool,
  pub subsampling_x: bool,
  pub subsampling_y: bool,
  pub chroma_sample_position: u8,
}

/// Marker and version
const AV1C_START: u8 = 0x81;
const AV1C_LEN: usize = 4;

/// Whether extradata is an av1C record. As an OBU header its first byte would have the forbidden
/// bit.
pub fn is_av1c(extradata: &[u8]) -> bool {
  extradata.len() >= AV1C_LEN && extradata[0] == AV1C_START
}

/// The OBUs in a record.
pub fn av1c_obus(record: &[u8]) -> &[u8] {
  record.get(AV1C_LEN..).unwrap_or_default()
}

impl Av1Config {
  pub fn from_record(record: &[u8]) -> Option<Self> {
    if !is_av1c(record) {
      return None;
    }
    let (first, second) = (record[1], record[2]);
    let flag = |bit: u8| second >> bit & 1 != 0;
    let (subsampling_x, subsampling_y) = (flag(3), flag(2));
    Some(Self {
      profile: first >> 5,
      level: first & 0x1f,
      high_tier: flag(7),
      bit_depth: match (flag(6), flag(5)) {
        (true, true) => 12,
        (true, false) => 10,
        (false, _) => 8,
      },
      monochrome: flag(4),
      subsampling_x,
      subsampling_y,
      chroma_sample_position: if subsampling_x && subsampling_y {
        second & 3
      } else {
        0
      },
    })
  }

  /// Read the payload of a sequence header OBU (AV1 specification, 5.5).
  fn from_sequence_header(payload: &[u8]) -> Option<Self> {
    let mut reader = BitReader::new(payload);
    let SequenceStart {
      profile,
      reduced,
      level,
      high_tier,
      ..
    } = SequenceStart::read(&mut reader)?;
    if !reduced && reader.bit()? {
      // Sizes of the frame ids
      reader.skip(7);
    }
    // Superblock size, filter intra, intra edge filter
    reader.skip(3);
    if !reduced {
      // Compound tools, warped motion, dual filter
      reader.skip(4);
      let order_hint = reader.bit()?;
      if order_hint {
        reader.skip(2);
      }
      let screen_content_tools = reader.bit()? || reader.bit()?;
      if screen_content_tools && !reader.bit()? {
        reader.skip(1);
      }
      if order_hint {
        reader.skip(3);
      }
    }
    // Superres, CDEF, loop restoration
    reader.skip(3);

    let high_bitdepth = reader.bit()?;
    let twelve_bit = profile == 2 && high_bitdepth && reader.bit()?;
    let monochrome = profile != 1 && reader.bit()?;
    let color = if reader.bit()? {
      [reader.u8()?, reader.u8()?, reader.u8()?]
    } else {
      [2, 2, 2]
    };
    const SRGB: [u8; 3] = [1, 13, 0];
    let (subsampling_x, subsampling_y) = if monochrome {
      (true, true)
    } else if color == SRGB {
      (false, false)
    } else {
      let _full_range = reader.bit()?;
      match profile {
        0 => (true, true),
        1 => (false, false),
        _ if twelve_bit => {
          let x = reader.bit()?;
          (x, x && reader.bit()?)
        }
        _ => (true, false),
      }
    };
    let chroma_sample_position = if !monochrome && subsampling_x && subsampling_y {
      reader.bits(2)? as u8
    } else {
      0
    };
    Some(Self {
      profile,
      level,
      high_tier,
      bit_depth: match (high_bitdepth, twelve_bit) {
        (_, true) => 12,
        (true, _) => 10,
        _ => 8,
      },
      monochrome,
      subsampling_x,
      subsampling_y,
      chroma_sample_position,
    })
  }

  /// The four bytes of the record before its OBUs.
  fn to_record(self) -> [u8; AV1C_LEN] {
    let flags = [
      self.high_tier,
      self.bit_depth > 8,
      self.bit_depth == 12,
      self.monochrome,
      self.subsampling_x,
      self.subsampling_y,
    ];
    let flags = flags
      .iter()
      .fold(0, |byte, flag| byte << 1 | u8::from(*flag));
    [
      AV1C_START,
      self.profile << 5 | self.level,
      flags << 2 | self.chroma_sample_position,
      // No initial presentation delay
      0,
    ]
  }
}

/// The fields of a sequence header up to the largest size of its frames
struct SequenceStart {
  profile: u8,
  /// reduced_still_picture_header
  reduced: bool,
  level: u8,
  high_tier: bool,
  max_size: (u32, u32),
}

impl SequenceStart {
  fn read(reader: &mut BitReader) -> Option<Self> {
    let profile = reader.bits(3)? as u8;
    let _still_picture = reader.bit()?;
    let reduced = reader.bit()?;
    let (level, high_tier) = if reduced {
      (reader.bits(5)? as u8, false)
    } else {
      operating_point(reader)?
    };
    let width_bits = reader.bits(4)? + 1;
    let height_bits = reader.bits(4)? + 1;
    Some(Self {
      profile,
      reduced,
      level,
      high_tier,
      max_size: (reader.bits(width_bits)? + 1, reader.bits(height_bits)? + 1),
    })
  }
}

/// The largest width and height that each sequence header in these OBUs allows its frames, None for
/// one that ends early
pub fn max_frame_sizes(data: &[u8]) -> impl Iterator<Item = Option<(u32, u32)>> {
  obus(data)
    .filter(|obu| obu.kind() == OBU_SEQUENCE_HEADER)
    .map(|obu| SequenceStart::read(&mut BitReader::new(obu.payload)).map(|start| start.max_size))
}

/// Read up to the end of the operating points. Returns the level and tier of the first.
fn operating_point(reader: &mut BitReader) -> Option<(u8, bool)> {
  let mut delay_bits = None;
  let has_timing_info = reader.bit()?;
  if has_timing_info {
    reader.skip(64);
    let equal_picture_interval = reader.bit()?;
    if equal_picture_interval {
      reader.ue()?;
    }
    let has_decoder_model = reader.bit()?;
    if has_decoder_model {
      delay_bits = Some(reader.bits(5)? as usize + 1);
      reader.skip(42);
    }
  }
  let has_display_delay = reader.bit()?;
  let mut first = None;
  for _ in 0..=reader.bits(5)? {
    reader.skip(12);
    let level = reader.bits(5)? as u8;
    let high_tier = level > 7 && reader.bit()?;
    if let Some(bits) = delay_bits
      && reader.bit()?
    {
      reader.skip(2 * bits + 1);
    }
    if has_display_delay && reader.bit()? {
      reader.skip(4);
    }
    first.get_or_insert((level, high_tier));
  }
  first
}

/// The av1C record for a record or for OBUs with a sequence header.
pub fn av1c(data: &[u8]) -> Option<Vec<u8>> {
  if is_av1c(data) {
    return Some(data.to_vec());
  }
  let header = valid_obus(data).find(|obu| obu.kind() == OBU_SEQUENCE_HEADER)?;
  let config = Av1Config::from_sequence_header(header.payload)?;
  Some([&config.to_record()[..], &header.with_size()].concat())
}

/// The temporal units of a chunk, which should be one. Each starts with a temporal delimiter.
pub fn temporal_units(chunk: &[u8]) -> impl Iterator<Item = &[u8]> {
  let mut rest = Some(chunk);
  std::iter::from_fn(move || {
    let data = rest?;
    let mut length = 0;
    let mut has_content = false;
    for obu in obus(data) {
      if obu.kind() != OBU_TEMPORAL_DELIMITER {
        has_content = true;
      } else if has_content {
        let (unit, tail) = data.split_at(length);
        rest = Some(tail);
        return Some(unit);
      }
      length += obu.data.len();
    }
    rest = None;
    Some(data)
  })
}

/// A temporal unit with padding in place of its ITU-T T.35 metadata: HDR10+, closed captions and the
/// like. FFmpeg gives a picture up when it cannot read these, and WebCodecs shows nothing of them.
pub fn without_t35_metadata(unit: &[u8]) -> Cow<'_, [u8]> {
  const METADATA_TYPE_ITUT_T35: usize = 4;
  let mut result = Cow::Borrowed(unit);
  let mut start = 0;
  for obu in obus(unit) {
    if obu.kind() == OBU_METADATA && Bytes(obu.payload).leb128() == Some(METADATA_TYPE_ITUT_T35) {
      result.to_mut()[start] = obu.header & !(0xf << 3) | OBU_PADDING << 3;
    }
    start += obu.data.len();
  }
  result
}

/// Whether the temporal unit shows a picture: one that it brings or one from before.
pub(super) fn shows_frame(unit: &[u8]) -> bool {
  let mut always_shown = false;
  obus(unit).any(|obu| match (obu.kind(), obu.payload.first()) {
    (OBU_SEQUENCE_HEADER, Some(first)) => {
      always_shown = is_reduced_still_picture(*first);
      false
    }
    // show_existing_frame, or show_frame behind the type
    (OBU_FRAME_HEADER | OBU_FRAME, Some(first)) => always_shown || first & 0x90 != 0,
    _ => false,
  })
}

/// reduced_still_picture_header, from the first byte of a sequence header. The frame header has no
/// type then, it is a key frame that is shown.
fn is_reduced_still_picture(first: u8) -> bool {
  first & 0x08 != 0
}

/// The first frame header of the temporal unit is a KEY_FRAME (AV1 specification, 5.9.2). A unit
/// without a frame header, or that is no sequence of OBUs at all, is none.
pub(super) fn is_key_frame(data: &[u8]) -> bool {
  for obu in valid_obus(data) {
    let Some(&first) = obu.payload.first() else {
      continue;
    };
    match obu.kind() {
      OBU_SEQUENCE_HEADER if is_reduced_still_picture(first) => return true,
      OBU_FRAME_HEADER | OBU_FRAME => {
        let show_existing_frame = first & 0x80 != 0;
        return !show_existing_frame && first >> 5 & 0x3 == 0;
      }
      _ => {}
    }
  }
  false
}

/// Whether a decoder can start at this temporal unit and then gives every frame like one that read
/// the units before it: a sequence header, then a KEY_FRAME that is shown, which resets the rest of
/// the decoder's state (AV1 specification, 7.20).
pub fn starts_sequence(data: &[u8]) -> bool {
  let mut units = obus(data);
  let is_frame = |obu: &Obu| matches!(obu.kind(), OBU_FRAME_HEADER | OBU_FRAME);
  let header = units.find(|obu| obu.kind() == OBU_SEQUENCE_HEADER || is_frame(obu));
  let header = header.filter(|first| !is_frame(first));
  let Some(&header) = header.as_ref().and_then(|header| header.payload.first()) else {
    return false;
  };
  let frame = units.find(is_frame);
  let Some(&frame) = frame.as_ref().and_then(|frame| frame.payload.first()) else {
    return false;
  };
  // show_existing_frame (0), frame_type (KEY_FRAME) and show_frame (1)
  is_reduced_still_picture(header) || frame >> 4 == 0b0001
}

#[cfg(test)]
mod tests {
  use super::*;

  const HEADER: [u8; 5] = [0x0a, 0x03, 1, 2, 3];
  const DELIMITER: [u8; 2] = [0x12, 0];
  const FRAME: [u8; 4] = [0x32, 0x02, 9, 9];

  #[test]
  fn the_sequence_header_of_a_unit() {
    let unit = [&DELIMITER[..], &HEADER, &FRAME].concat();
    assert_eq!(sequence_header(&unit).as_deref(), Some(&HEADER[..]));
    assert_eq!(sequence_header(&FRAME), None);
    // The last unit may have no size, but the record must have it.
    assert_eq!(
      sequence_header(&[0x08, 1, 2, 3]).as_deref(),
      Some(&HEADER[..])
    );
    let long = [&[0x0c, 0x20][..], &[7; 200]].concat();
    let sized = sequence_header(&long).unwrap();
    assert_eq!(sized[..4], [0x0e, 0x20, 0xc8, 0x01]);
    assert_eq!(sequence_header(&sized), Some(sized));

    // sizes that run past the end, or that do not end
    for broken in [
      &[0x0a, 0x7f, 1][..],
      &[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
      &[0x0a],
      &[0x0e],
      &[0x8a, 0x03, 1, 2, 3],
    ] {
      assert_eq!(sequence_header(broken), None);
    }
  }

  #[test]
  fn the_forbidden_bit_stops_only_those_whom_it_stops() {
    let key_frame = [0x32, 1, 0x10];
    let odd = [&DELIMITER[..], &[0xfa, 0], &[0x0a, 1, 0], &key_frame].concat();
    // FFmpeg's muxers and Chrome where it looks for a key frame
    assert!(!is_well_formed(&odd));
    assert!(!is_key_frame(&odd));
    assert_eq!(sequence_header(&odd), None);
    assert_eq!(av1c(&odd), None);
    // dav1d goes on
    assert!(starts_sequence(&odd));
    assert!(shows_frame(&odd));
    assert_eq!(max_frame_sizes(&odd).collect::<Vec<_>>(), [None]);
    let twice = odd.repeat(2);
    assert_eq!(temporal_units(&twice).count(), 2);
    let t35 = [&odd[..], &[0x2a, 2, 4, 0xb5]].concat();
    let padding = [&odd[..], &[0x7a, 2, 4, 0xb5]].concat();
    assert_eq!(without_t35_metadata(&t35), padding);
    assert_eq!(
      without_t35_metadata(&[0xaa, 2, 4, 0xb5]),
      &[0xfa, 2, 4, 0xb5][..]
    );
  }

  #[test]
  fn a_sequence_header_goes_behind_the_delimiter() {
    let unit = [&DELIMITER[..], &FRAME].concat();
    assert_eq!(
      with_sequence_header(&unit, &HEADER),
      [&DELIMITER[..], &HEADER, &FRAME].concat()
    );
    assert_eq!(
      with_sequence_header(&FRAME, &HEADER),
      [&HEADER[..], &FRAME].concat()
    );
  }

  #[test]
  fn a_chunk_is_split_at_its_delimiters() {
    let units = |data: &[u8]| {
      let units = temporal_units(data).map(<[u8]>::to_vec);
      units.collect::<Vec<_>>()
    };
    let first = [&DELIMITER[..], &HEADER, &FRAME, &FRAME].concat();
    let second = [&DELIMITER[..], &DELIMITER, &FRAME].concat();
    assert_eq!(units(&first), [&first[..]]);
    let both = [&first[..], &second].concat();
    assert_eq!(units(&both), [&first[..], &second]);
    // No delimiter in front, and something broken at the end
    let odd = [&FRAME[..], &second, &[0xff, 1]].concat();
    assert_eq!(units(&odd), [&FRAME[..], &odd[FRAME.len()..]]);
    for data in [&[][..], &[0xff], &DELIMITER, &DELIMITER.repeat(3)] {
      assert_eq!(units(data), [data]);
    }
  }

  #[test]
  fn t35_metadata_becomes_padding() {
    // One with a size and an extension, one with a type in two bytes, and content light levels
    let sized = [0x2e, 0x20, 3, 4, 0xb5, 0x80];
    let long_type = [0x2a, 3, 0x84, 0, 0x80];
    let light = [0x2a, 6, 1, 0, 9, 0, 9, 0x80];
    let unit = [
      &DELIMITER[..],
      &sized,
      &long_type,
      &light,
      &FRAME,
      &[0xff, 5],
    ]
    .concat();
    let mut expected = unit.clone();
    (expected[2], expected[8]) = (0x7e, 0x7a);
    assert_eq!(without_t35_metadata(&unit), expected);
    // Without a size
    assert_eq!(without_t35_metadata(&[0x28, 4, 0xb5]), &[0x78, 4, 0xb5][..]);

    let plain = [&DELIMITER[..], &light, &FRAME].concat();
    // Cut off, or without a type
    for unit in [&plain[..], &sized[..5], &[0x2a, 0], &[0x2a], &[]] {
      assert!(matches!(without_t35_metadata(unit), Cow::Borrowed(same) if same == unit));
    }
  }

  #[test]
  fn units_that_show_a_frame() {
    // show_existing_frame, a shown and a hidden inter frame, in an OBU_FRAME
    for (first, expected) in [(0x80, true), (0x30, true), (0x20, false)] {
      let unit = [0x12, 0, 0x32, 1, first];
      assert_eq!(shows_frame(&unit), expected, "{first:x}");
      let after_hidden = [&[0x32, 1, 0x20][..], &unit].concat();
      assert_eq!(shows_frame(&after_hidden), expected, "{first:x}");
    }
    assert!(!shows_frame(&[&DELIMITER[..], &HEADER].concat()));
    // A still picture, whose frame header starts with something else
    assert!(shows_frame(&[0x0a, 2, 0x18, 0, 0x32, 1, 0]));
  }

  #[test]
  fn records_say_what_they_were_made_from() {
    for bit_depth in [8, 10, 12] {
      for (monochrome, x, y, position) in [
        (false, true, true, 2),
        (true, true, true, 0),
        (false, true, false, 0),
        (false, false, false, 0),
      ] {
        let config = Av1Config {
          profile: 2,
          level: 13,
          high_tier: true,
          bit_depth,
          monochrome,
          subsampling_x: x,
          subsampling_y: y,
          chroma_sample_position: position,
        };
        assert_eq!(Av1Config::from_record(&config.to_record()), Some(config));
      }
    }
    assert_eq!(Av1Config::from_record(&[0x81, 0]), None);
    assert_eq!(Av1Config::from_record(&HEADER), None);
  }

  #[test]
  fn a_sequence_header_limits_the_size_of_its_frames() {
    let sizes = |data: &[&[u8]]| max_frame_sizes(&data.concat()).collect::<Vec<_>>();
    // reduced_still_picture_header, and 16 bits for each side
    let small = [0x0a, 8, 0x1f, 0xff, 0xc0, 0x3f, 0xc0, 0x3f, 0xe0, 0x54];
    let large = [0x0a, 7, 0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xc0];
    let short = [0x0a, 5, 0x1f, 0xff, 0xff, 0xff, 0xff];
    assert_eq!(
      sizes(&[&DELIMITER, &small, &large, &short]),
      [Some((256, 256)), Some((65536, 65536)), None]
    );
    assert!(sizes(&[&DELIMITER, &FRAME]).is_empty());
  }

  #[test]
  fn a_shown_key_frame_with_its_sequence_header_starts_a_sequence() {
    let sequence = |header: u8, frame: u8| {
      starts_sequence(&[&DELIMITER[..], &[0x0a, 1, header], &[0x32, 1, frame]].concat())
    };
    assert!(sequence(0, 0x10));
    // reduced_still_picture_header
    assert!(sequence(0x18, 0x00));
    // a key frame that is not shown, an inter frame, one that is shown again
    assert!(!sequence(0, 0x00));
    assert!(!sequence(0, 0x30));
    assert!(!sequence(0, 0x90));
    // no sequence header, one that comes too late, no frame
    assert!(!starts_sequence(&[0x32, 1, 0x10]));
    assert!(!starts_sequence(&[0x32, 1, 0x10, 0x0a, 1, 0]));
    assert!(!starts_sequence(
      &[&[0x32, 1, 0x30][..], &[0x0a, 1, 0, 0x32, 1, 0x10]].concat()
    ));
    assert!(!starts_sequence(&HEADER));
    assert!(!starts_sequence(&[]));
  }
}
