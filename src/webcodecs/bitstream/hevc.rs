//! HEVC: the hvcC record, its parameter sets and what makes a key frame.

use super::bits::{BitReader, Bytes};
use super::h264::{length_size, push_units};
use super::nal::annexb_nals;

pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;

/// nal_unit_type of a NAL unit, which is not empty.
pub fn nal_type(nal: &[u8]) -> u8 {
  nal[0] >> 1 & 0x3f
}

pub fn is_parameter_set(nal: &[u8]) -> bool {
  (NAL_VPS..=NAL_PPS).contains(&nal_type(nal))
}

/// nuh_layer_id: 0 for the picture, above for its alpha plane, more views or a finer picture.
pub fn layer(nal: &[u8]) -> u8 {
  match nal {
    [first, second, ..] => (first & 1) << 5 | second >> 3,
    _ => 0,
  }
}

/// An HEVCDecoderConfigurationRecord (ISO/IEC 14496-15, 8.3.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hvcc<'a> {
  /// 1, 2 or 4 bytes.
  pub length_size: u8,
  /// NAL unit type and NAL units.
  pub arrays: Vec<(u8, Vec<&'a [u8]>)>,
  /// What follows the arrays, which should be nothing.
  pub trailing: &'a [u8],
}

const HEADER_LEN: usize = 23;

impl<'a> Hvcc<'a> {
  pub fn parse(record: &'a [u8]) -> Option<Self> {
    let mut bytes = Bytes(record);
    let header = bytes.take(HEADER_LEN)?;
    if !is_hvcc(record) || header[0] > 1 {
      return None;
    }
    let arrays = (0..header[22])
      .map(|_| {
        let nal_type = bytes.u8()? & 0x3f;
        let count = bytes.u16()?;
        let nals = (0..count).map(|_| bytes.u16_prefixed());
        Some((nal_type, nals.collect::<Option<_>>()?))
      })
      .collect::<Option<_>>()?;
    Some(Self {
      length_size: length_size(header[21])?,
      arrays,
      trailing: bytes.0,
    })
  }

  /// Every VPS, SPS and PPS that is not empty, in the order of the record.
  pub fn parameter_sets(&self) -> impl Iterator<Item = &'a [u8]> {
    let sets = self
      .arrays
      .iter()
      .filter(|(nal_type, _)| (NAL_VPS..=NAL_PPS).contains(nal_type));
    sets
      .flat_map(|(_, nals)| nals.iter().copied())
      .filter(|nal| !nal.is_empty())
  }
}

/// The parts of a sequence parameter set that the hvcC record repeats, and how far the stream
/// reorders its pictures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HevcSps {
  sub_layers_minus1: u8,
  id_nesting: bool,
  /// Profile, tier, compatibility and constraint flags, level
  profile_tier_level: [u8; 12],
  chroma_format_idc: u8,
  luma_depth_minus8: u8,
  chroma_depth_minus8: u8,
  /// Pictures that can precede a picture in decoding order and follow it in output order. `None`
  /// when the set ends early.
  pub reorder_depth: Option<u8>,
}

impl HevcSps {
  /// Parse an SPS NAL unit of the base layer (ITU-T H.265, 7.3.2.2.1).
  pub fn parse(nal: &[u8]) -> Option<Self> {
    let mut reader = BitReader::of_nal_payload(nal.get(2..)?, 4096);
    let _sps_video_parameter_set_id = reader.bits(4)?;
    let sub_layers_minus1 = reader.bits(3)? as u8;
    let id_nesting = reader.bit()?;
    let mut profile_tier_level = [0; 12];
    for byte in &mut profile_tier_level {
      *byte = reader.u8()?;
    }
    let sub_layer_flags: Vec<(bool, bool)> = (0..sub_layers_minus1)
      .map(|_| Some((reader.bit()?, reader.bit()?)))
      .collect::<Option<_>>()?;
    if sub_layers_minus1 > 0 {
      reader.skip(2 * (8 - usize::from(sub_layers_minus1)));
    }
    for (has_profile, has_level) in sub_layer_flags {
      reader.skip(88 * usize::from(has_profile) + 8 * usize::from(has_level));
    }
    let _sps_seq_parameter_set_id = reader.ue()?;
    let chroma_format_idc = u8::try_from(reader.ue()?).ok().filter(|&idc| idc <= 3)?;
    if chroma_format_idc == 3 {
      let _separate_colour_plane_flag = reader.bit()?;
    }
    let _width = reader.ue()?;
    let _height = reader.ue()?;
    if reader.bit()? {
      for _ in 0..4 {
        let _conformance_window = reader.ue()?;
      }
    }
    let mut depth_minus8 = || u8::try_from(reader.ue()?).ok().filter(|&bits| bits <= 8);
    Some(Self {
      sub_layers_minus1,
      id_nesting,
      profile_tier_level,
      chroma_format_idc,
      luma_depth_minus8: depth_minus8()?,
      chroma_depth_minus8: depth_minus8()?,
      reorder_depth: num_reorder_pics(&mut reader, sub_layers_minus1),
    })
  }
}

/// sps_max_num_reorder_pics of the highest sub-layer, which is the last in the list.
fn num_reorder_pics(reader: &mut BitReader, sub_layers_minus1: u8) -> Option<u8> {
  let _log2_max_pic_order_cnt_lsb_minus4 = reader.ue()?;
  let for_every_sub_layer = reader.bit()?;
  let mut last = 0;
  for _ in 0..if for_every_sub_layer {
    sub_layers_minus1 + 1
  } else {
    1
  } {
    let _max_dec_pic_buffering_minus1 = reader.ue()?;
    last = reader.ue()?;
    let _max_latency_increase_plus1 = reader.ue()?;
  }
  u8::try_from(last).ok().filter(|&pictures| pictures <= 16)
}

/// Whether extradata is a record rather than Annex B. Files older than the standard have records
/// of version 0, whose next byte (the profile) is not 0 as in a start code.
pub fn is_hvcc(extradata: &[u8]) -> bool {
  matches!(extradata, [first, second, third, _, ..] if *first != 0 || *second != 0 || *third > 1)
}

/// A record in the form of the final standard, which differs from version 0 in nothing else.
fn with_final_version(record: &[u8]) -> Vec<u8> {
  let mut record = record.to_vec();
  if record[0] == 0 {
    record[0] = 1;
  }
  record
}

/// The hvcC record for the extradata of an encoder or a container, or for a key frame that brings
/// its own parameter sets. Extradata that is a record already stays as it is.
pub fn hvcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  match extradata {
    Some(record) if is_hvcc(record) => Some(with_final_version(record)),
    Some(extradata) => hvcc_from_annexb(extradata, true),
    None => hvcc_from_annexb(key_frame, false),
  }
}

/// `complete` promises that the samples hold no parameter sets.
fn hvcc_from_annexb(data: &[u8], complete: bool) -> Option<Vec<u8>> {
  let nals = annexb_nals(data);
  let of_type = |wanted: u8| -> Vec<&[u8]> {
    let found = nals.iter().filter(|nal| nal_type(nal) == wanted);
    found.copied().collect()
  };
  let (vps, sps, pps) = (of_type(NAL_VPS), of_type(NAL_SPS), of_type(NAL_PPS));
  if pps.is_empty() {
    return None;
  }

  let format = HevcSps::parse(sps.iter().find(|nal| layer(nal) == 0)?)?;

  let mut record = vec![1];
  record.extend(format.profile_tier_level);
  // Spatial segmentation and parallelism are unknown, which is 0.
  record.extend([0xf0, 0, 0xfc]);
  record.push(0xfc | format.chroma_format_idc);
  // The fields hold 3 bits: a stream of 16 bits says so in its SPS only.
  record.push(0xf8 | format.luma_depth_minus8 & 7);
  record.push(0xf8 | format.chroma_depth_minus8 & 7);
  // Unknown average and constant frame rate; 4-byte lengths.
  record.extend([0, 0]);
  record.push((format.sub_layers_minus1 + 1) << 3 | u8::from(format.id_nesting) << 2 | 3);
  let arrays = [(NAL_VPS, vps), (NAL_SPS, sps), (NAL_PPS, pps)];
  let arrays = arrays.iter().filter(|(_, nals)| !nals.is_empty());
  record.push(arrays.clone().count() as u8);
  for (nal_type, nals) in arrays {
    record.push(u8::from(complete) << 7 | nal_type);
    record.extend(u16::try_from(nals.len()).ok()?.to_be_bytes());
    push_units(&mut record, nals)?;
  }
  Some(record)
}

/// RASL_N and RASL_R: a picture that is shown before the random access point it comes after, and can
/// refer to some before that. A decoder that starts there leaves it out.
pub(super) fn is_rasl(nal: &[u8]) -> bool {
  matches!(nal_type(nal), 8 | 9)
}

/// The first picture is an IRAP picture (ITU-T H.265, table 7-1: types 16 to 23).
pub(super) fn is_key_frame(nals: &[&[u8]]) -> Option<bool> {
  let mut types = nals.iter().map(|nal| nal_type(nal));
  let picture = types.find(|kind| *kind < 32)?;
  Some((16..=23).contains(&picture))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn record() -> Vec<u8> {
    let mut record = vec![0u8; HEADER_LEN];
    (record[0], record[1]) = (1, 1);
    record[21] = 0x0d; // 2-byte lengths
    record[22] = 2;
    record.extend_from_slice(&[0xa0, 0, 1, 0, 2, 0x40, 1]); // VPS
    record.extend_from_slice(&[0xa1, 0, 1, 0, 3, 0x42, 1, 9]); // SPS
    record
  }

  #[test]
  fn parameter_sets_of_a_record() {
    let mut record = record();
    let hvcc = Hvcc::parse(&record).unwrap();
    assert_eq!(hvcc.length_size, 2);
    let sets: Vec<_> = hvcc.parameter_sets().collect();
    assert_eq!(sets, [&[0x40, 1][..], &[0x42, 1, 9]]);

    // The version of old files
    record[0] = 0;
    assert_eq!(Hvcc::parse(&record).unwrap().length_size, 2);
    let converted = super::hvcc(Some(&record), &[]).unwrap();
    assert_eq!((converted[0], &converted[1..]), (1, &record[1..]));
    record[0] = 2;
    assert_eq!(Hvcc::parse(&record), None);
  }

  #[test]
  fn broken_records() {
    let record = record();
    for length in 0..record.len() {
      assert_eq!(Hvcc::parse(&record[..length]), None, "{length} bytes");
    }
    // Lengths of 3 bytes do not exist.
    let mut three = record;
    three[21] = 2;
    assert_eq!(Hvcc::parse(&three), None);
    let mut start_code = [0; 40];
    start_code[3] = 1;
    assert_eq!(Hvcc::parse(&start_code), None);
  }

  #[test]
  fn layers() {
    assert_eq!(layer(&[0x42, 0x01]), 0);
    assert_eq!(layer(&[0x42, 0x09]), 1);
    assert_eq!(layer(&[0x43, 0x01]), 32);
    assert!(is_parameter_set(&[0x44, 1]));
    assert!(!is_parameter_set(&[0x46, 1]));
  }
}
