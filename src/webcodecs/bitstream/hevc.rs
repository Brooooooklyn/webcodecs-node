//! HEVC: the hvcC record, its parameter sets and what makes a key frame.

use std::ops::RangeInclusive;

use super::bits::{BitReader, Bytes, unescape};
use super::h264::{length_size, push_units};
use super::nal::annexb_nals;
use crate::ffi::avutil::is_patched_ffmpeg;

pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;
const NAL_FILLER: u8 = 38;
const NAL_PREFIX_SEI: u8 = 39;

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

/// Whether this is a sequence parameter set of the pictures, not of their alpha plane or the like.
pub fn is_base_sps(nal: &[u8]) -> bool {
  nal_type(nal) == NAL_SPS && layer(nal) == 0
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
  /// Coded size in pixels (before cropping)
  pub size: (u32, u32),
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
    let size = (reader.ue()?, reader.ue()?);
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
      size,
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

/// A NAL unit with a slice segment (ITU-T H.265, table 7-1).
pub(super) fn is_slice(nal: &[u8]) -> bool {
  nal_type(nal) < NAL_VPS
}

/// forbidden_zero_bit is 0 and nuh_temporal_id_plus1 is not (ITU-T H.265, 7.4.2.2).
fn has_valid_header(nal: &[u8]) -> bool {
  matches!(nal, [first, second, ..] if first & 0x80 == 0 && second & 7 != 0)
}

/// Knows which chunks give no frame although nothing is wrong.
#[derive(Debug, Default)]
pub struct LeftOut {
  /// Decoding started at the last random access point. RASL pictures come after it, are shown before
  /// it and can refer to some before it, so they are left out then (ITU-T H.265, NoRaslOutputFlag).
  rasl: bool,
  /// The last chunk ends the sequence.
  ended: bool,
}

impl LeftOut {
  /// Whether the decoder may give no frame for the next chunk. `first`: it decoded none before.
  pub fn includes(&mut self, nals: &[&[u8]], first: bool) -> bool {
    const RASL: RangeInclusive<u8> = 8..=9;
    const CRA: u8 = 21;
    const END: RangeInclusive<u8> = 36..=37;

    let ends = nals.iter().any(|nal| END.contains(&nal_type(nal)));
    let ended = std::mem::replace(&mut self.ended, ends);
    // The types in between are reserved.
    let is_picture = |kind: &u8| matches!(kind, 0..=9 | 16..=CRA);
    match nals.iter().map(|nal| nal_type(nal)).find(is_picture) {
      Some(kind) if RASL.contains(&kind) => self.rasl,
      Some(kind) => {
        if kind >= 16 {
          self.rasl = kind != CRA || first || ended || ends;
        }
        false
      }
      // A damaged NAL unit could have been a picture.
      None => !nals.is_empty() && nals.iter().all(|nal| has_valid_header(nal)),
    }
  }
}

/// The first picture is an IRAP picture (types 16 to 23).
pub(super) fn is_key_frame(nals: &[&[u8]]) -> bool {
  let slice = nals.iter().find(|nal| is_slice(nal));
  slice.is_some_and(|nal| (16..=23).contains(&nal_type(nal)))
}

/// Whether the chunk has more than one picture, of which a decoder leaves out all but the first.
pub(super) fn has_several_frames(nals: &[&[u8]]) -> bool {
  // first_slice_segment_in_pic_flag
  let starts_picture = |nal: &&&[u8]| nal.get(2).is_some_and(|byte| byte & 0x80 != 0);
  let slices = nals.iter().filter(|nal| is_slice(nal) && layer(nal) == 0);
  slices.filter(starts_picture).count() > 1
}

/// The chunk with filler data in place of HDR10+ messages that FFmpeg cannot take, or `None` when it
/// has none. Whatever else is in the same NAL unit goes with them.
///
/// Some phones pad every such message to 1024 bytes. FFmpeg 9.0.2 has an error for these that costs the
/// picture, and WebCodecs shows nothing of the message.
pub fn without_long_hdr10_plus(data: &[u8], nals: &[&[u8]]) -> Option<Vec<u8>> {
  let mut changed = None;
  for nal in nals.iter().filter(|nal| has_long_hdr10_plus(nal)) {
    let start = data.subslice_range(nal)?.start;
    let data = changed.get_or_insert_with(|| data.to_vec());
    data[start] = data[start] & 0x81 | NAL_FILLER << 1;
  }
  changed
}

fn has_long_hdr10_plus(nal: &[u8]) -> bool {
  /// user_data_registered_itu_t_t35
  const REGISTERED_USER_DATA: usize = 4;
  /// The country, its provider, the provider's code and the application (SMPTE ST 2094-40)
  const HDR10_PLUS: [u8; 6] = [0xb5, 0, 0x3c, 0, 1, 4];
  /// FFmpeg's AV_HDR_PLUS_MAX_PAYLOAD_SIZE
  const MAX_SIZE: usize = 907;
  // Hardly a chunk gets further
  if nal_type(nal) != NAL_PREFIX_SEI || nal.len() <= MAX_SIZE {
    return false;
  }
  let messages = unescape(&nal[2..]);
  let mut bytes = Bytes(&messages);
  std::iter::from_fn(|| sei_message(&mut bytes)).any(|(kind, payload)| {
    kind == REGISTERED_USER_DATA
      && payload
        .strip_prefix(&HDR10_PLUS)
        .is_some_and(|metadata| metadata.len() > MAX_SIZE)
  })
}

/// The type and payload of an SEI message (ITU-T H.265, 7.3.5).
fn sei_message<'a>(bytes: &mut Bytes<'a>) -> Option<(usize, &'a [u8])> {
  // The sum of all bytes up to the first that is not 255
  let mut number = || {
    let mut sum = 0;
    loop {
      let byte = bytes.u8()?;
      sum += usize::from(byte);
      if byte != 255 {
        return Some(sum);
      }
    }
  };
  let (kind, size) = (number()?, number()?);
  Some((kind, bytes.take(size)?))
}

/// Fails when a picture parameter set lets pictures refer to themselves, or may do so.
///
/// This is a tool of screen content coding, which FFmpeg's decoder does not have. Without our patches
/// it takes the set when the profile says something else, and then a frame thread that waits for its
/// own picture waits for ever. With them it ignores what the profile does not have, as the standard
/// asks for.
pub fn check_picture_parameter_sets(nals: &[&[u8]]) -> Result<(), &'static str> {
  if is_patched_ffmpeg() {
    return Ok(());
  }
  refuse_current_picture_reference(nals)
}

fn refuse_current_picture_reference(nals: &[&[u8]]) -> Result<(), &'static str> {
  // FFmpeg also goes by a start code within a NAL unit that has a length.
  let units = nals
    .iter()
    .flat_map(|nal| [*nal].into_iter().chain(annexb_nals(nal)));
  for pps in units.filter(|nal| nal_type(nal) == NAL_PPS) {
    match may_refer_to_current_picture(pps) {
      Some(false) => {}
      Some(true) => return Err("HEVC screen content coding is not supported"),
      None => return Err("An HEVC picture parameter set is damaged"),
    }
  }
  Ok(())
}

/// pps_curr_pic_ref_enabled_flag of a PPS NAL unit (7.3.2.3.1), or whether it is hidden behind other
/// extensions.
fn may_refer_to_current_picture(nal: &[u8]) -> Option<bool> {
  let mut reader = BitReader::of_nal_payload(nal.get(2..)?, 4096);
  let r = &mut reader;
  // Of longer codes FFmpeg reads another number of bits. No value is that large.
  let ue = |r: &mut BitReader| r.ue().filter(|&value| value < 1 << 16);
  let _pps_pic_parameter_set_id = ue(r)?;
  let _pps_seq_parameter_set_id = ue(r)?;
  // Dependent slice segments, output flag, extra slice header bits, sign data hiding, CABAC init
  r.skip(7);
  let _num_ref_idx_l0_default_active_minus1 = ue(r)?;
  let _num_ref_idx_l1_default_active_minus1 = ue(r)?;
  let _init_qp_minus26 = ue(r)?;
  // Constrained intra prediction, transform skip
  r.skip(2);
  let cu_qp_delta_enabled = r.bit()?;
  if cu_qp_delta_enabled {
    let _diff_cu_qp_delta_depth = ue(r)?;
  }
  let _pps_cb_qp_offset = ue(r)?;
  let _pps_cr_qp_offset = ue(r)?;
  // Slice chroma QP offsets, weighted prediction (2), transquant bypass
  r.skip(4);
  let tiles_enabled = r.bit()?;
  let _entropy_coding_sync_enabled_flag = r.bit()?;
  if tiles_enabled {
    let (columns_minus1, rows_minus1) = (ue(r)?, ue(r)?);
    let uniform_spacing = r.bit()?;
    if !uniform_spacing {
      for _ in 0..columns_minus1 + rows_minus1 {
        let _size_minus1 = ue(r)?;
      }
    }
    let _loop_filter_across_tiles_enabled_flag = r.bit()?;
  }
  let _pps_loop_filter_across_slices_enabled_flag = r.bit()?;
  let deblocking_filter_control = r.bit()?;
  if deblocking_filter_control {
    let _deblocking_filter_override_enabled_flag = r.bit()?;
    let deblocking_filter_disabled = r.bit()?;
    if !deblocking_filter_disabled {
      let _offsets = (ue(r)?, ue(r)?);
    }
  }
  let has_scaling_list = r.bit()?;
  if has_scaling_list {
    skip_scaling_list(r, ue)?;
  }
  let _lists_modification_present_flag = r.bit()?;
  let _log2_parallel_merge_level_minus2 = ue(r)?;
  let _slice_segment_header_extension_present_flag = r.bit()?;
  let has_extensions = r.bit()?;
  if !has_extensions {
    return Some(false);
  }
  let (range, multilayer, three_d) = (r.bit()?, r.bit()?, r.bit()?);
  let screen_content = r.bit()?;
  let _pps_extension_4bits = r.bits(4)?;
  if !screen_content || range || multilayer || three_d {
    return Some(screen_content);
  }
  r.bit()
}

/// scaling_list_data() (7.3.4)
fn skip_scaling_list(r: &mut BitReader, ue: impl Fn(&mut BitReader) -> Option<u32>) -> Option<()> {
  for (lists, coefficients) in [(6, 16), (6, 64), (6, 65), (2, 65)] {
    for _ in 0..lists {
      let has_coefficients = r.bit()?;
      // Else scaling_list_pred_matrix_id_delta
      for _ in 0..if has_coefficients { coefficients } else { 1 } {
        ue(r)?;
      }
    }
  }
  Some(())
}

#[cfg(test)]
mod tests {
  use super::super::bits::Bits;
  use super::super::nal::to_annexb;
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
  fn some_pictures_are_left_out() {
    let nal = |kind: u8| [kind << 1, 1, 0x80];
    let mut left_out = LeftOut::default();
    let mut next = |kinds: &[u8], first| {
      let nals: Vec<_> = kinds.iter().map(|&kind| nal(kind)).collect();
      left_out.includes(&nals.iter().map(|nal| &nal[..]).collect::<Vec<_>>(), first)
    };
    // RASL pictures after a CRA picture that decoding starts at, and after a later one
    assert!(!next(&[32, 33, 34, 21], true));
    assert!(next(&[8], false));
    assert!(next(&[39, 9], false));
    assert!(!next(&[1], false));
    assert!(!next(&[21], false));
    assert!(!next(&[8], false));
    // After the end of a sequence, and after a BLA picture
    assert!(!next(&[1, 36], false));
    assert!(!next(&[21], false));
    assert!(next(&[8], false));
    assert!(!next(&[21], false));
    assert!(!next(&[8], false));
    assert!(!next(&[16], false));
    assert!(next(&[8], false));
    // No picture
    assert!(next(&[35, 39], false));
    assert!(next(&[41, 22], false));

    let one = |nals: &[&[u8]]| LeftOut::default().includes(nals, true);
    assert!(!one(&[]));
    assert!(!one(&[&[0x80 | 39 << 1, 1]]), "damaged");
    assert!(!one(&[&nal(39), &[0x80 | 1 << 1, 1]]), "damaged");
    assert!(!one(&[&[1 << 1, 1 << 3]]), "damaged");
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

  #[test]
  fn several_pictures_in_a_chunk() {
    let several = |nals: &[&[u8]]| has_several_frames(nals);
    let (idr, trail): (&[u8], &[u8]) = (&[19 << 1, 1, 0x80], &[1 << 1, 1, 0x80]);
    // Another slice of the picture, and its alpha layer
    let (more, alpha): (&[u8], &[u8]) = (&[1 << 1, 1, 0x40], &[1 << 1, 9, 0x80]);
    assert!(!several(&[&[0x46, 1, 0x80], trail, more, alpha, alpha]));
    assert!(several(&[idr, trail]));
    assert!(several(&[trail, more, trail]));
    assert!(!several(&[&[1 << 1, 1], trail]));
  }

  #[test]
  fn long_hdr10_plus_becomes_filler() {
    let message = |kind: u8, prefix: &[u8], size: usize| {
      let mut message = vec![kind];
      message.extend(vec![255; size / 255]);
      message.push((size % 255) as u8);
      message.extend(prefix);
      message.resize(message.len() + size - prefix.len(), 1);
      message
    };
    let sei = |kind: u8, messages: &[Vec<u8>]| {
      let mut nal = vec![kind << 1, 1];
      nal.extend(messages.concat());
      nal.push(0x80);
      nal
    };
    const HDR10_PLUS: [u8; 6] = [0xb5, 0, 0x3c, 0, 1, 4];
    let long = message(4, &HDR10_PLUS, 914);
    let other = message(5, &[], 1500);
    let picture = [1 << 1, 1, 0x80];
    let filtered = |nal: &[u8]| {
      let nals = [&[0x46, 1, 0x50][..], nal, &picture];
      let data = to_annexb(&nals);
      let units = annexb_nals(&data);
      without_long_hdr10_plus(&data, &units).map(|changed| {
        assert_eq!(changed.len(), data.len());
        let units: Vec<_> = annexb_nals(&changed)
          .iter()
          .map(|nal| nal_type(nal))
          .collect();
        assert_eq!(units, [NAL_AUD, NAL_FILLER, 1]);
      })
    };
    assert!(filtered(&sei(39, std::slice::from_ref(&long))).is_some());
    assert!(filtered(&sei(39, &[other.clone(), long.clone(), other.clone()])).is_some());
    // The most that FFmpeg takes, another provider, another message, and one that is cut off
    let cut = &sei(39, std::slice::from_ref(&long))[..915];
    for nal in [
      &sei(39, &[message(4, &HDR10_PLUS, 913)]),
      &sei(39, &[message(4, &[0xb5, 0, 0x3b, 0, 1, 4], 914)]),
      &sei(39, &[message(5, &HDR10_PLUS, 914), other]),
      &sei(40, &[long]),
      cut,
      &[&[39 << 1, 1][..], &[255; 2000]].concat(),
    ] {
      assert!(filtered(nal).is_none());
    }
  }

  /// A PPS up to pps_extension_present_flag, with every optional part or with none.
  fn pps(full: bool) -> Bits {
    let bits = Bits::default()
      .ue(0)
      .ue(0)
      .u(0, 7)
      .ue(0)
      .ue(0)
      .ue(0)
      .u(0, 2);
    let bits = if full {
      bits.u(1, 1).ue(1)
    } else {
      bits.u(0, 1)
    };
    let bits = bits.ue(3).ue(4).u(0, 4);
    let bits = if full {
      // Tiles of 3 columns and 2 rows, with their sizes
      bits
        .u(0b10, 2)
        .ue(2)
        .ue(1)
        .u(0, 1)
        .ue(4)
        .ue(5)
        .ue(6)
        .u(1, 1)
    } else {
      bits.u(0, 2)
    };
    let bits = bits.u(1, 1);
    let mut bits = if full {
      bits.u(0b110, 3).ue(1).ue(2).u(1, 1)
    } else {
      bits.u(0, 2)
    };
    if full {
      // Predicted lists, then lists with their coefficients
      bits = (0..12).fold(bits, |bits, i| bits.u(0, 1).ue(i % 6));
      for lists in [6, 2] {
        bits = (0..lists).fold(bits, |bits, _| (0..65).fold(bits.u(1, 1), Bits::ue));
      }
    }
    bits.u(0, 1).ue(0).u(0, 1)
  }

  #[test]
  fn picture_parameter_sets_without_screen_content_coding() {
    let check = |bits: Bits| refuse_current_picture_reference(&[&bits.nal(&[0x44, 1])]);
    for full in [false, true] {
      assert_eq!(check(pps(full).u(0, 1)), Ok(()));
      // Range, multilayer and 3D extension
      assert_eq!(check(pps(full).u(0b1_1110_0000, 9)), Ok(()));
      // The one for screen content, without and with references to the current picture
      assert_eq!(check(pps(full).u(0b1_0001_0000, 9).u(0, 1)), Ok(()));
      let scc = check(pps(full).u(0b1_0001_0000, 9).u(1, 1));
      assert!(scc.unwrap_err().contains("screen content"));
      // Behind another one
      let hidden = check(pps(full).u(0b1_0011_0000, 9).u(0, 1));
      assert!(hidden.unwrap_err().contains("screen content"));
      let set = pps(full).u(0, 1).nal(&[0x44, 1]);
      let cut = refuse_current_picture_reference(&[&set[..set.len() / 2]]);
      assert!(cut.unwrap_err().contains("damaged"), "{full}");
    }
    // 32 zeros, of which FFmpeg reads a code
    let long = Bits::default()
      .ue(0)
      .ue(0)
      .u(0, 7)
      .ue(0)
      .ue(0)
      .u(0, 32)
      .u(1, 32);
    assert!(check(long).is_err());

    // Behind a start code within another NAL unit, and in the second layer
    let scc = pps(false).u(0b1_0001_0000, 9).u(1, 1).nal(&[0x44, 9]);
    let hidden = [&[0x4e, 1, 0, 0, 1][..], &scc].concat();
    assert!(refuse_current_picture_reference(&[&hidden]).is_err());
    assert_eq!(
      refuse_current_picture_reference(&[&[0x46, 1], &[1]]),
      Ok(())
    );
  }
}
