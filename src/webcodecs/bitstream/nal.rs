//! NAL units of H.264 and HEVC, and the two ways to separate them.

use std::borrow::Cow;

/// How the chunks of an H.264 or HEVC stream separate their NAL units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalFraming {
  /// Start codes. A stream without a `description` (Annex B, or avc3 and hev1).
  AnnexB,
  /// A big-endian length of this many bytes (1, 2 or 4), from the avcC or hvcC description.
  LengthPrefixed(u8),
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

pub fn has_start_code(data: &[u8]) -> bool {
  data.starts_with(&START_CODE[1..]) || data.starts_with(&START_CODE)
}

/// The NAL units of an Annex B byte stream, without start codes and the zeros before them.
pub fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
  let mut starts = Vec::new();
  let mut position = 0;
  while let Some(code) = data.get(position..position + 3) {
    if code == [0, 0, 1] {
      starts.push(position + 3);
    }
    // Only a zero in the last place can be part of a start code further on.
    position += if code[2] == 0 { 1 } else { 3 };
  }
  let ends = starts.iter().skip(1).map(|next| next - 3);
  let ends = ends.chain([data.len()]);
  let nals = starts.iter().zip(ends).map(|(&start, end)| {
    let mut nal = &data[start..end];
    // trailing_zero_8bits and the first byte of a 4-byte start code. A NAL unit never ends in 0.
    while let [rest @ .., 0] = nal {
      nal = rest;
    }
    nal
  });
  nals.filter(|nal| !nal.is_empty()).collect()
}

/// The NAL unit behind a length of `length_size` bytes, and the rest of `data`.
fn split_length_prefixed(data: &[u8], length_size: usize) -> Option<(&[u8], &[u8])> {
  let (length, tail) = data.split_at_checked(length_size)?;
  let length = length
    .iter()
    .fold(0usize, |length, byte| length << 8 | usize::from(*byte));
  tail.split_at_checked(length)
}

/// The NAL units behind lengths up to the first length that is wrong, and what is left from there.
fn leading_nals(data: &[u8], length_size: u8) -> (Vec<&[u8]>, &[u8]) {
  let mut nals = Vec::new();
  let mut rest = data;
  while let Some((nal, tail)) = split_length_prefixed(rest, length_size.into()) {
    if !nal.is_empty() {
      nals.push(nal);
    }
    rest = tail;
  }
  (nals, rest)
}

/// The NAL units of a length-prefixed access unit, or `None` when the lengths do not add up to
/// exactly `data`.
pub fn length_prefixed_nals(data: &[u8], length_size: u8) -> Option<Vec<&[u8]>> {
  let (nals, rest) = leading_nals(data, length_size);
  (rest.is_empty() && !nals.is_empty()).then_some(nals)
}

/// The NAL units of a chunk that has the `framing`. Those before damage to the framing count.
pub fn nals(data: &[u8], framing: NalFraming) -> Vec<&[u8]> {
  match framing {
    NalFraming::AnnexB => annexb_nals(data),
    NalFraming::LengthPrefixed(size) => leading_nals(data, size).0,
  }
}

/// Write NAL units with start codes.
pub fn to_annexb(nals: &[&[u8]]) -> Vec<u8> {
  let size = nals.iter().map(|nal| nal.len() + START_CODE.len()).sum();
  let mut data = Vec::with_capacity(size);
  for nal in nals {
    data.extend_from_slice(&START_CODE);
    data.extend_from_slice(nal);
  }
  data
}

/// Write NAL units behind lengths of `length_size` bytes. `None` when one is too long for that.
pub fn to_length_prefixed(nals: &[&[u8]], length_size: u8) -> Option<Vec<u8>> {
  let length_size = usize::from(length_size);
  let size = nals.iter().map(|nal| nal.len() + length_size).sum();
  let mut data = Vec::with_capacity(size);
  for nal in nals {
    let length = (nal.len() as u64).to_be_bytes();
    let (high, low) = length.split_at(length.len() - length_size);
    if high.iter().any(|byte| *byte != 0) {
      return None;
    }
    data.extend_from_slice(low);
    data.extend_from_slice(nal);
  }
  Some(data)
}

/// Gives a chunk the framing its decoder was opened with. A chunk that already has it is
/// borrowed; only a stream whose chunks do not match its description is rewritten.
pub fn to_framing(data: &[u8], framing: NalFraming) -> Cow<'_, [u8]> {
  let rewritten = match framing {
    // A length of 256 to 511 looks like a start code of 3 bytes, but then lengths that add up
    // to the chunk are no accident.
    NalFraming::AnnexB if data.starts_with(&START_CODE) => None,
    NalFraming::AnnexB => length_prefixed_nals(data, 4).map(|nals| to_annexb(&nals)),
    NalFraming::LengthPrefixed(size) => {
      if !has_start_code(data) || length_prefixed_nals(data, size).is_some() {
        None
      } else {
        // One too long for the prefix: let the decoder reject the chunk as it is.
        to_length_prefixed(&annexb_nals(data), size)
      }
    }
  };
  rewritten.map_or(Cow::Borrowed(data), Cow::Owned)
}

/// Whether a chunk has a NAL unit a decoder looks at. One whose header starts with a 1 is damaged,
/// and skipped (forbidden_zero_bit in H.264 7.4.1 and H.265 7.4.2.2). Lengths that do not add up
/// are left to the decoder, which reports them.
pub fn has_valid_nal(data: &[u8], framing: NalFraming) -> bool {
  match framing {
    NalFraming::AnnexB => data
      .windows(4)
      .any(|bytes| bytes[..3] == [0, 0, 1] && bytes[3] & 0x80 == 0),
    NalFraming::LengthPrefixed(size) => {
      length_prefixed_nals(data, size).is_none_or(|nals| nals.iter().any(|nal| nal[0] & 0x80 == 0))
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn start_codes_separate_nal_units() {
    let stream = [
      0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 0, 0, 3, 0, 0, 0, 0, 1, 0x65, 2, 3, 0, 0,
    ];
    let nals: [&[u8]; 3] = [&[0x67, 1], &[0x68, 0, 0, 3], &[0x65, 2, 3]];
    assert_eq!(annexb_nals(&stream), nals);
    let prefixed = to_length_prefixed(&nals, 4).unwrap();
    assert_eq!(
      prefixed,
      [
        0, 0, 0, 2, 0x67, 1, 0, 0, 0, 4, 0x68, 0, 0, 3, 0, 0, 0, 3, 0x65, 2, 3
      ]
    );
    assert_eq!(length_prefixed_nals(&prefixed, 4).unwrap(), nals);
    // Damage after the second one
    let damaged = [&prefixed[..14], &[0, 0, 0, 9, 1]].concat();
    assert_eq!(length_prefixed_nals(&damaged, 4), None);
    let framing = NalFraming::LengthPrefixed(4);
    assert_eq!(super::nals(&damaged, framing), nals[..2]);
    assert_eq!(annexb_nals(&to_annexb(&nals)), nals);
    assert!(annexb_nals(&[]).is_empty());
    assert!(annexb_nals(&[0, 0, 1]).is_empty());
  }

  #[test]
  fn chunks_get_the_framing_of_their_decoder() {
    let annexb = [0, 0, 0, 1, 0x65, 7, 8, 0, 0, 1, 0x41, 9];
    let prefixed2 = [0, 3, 0x65, 7, 8, 0, 2, 0x41, 9];
    let prefixed4 = [0, 0, 0, 3, 0x65, 7, 8, 0, 0, 0, 2, 0x41, 9];
    let framed = |data: &[u8], framing| to_framing(data, framing).into_owned();

    for (data, framing) in [
      (&annexb[..], NalFraming::AnnexB),
      (&prefixed2[..], NalFraming::LengthPrefixed(2)),
      (&prefixed4[..], NalFraming::LengthPrefixed(4)),
    ] {
      assert!(matches!(to_framing(data, framing), Cow::Borrowed(same) if same == data));
    }
    assert_eq!(
      framed(&annexb, NalFraming::LengthPrefixed(2)),
      &prefixed2[..]
    );
    assert_eq!(
      framed(&annexb, NalFraming::LengthPrefixed(4)),
      &prefixed4[..]
    );
    let nals: [&[u8]; 2] = [&[0x65, 7, 8], &[0x41, 9]];
    assert_eq!(
      annexb_nals(&framed(&prefixed4, NalFraming::AnnexB)),
      nals,
      "4-byte lengths without a description"
    );

    // A length that reads as a start code: 256 to 511 bytes
    let mut looks_like_annexb = vec![0, 0, 1, 2];
    looks_like_annexb.resize(4 + 0x102, 0x41);
    assert!(matches!(
      to_framing(&looks_like_annexb, NalFraming::LengthPrefixed(4)),
      Cow::Borrowed(_)
    ));
    assert_eq!(
      annexb_nals(&framed(&looks_like_annexb, NalFraming::AnnexB)),
      [&looks_like_annexb[4..]]
    );
    // A NAL unit too long for a 1-byte length stays as it is.
    let mut long = vec![0, 0, 1];
    long.resize(3 + 256, 0x41);
    assert_eq!(framed(&long, NalFraming::LengthPrefixed(1)), long);
  }

  #[test]
  fn damaged_nal_units_are_no_nal_units() {
    let annexb = |data: &[u8]| has_valid_nal(data, NalFraming::AnnexB);
    assert!(annexb(&[0, 0, 0, 1, 0x26, 1]));
    assert!(annexb(&[0, 0, 1, 0xa6, 1, 0, 0, 1, 0x26, 1]));
    assert!(!annexb(&[0, 0, 1, 0xa6, 1]));
    assert!(!annexb(&[0, 0, 1]));
    assert!(!annexb(&[]));
    let prefixed = |data: &[u8]| has_valid_nal(data, NalFraming::LengthPrefixed(4));
    assert!(prefixed(&[0, 0, 0, 2, 0x26, 1]));
    assert!(!prefixed(&[0, 0, 0, 2, 0xa6, 1]));
    assert!(prefixed(&[0, 0, 0, 9, 0xa6, 1]), "the decoder reports it");
  }
}
