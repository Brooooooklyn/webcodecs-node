//! A stream whose description changes on the way, which an MP4 track can have. A WebCodecs decoder
//! knows only the first description, so its chunks have to bring what the later ones say.

use super::{av1, h264, hevc, nal};
use crate::ffi::AVCodecID;

/// What the avcC or hvcC record of a stream says about its chunks.
struct Record<'a> {
  length_size: u8,
  parameter_sets: Vec<&'a [u8]>,
}

impl<'a> Record<'a> {
  fn parse(codec: AVCodecID, record: &'a [u8]) -> Option<Self> {
    match codec {
      AVCodecID::H264 => h264::Avcc::parse(record).map(|avcc| Self {
        length_size: avcc.length_size,
        parameter_sets: [avcc.sps, avcc.pps].concat(),
      }),
      AVCodecID::Hevc => hevc::Hvcc::parse(record).map(|hvcc| {
        let mut parameter_sets: Vec<_> = hvcc.parameter_sets().collect();
        // The VPS, SPS and PPS have this order, and refer to the ones before
        parameter_sets.sort_by_key(|set| hevc::nal_type(set));
        Self {
          length_size: hvcc.length_size,
          parameter_sets,
        }
      }),
      _ => None,
    }
  }
}

/// The data of a chunk that is right by the description `current`, for a decoder that was
/// configured with `first`: a key chunk has the parameter sets of `current` in it, and the lengths
/// of NAL units are as long as `first` says. `None` when the chunk is fine as it is.
pub fn for_first_description(
  codec: AVCodecID,
  first: &[u8],
  current: &[u8],
  chunk: &[u8],
  is_key: bool,
) -> Result<Option<Vec<u8>>, String> {
  if codec == AVCodecID::Av1 {
    let header = av1::sequence_header(av1::av1c_obus(current));
    return Ok(
      header
        .filter(|_| is_key && av1::is_av1c(current) && av1::sequence_header(chunk).is_none())
        .map(|header| av1::with_sequence_header(chunk, &header)),
    );
  }
  let parse = |record| Record::parse(codec, record);
  let (Some(first), Some(current)) = (parse(first), parse(current)) else {
    return Ok(None);
  };
  // The decoder reports a chunk that is damaged
  let Some(nals) = nal::length_prefixed_nals(chunk, current.length_size) else {
    return Ok(None);
  };
  let missing = current
    .parameter_sets
    .into_iter()
    .filter(|set| is_key && !set.is_empty() && !nals.contains(set));
  let is_delimiter = |nal: &&[u8]| match codec {
    AVCodecID::H264 => h264::nal_type(nal) == h264::NAL_AUD,
    _ => hevc::nal_type(nal) == hevc::NAL_AUD,
  };
  let (delimiter, picture) = nals.split_at(usize::from(nals.first().is_some_and(is_delimiter)));
  let complete: Vec<_> = delimiter
    .iter()
    .copied()
    .chain(missing)
    .chain(picture.iter().copied())
    .collect();
  if complete.len() == nals.len() && first.length_size == current.length_size {
    return Ok(None);
  }
  match nal::to_length_prefixed(&complete, first.length_size) {
    Some(data) => Ok(Some(data)),
    None => Err(format!(
      "The description of the video track changes, and a NAL unit after that is too long for the {}-byte lengths of the first description",
      first.length_size
    )),
  }
}

/// The record `current` with the length size of `first`, as `for_first_description` makes chunks.
pub fn with_length_size_of(codec: AVCodecID, first: &[u8], current: &[u8]) -> Vec<u8> {
  // lengthSizeMinusOne is in the last two bits of
  let position = match codec {
    AVCodecID::H264 => 4,
    AVCodecID::Hevc => 21,
    _ => return current.to_vec(),
  };
  let mut record = current.to_vec();
  if let (Some(byte), Some(size)) = (record.get_mut(position), first.get(position)) {
    *byte = *byte & !3 | size & 3;
  }
  record
}

#[cfg(test)]
mod tests {
  use super::*;

  /// An avcC record with one SPS and one PPS.
  fn avcc(length_size: u8, sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut record = vec![
      1,
      66,
      0,
      30,
      0xfc | (length_size - 1),
      0xe1,
      0,
      sps.len() as u8,
    ];
    record.extend(sps);
    record.extend([1, 0, pps.len() as u8]);
    record.extend(pps);
    record
  }

  const SPS: &[u8] = &[0x67, 2];
  const PPS: &[u8] = &[0x68, 2];
  const IDR: &[u8] = &[0x65, 9, 9];
  const AUD: &[u8] = &[9, 0xf0];

  fn convert(first: u8, current: u8, nals: &[&[u8]], is_key: bool) -> Option<Vec<u8>> {
    let first = avcc(first, &[0x67, 1], &[0x68, 1]);
    let chunk = nal::to_length_prefixed(nals, current).unwrap();
    let current = avcc(current, SPS, PPS);
    for_first_description(AVCodecID::H264, &first, &current, &chunk, is_key).unwrap()
  }

  #[test]
  fn a_key_chunk_gets_the_parameter_sets_it_lacks() {
    let with_lengths = |nals: &[&[u8]], size| nal::to_length_prefixed(nals, size);
    let complete = [SPS, PPS, IDR];
    assert_eq!(convert(4, 4, &[IDR], true), with_lengths(&complete, 4));
    assert_eq!(
      convert(4, 4, &[AUD, IDR], true),
      with_lengths(&[AUD, SPS, PPS, IDR], 4)
    );
    assert_eq!(
      convert(4, 4, &[PPS, IDR], true),
      with_lengths(&[SPS, PPS, IDR], 4)
    );
    assert_eq!(convert(4, 4, &complete, true), None);
    assert_eq!(convert(4, 4, &[IDR], false), None);
  }

  #[test]
  fn lengths_are_as_long_as_the_decoder_expects() {
    assert_eq!(
      convert(2, 4, &[IDR], false),
      nal::to_length_prefixed(&[IDR], 2)
    );
    assert_eq!(
      convert(4, 1, &[IDR], true),
      nal::to_length_prefixed(&[SPS, PPS, IDR], 4)
    );
    let first = avcc(1, SPS, PPS);
    let current = avcc(4, SPS, PPS);
    let chunk = nal::to_length_prefixed(&[&[0x61; 256]], 4).unwrap();
    let result = for_first_description(AVCodecID::H264, &first, &current, &chunk, false);
    assert!(result.unwrap_err().contains("1-byte lengths"));
    assert_eq!(
      with_length_size_of(AVCodecID::H264, &first, &current),
      first
    );
  }

  #[test]
  fn damaged_data_stays_as_it_is() {
    let record = avcc(4, SPS, PPS);
    for (first, current, chunk) in [
      (&record[..], &record[..], &[0, 0, 0, 9, 1][..]),
      (&record[..8], &record[..], &[0, 0, 0, 1, 0x65][..]),
      (&record[..], &record[..8], &[0, 0, 0, 1, 0x65][..]),
      (&record[..], &record[..], &[][..]),
    ] {
      let result = for_first_description(AVCodecID::H264, first, current, chunk, true);
      assert_eq!(result, Ok(None));
    }
  }

  #[test]
  fn hevc_sets_go_in_their_order() {
    let mut record = vec![0u8; 23];
    record[0] = 1;
    record[1] = 1;
    record[21] = 3;
    record[22] = 3;
    for kind in [hevc::NAL_PPS, hevc::NAL_VPS, hevc::NAL_SPS] {
      record.extend([kind, 0, 1, 0, 3, kind << 1, 1, 7]);
    }
    let picture: &[u8] = &[19 << 1, 1, 9];
    let chunk = nal::to_length_prefixed(&[picture], 4).unwrap();
    let result = for_first_description(AVCodecID::Hevc, &record, &record, &chunk, true);
    let expected: [&[u8]; 4] = [&[64, 1, 7], &[66, 1, 7], &[68, 1, 7], picture];
    assert_eq!(result, Ok(nal::to_length_prefixed(&expected, 4)));
  }

  #[test]
  fn av1_gets_a_sequence_header() {
    let header = [0x0a, 2, 7, 7];
    let record = [&[0x81, 0, 0, 0][..], &header].concat();
    let convert = |chunk: &[u8], is_key| {
      for_first_description(AVCodecID::Av1, &record, &record, chunk, is_key).unwrap()
    };
    let frame = [0x32, 1, 0x10];
    let delimiter = [0x12, 0];
    assert_eq!(convert(&frame, true), Some([&header[..], &frame].concat()));
    assert_eq!(
      convert(&[&delimiter[..], &frame].concat(), true),
      Some([&delimiter[..], &header, &frame].concat())
    );
    assert_eq!(convert(&frame, false), None);
    assert_eq!(convert(&[&header[..], &frame].concat(), true), None);
  }
}
