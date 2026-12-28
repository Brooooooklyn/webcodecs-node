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

/// Write NAL units with the `framing`. `None` when one is too long for it.
pub fn join_nals(nals: &[&[u8]], framing: NalFraming) -> Option<Vec<u8>> {
  match framing {
    NalFraming::AnnexB => Some(to_annexb(nals)),
    NalFraming::LengthPrefixed(size) => to_length_prefixed(nals, size),
  }
}

/// Changes the framing of a chunk. One that has the right framing already is borrowed, as is one that
/// cannot be changed because it is damaged or too long for a length: the decoder reports that.
pub fn to_framing(data: &[u8], from: NalFraming, to: NalFraming) -> Cow<'_, [u8]> {
  if from == to {
    return Cow::Borrowed(data);
  }
  let nals = match from {
    NalFraming::AnnexB => Some(annexb_nals(data)).filter(|nals| !nals.is_empty()),
    NalFraming::LengthPrefixed(size) => length_prefixed_nals(data, size),
  };
  let rewritten = nals.and_then(|nals| join_nals(&nals, to));
  rewritten.map_or(Cow::Borrowed(data), Cow::Owned)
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
    let annexb4 = [0, 0, 0, 1, 0x65, 7, 8, 0, 0, 0, 1, 0x41, 9];
    let prefixed2 = [0, 3, 0x65, 7, 8, 0, 2, 0x41, 9];
    let prefixed4 = [0, 0, 0, 3, 0x65, 7, 8, 0, 0, 0, 2, 0x41, 9];
    let (start_codes, lengths) = (NalFraming::AnnexB, NalFraming::LengthPrefixed);
    for (data, from, to, expected) in [
      (&annexb[..], start_codes, lengths(2), &prefixed2[..]),
      (&annexb, start_codes, lengths(4), &prefixed4),
      (&prefixed4, lengths(4), start_codes, &annexb4),
    ] {
      assert_eq!(to_framing(data, from, to).into_owned(), expected);
    }

    // The right one already, damaged, without NAL units, and one that is too long for a 1-byte length
    let mut long = vec![0, 0, 1];
    long.resize(3 + 256, 0x41);
    for (data, from, to) in [
      (&annexb[..], start_codes, start_codes),
      (&prefixed4, lengths(4), lengths(4)),
      (&prefixed4[..12], lengths(4), start_codes),
      (&prefixed4, start_codes, lengths(4)),
      (&annexb[..4], start_codes, lengths(4)),
      (&long, start_codes, lengths(1)),
    ] {
      assert!(matches!(to_framing(data, from, to), Cow::Borrowed(same) if same == data));
    }
  }
}
