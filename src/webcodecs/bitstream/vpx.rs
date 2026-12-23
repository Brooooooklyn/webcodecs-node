//! VP8 and VP9 frames.

/// RFC 6386, 9.1: bit 0 of the frame tag is 0 for a key frame, whose tag has a start code after it.
pub(super) fn is_vp8_key_frame(data: &[u8]) -> bool {
  data.len() >= 10 && data[0] & 1 == 0 && data[3..6] == [0x9d, 0x01, 0x2a]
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
