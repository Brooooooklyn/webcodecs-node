//! VP8 and VP9 frames.

use super::bits::BitReader;

/// RFC 6386, 9.1: bit 0 of the frame tag is 0 for a key frame, whose tag has a start code after it.
pub(super) fn is_vp8_key_frame(data: &[u8]) -> bool {
  data.len() >= 10 && data[0] & 1 == 0 && data[3..6] == [0x9d, 0x01, 0x2a]
}

/// The size in a key frame. The two bits above each side are the scaling.
pub(super) fn vp8_size(data: &[u8]) -> Option<(u32, u32)> {
  let side = |at: usize| u32::from(u16::from_le_bytes([data[at], data[at + 1]]) & 0x3fff);
  is_vp8_key_frame(data).then(|| (side(6), side(8)))
}

/// Bit 4 of the frame tag is show_frame.
pub(super) fn vp8_display_count(data: &[u8]) -> u32 {
  u32::from(data.first().is_none_or(|tag| tag & 0x10 != 0))
}

pub(super) fn is_vp9_key_frame(data: &[u8]) -> bool {
  let first = match vp9_superframe(data) {
    Some(frames) => frames[0],
    None => data,
  };
  Vp9Header::parse(first).is_some_and(|header| !header.show_existing && header.key)
}

/// The size in a key frame (VP9 specification, 6.2, 6.2.2 and 6.2.3)
pub(super) fn vp9_size(data: &[u8]) -> Option<(u32, u32)> {
  const SRGB: u32 = 7;
  if !is_vp9_key_frame(data) {
    return None;
  }
  // The first frame of a superframe is at the start
  let mut reader = BitReader::new(data);
  let _frame_marker = reader.bits(2)?;
  let profile = u32::from(reader.bit()?) | u32::from(reader.bit()?) << 1;
  // The bit after the profile, show_existing_frame, frame_type, show_frame, error_resilient_mode
  // and the sync code
  reader.skip(usize::from(profile == 3) + 4 + 24);
  // ten_or_twelve_bit
  reader.skip(usize::from(profile >= 2));
  let has_subsampling = profile & 1 == 1;
  if reader.bits(3)? != SRGB {
    // The range, then subsampling_x, subsampling_y and a reserved bit
    reader.skip(1 + 3 * usize::from(has_subsampling));
  } else {
    reader.skip(usize::from(has_subsampling));
  }
  Some((reader.bits(16)? + 1, reader.bits(16)? + 1))
}

/// The start of a VP9 uncompressed header (VP9 specification, 6.2).
struct Vp9Header {
  show_existing: bool,
  key: bool,
  show_frame: bool,
}

impl Vp9Header {
  /// `None` for a malformed or short header.
  fn parse(data: &[u8]) -> Option<Self> {
    let bit = |i: usize| -> Option<bool> { Some(data.get(i / 8)? & (0x80 >> (i % 8)) != 0) };
    if !bit(0)? || bit(1)? {
      return None; // frame marker must be 0b10
    }
    let profile = u8::from(bit(2)?) | u8::from(bit(3)?) << 1;
    let position = 4 + usize::from(profile == 3);
    if bit(position)? {
      // Shows a stored reference again: a display event of its own.
      return Some(Self {
        show_existing: true,
        key: false,
        show_frame: true,
      });
    }
    Some(Self {
      show_existing: false,
      key: !bit(position + 1)?,
      show_frame: bit(position + 2)?,
    })
  }
}

/// The frames of a VP9 superframe, per the vp9_superframe_split layout: the packet ends with
/// [marker][LE frame sizes][marker]; the marker holds 0b110 in bits 7-5, (length_size-1) in bits
/// 4-3 and (nb_frames-1) in bits 2-0. `None` when the packet is not a well-formed superframe.
fn vp9_superframe(data: &[u8]) -> Option<Vec<&[u8]>> {
  let &marker = data.last()?;
  if marker & 0xe0 != 0xc0 {
    return None;
  }
  let length_size = 1 + (usize::from(marker) >> 3 & 0x3);
  let nb_frames = 1 + (usize::from(marker) & 0x7);
  let index_size = 2 + nb_frames * length_size;
  let (mut rest, index) = data.split_at_checked(data.len().checked_sub(index_size)?)?;
  if index[0] != marker {
    return None;
  }
  let sizes = index[1..index_size - 1].chunks(length_size);
  sizes
    .map(|size| {
      let size = size
        .iter()
        .rev()
        .fold(0usize, |size, byte| size << 8 | usize::from(*byte));
      let (frame, tail) = rest.split_at_checked(size)?;
      rest = tail;
      (!frame.is_empty()).then_some(frame)
    })
    .collect()
}

/// Frames a VP9 chunk displays. One whose frames are all invisible (show_frame=0) displays none:
/// they are stored as references and only shown by a later show_existing_frame packet. A
/// superframe displays one per visible frame (vp9_superframe_split makes one packet of each, all
/// with the chunk's opaque tag).
pub(super) fn vp9_display_count(data: &[u8]) -> u32 {
  let is_display = |frame: &[u8]| Vp9Header::parse(frame).is_none_or(|header| header.show_frame);
  match vp9_superframe(data) {
    Some(frames) => frames.iter().filter(|frame| is_display(frame)).count() as u32,
    None => u32::from(is_display(data)),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn vp8_display_events() {
    assert_eq!(vp8_display_count(&[0x10, 0, 0]), 1);
    assert_eq!(vp8_display_count(&[0x01, 0, 0]), 0);
    assert_eq!(vp8_display_count(&[]), 1);
  }

  #[test]
  fn sizes() {
    let key = |size: &[u8]| [&[0x10, 0, 0, 0x9d, 0x01, 0x2a], size].concat();
    // 320x240, the second time with scaling bits
    assert_eq!(vp8_size(&key(&[0x40, 1, 0xf0, 0])), Some((320, 240)));
    assert_eq!(vp8_size(&key(&[0x40, 0x41, 0xf0, 0x80])), Some((320, 240)));
    assert_eq!(vp8_size(&key(&[0x40, 1, 0xf0])), None);

    // The start of a header, then a size of 320x240 and the end of the header
    let header = |start: &[(u32, u32)]| {
      let size = [(319, 16), (239, 16), (0, 8)];
      let start = [(2, 2)].iter().chain(start).chain(&size);
      let mut bits: Vec<bool> = Vec::new();
      for &(value, count) in start {
        bits.extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
      }
      let byte = |bits: &[bool; 8]| bits.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit));
      bits
        .as_chunks::<8>()
        .0
        .iter()
        .map(byte)
        .collect::<Vec<u8>>()
    };
    const SYNC: (u32, u32) = (0x49_83_42, 24);
    for start in [
      // Profile 0, a shown key frame, BT.709 and its range
      &[(0, 2), (0b0010, 4), SYNC, (2, 3), (0, 1)][..],
      // Profile 1, 4:4:4
      &[(0b10, 2), (0b0010, 4), SYNC, (2, 3), (0, 1), (0, 3)],
      // Profile 1, RGB
      &[(0b10, 2), (0b0010, 4), SYNC, (7, 3), (0, 1)],
      // Profile 2, 10 bits
      &[(0b01, 2), (0b0010, 4), SYNC, (0, 1), (2, 3), (0, 1)],
      // Profile 3, 12 bits, 4:2:2
      &[
        (0b11, 2),
        (0, 1),
        (0b0010, 4),
        SYNC,
        (1, 1),
        (2, 3),
        (0, 1),
        (0b100, 3),
      ],
    ] {
      let frame = header(start);
      assert_eq!(vp9_size(&frame), Some((320, 240)), "{start:?}");
      for length in 0..frame.len() - 2 {
        assert_eq!(vp9_size(&frame[..length]), None);
      }
    }
    // Not a key frame
    assert_eq!(vp9_size(&header(&[(0, 2), (0b0110, 4), SYNC])), None);
  }

  #[test]
  fn vp9_display_events() {
    let count = vp9_display_count;
    let (shown, hidden, again) = (0b1000_0010, 0b1000_0000, 0b1000_1000);
    assert_eq!(count(&[shown, 0]), 1);
    assert_eq!(count(&[hidden, 0]), 0);
    assert_eq!(count(&[again]), 1);
    // Superframes of two frames with 1-byte sizes: marker, sizes, marker
    assert_eq!(count(&[hidden, 0, shown, 0, 0xc1, 2, 2, 0xc1]), 1);
    assert_eq!(count(&[shown, 0, shown, 0, 0xc1, 2, 2, 0xc1]), 2);
    assert_eq!(count(&[hidden, 0, hidden, 0, 0xc1, 2, 2, 0xc1]), 0);
    // An index whose sizes do not fit is no index.
    assert_eq!(count(&[shown, 0, shown, 0, 0xc1, 2, 9, 0xc1]), 1);
    // Sizes are little-endian.
    let mut two_bytes = vec![0; 0x101];
    two_bytes[0] = shown;
    two_bytes.extend([shown, 0, 0xc9, 1, 1, 2, 0, 0xc9]);
    assert_eq!(vp9_superframe(&two_bytes).unwrap()[1], [shown, 0]);
  }
}
