//! A stream whose description changes on the way, which an MP4 track can have. A WebCodecs decoder
//! knows only the first description, so its chunks have to bring what the later ones say.

use super::{av1, h264, hevc, nal};
use crate::ffi::AVCodecID;
use std::collections::HashSet;

/// The most bytes that the parameter sets may add to every key chunk. Streams have a few hundred.
const MAX_PARAMETER_SETS: usize = 0x1_0000;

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

/// A description that is in use after the first one, for a decoder that was configured with that.
pub struct LaterDescription {
  codec: AVCodecID,
  record: Vec<u8>,
  chunks: Chunks,
}

/// What the chunks need besides what they have
enum Chunks {
  /// Nothing, or nobody knows
  Fine,
  /// This sequence header in every key chunk
  Av1(Vec<u8>),
  /// These parameter sets in every key chunk, and other lengths of the NAL units
  Nals {
    parameter_sets: Vec<Vec<u8>>,
    from_length_size: u8,
    to_length_size: u8,
  },
}

impl LaterDescription {
  pub fn new(codec: AVCodecID, first: &[u8], current: &[u8]) -> Result<Self, String> {
    let parse = |record| Record::parse(codec, record);
    let chunks = if codec == AVCodecID::Av1 {
      Some(current)
        .filter(|record| av1::is_av1c(record))
        .and_then(|record| av1::sequence_header(av1::av1c_obus(record)))
        .map_or(Chunks::Fine, Chunks::Av1)
    } else if let (Some(first), Some(current)) = (parse(first), parse(current)) {
      let mut known = HashSet::new();
      let sets = current.parameter_sets.into_iter();
      let parameter_sets: Vec<_> = sets
        .filter(|set| !set.is_empty() && known.insert(*set))
        .map(<[u8]>::to_vec)
        .collect();
      let length_size = usize::from(first.length_size);
      let size: usize = parameter_sets
        .iter()
        .map(|set| length_size + set.len())
        .sum();
      if size > MAX_PARAMETER_SETS {
        return Err(format!(
          "The description of the video track changes to one with {size} bytes of parameter sets. Every key chunk would need them, so {MAX_PARAMETER_SETS} are the limit"
        ));
      }
      Chunks::Nals {
        parameter_sets,
        from_length_size: current.length_size,
        to_length_size: first.length_size,
      }
    } else {
      Chunks::Fine
    };
    Ok(Self {
      codec,
      record: with_length_size_of(codec, first, current),
      chunks,
    })
  }

  /// The description with the length size of the first one, which is what the chunks have.
  pub fn record(&self) -> &[u8] {
    &self.record
  }

  /// Bytes per length of a NAL unit in the chunks as they are in the file, if it is known
  pub fn length_size(&self) -> Option<u8> {
    match self.chunks {
      Chunks::Nals {
        from_length_size, ..
      } => Some(from_length_size),
      Chunks::Fine | Chunks::Av1(_) => None,
    }
  }

  /// The data of a chunk that is right by this description, for the decoder with the first one: a
  /// key chunk has the parameter sets in it, and the lengths of NAL units are as long as the
  /// decoder expects. `None` when the chunk is fine as it is.
  pub fn fit(&self, chunk: &[u8], is_key: bool) -> Result<Option<Vec<u8>>, String> {
    match &self.chunks {
      Chunks::Fine => Ok(None),
      Chunks::Av1(header) if is_key && av1::sequence_header(chunk).is_none() => {
        Ok(Some(av1::with_sequence_header(chunk, header)))
      }
      Chunks::Av1(_) => Ok(None),
      Chunks::Nals {
        parameter_sets,
        from_length_size,
        to_length_size,
      } => {
        // The decoder reports a chunk that is damaged
        let Some(nals) = nal::length_prefixed_nals(chunk, *from_length_size) else {
          return Ok(None);
        };
        let sets = parameter_sets.iter().filter(|_| is_key);
        let complete = self.with_parameter_sets(&nals, sets.map(Vec::as_slice));
        if complete.len() == nals.len() && from_length_size == to_length_size {
          return Ok(None);
        }
        match nal::to_length_prefixed(&complete, *to_length_size) {
          Some(data) => Ok(Some(data)),
          None => Err(format!(
            "The description of the video track changes, and a NAL unit after that is too long for the {to_length_size}-byte lengths of the first description"
          )),
        }
      }
    }
  }

  /// The NAL units of a chunk, and the ones of `sets` that it lacks.
  fn with_parameter_sets<'a>(
    &self,
    nals: &[&'a [u8]],
    sets: impl Iterator<Item = &'a [u8]>,
  ) -> Vec<&'a [u8]> {
    let present: HashSet<_> = nals.iter().copied().collect();
    let missing = sets.filter(|set| !present.contains(set));
    let is_delimiter = |nal: &&[u8]| match self.codec {
      AVCodecID::H264 => h264::nal_type(nal) == h264::NAL_AUD,
      _ => hevc::nal_type(nal) == hevc::NAL_AUD,
    };
    let (delimiter, picture) = nals.split_at(usize::from(nals.first().is_some_and(is_delimiter)));
    let picture = picture.iter().copied();
    delimiter
      .iter()
      .copied()
      .chain(missing)
      .chain(picture)
      .collect()
  }
}

/// The record `current` with the length size of `first`.
fn with_length_size_of(codec: AVCodecID, first: &[u8], current: &[u8]) -> Vec<u8> {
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

  fn fit(
    codec: AVCodecID,
    first: &[u8],
    current: &[u8],
    chunk: &[u8],
    is_key: bool,
  ) -> Result<Option<Vec<u8>>, String> {
    LaterDescription::new(codec, first, current)?.fit(chunk, is_key)
  }

  fn convert(first: u8, current: u8, nals: &[&[u8]], is_key: bool) -> Option<Vec<u8>> {
    let first = avcc(first, &[0x67, 1], &[0x68, 1]);
    let chunk = nal::to_length_prefixed(nals, current).unwrap();
    let current = avcc(current, SPS, PPS);
    fit(AVCodecID::H264, &first, &current, &chunk, is_key).unwrap()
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
    let result = fit(AVCodecID::H264, &first, &current, &chunk, false);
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
      let result = fit(AVCodecID::H264, first, current, chunk, true);
      assert_eq!(result, Ok(None));
    }
  }

  #[test]
  fn a_record_does_not_blow_up_every_key_chunk() {
    // 200 parameter sets that are all the same are one
    let mut record = vec![0u8; 23];
    record[..2].copy_from_slice(&[1, 1]);
    record[21..].copy_from_slice(&[3, 1]);
    record.extend([hevc::NAL_PPS, 0, 200]);
    record.extend([0, 3, 68, 1, 7].repeat(200));
    let chunk = [0, 0, 0, 3, 38, 1, 9];
    let expected = [&[0, 0, 0, 3, 68, 1, 7][..], &chunk].concat();
    let result = fit(AVCodecID::Hevc, &record, &record, &chunk, true);
    assert_eq!(result, Ok(Some(expected)));

    // Two of 40 000 bytes
    record.truncate(23);
    record.extend([hevc::NAL_PPS, 0, 2]);
    for last in [1, 2] {
      record.extend(40_000u16.to_be_bytes());
      record.extend([68, 1]);
      record.extend([last; 39_998]);
    }
    let error = fit(AVCodecID::Hevc, &record, &record, &chunk, true).unwrap_err();
    assert!(error.contains("80008 bytes of parameter sets"), "{error}");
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
    let result = fit(AVCodecID::Hevc, &record, &record, &chunk, true);
    let expected: [&[u8]; 4] = [&[64, 1, 7], &[66, 1, 7], &[68, 1, 7], picture];
    assert_eq!(result, Ok(nal::to_length_prefixed(&expected, 4)));
  }

  #[test]
  fn av1_gets_a_sequence_header() {
    let header = [0x0a, 2, 7, 7];
    let record = [&[0x81, 0, 0, 0][..], &header].concat();
    let convert =
      |chunk: &[u8], is_key| fit(AVCodecID::Av1, &record, &record, chunk, is_key).unwrap();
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
