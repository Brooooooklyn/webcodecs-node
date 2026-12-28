//! H.264: the avcC record, the sequence parameter set and what makes a key frame.

use super::bits::{BitReader, Bytes, unescape};
use super::nal::annexb_nals;

pub const NAL_NON_IDR: u8 = 1;
pub const NAL_PARTITION_A: u8 = 2;
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// The most frames that FFmpeg can hold back when it has to find out itself (H264_MAX_DPB_FRAMES - 1).
pub const MAX_REORDER_DEPTH: u8 = 15;

/// nal_unit_type of a NAL unit, or 0 if empty.
pub fn nal_type(nal: &[u8]) -> u8 {
  nal.first().map_or(0, |byte| byte & 0x1f)
}

/// The type and the id of a parameter set. A later one with the same replaces it.
pub fn parameter_set_id(nal: &[u8]) -> Option<(u8, u32)> {
  // More than any that is valid has
  const MAX_SIZE: usize = 4096;
  let kind = nal_type(nal);
  let position = match kind {
    // Behind profile, constraints and level
    NAL_SPS => 4,
    NAL_PPS => 1,
    _ => return None,
  };
  let id = BitReader::of_nal_payload(nal.get(position..)?, 8).ue()?;
  let max_id = if kind == NAL_SPS { 31 } else { 255 };
  (id <= max_id && nal.len() <= MAX_SIZE).then_some((kind, id))
}

/// The id of the SPS that a PPS refers to.
fn sps_id_of(pps: &[u8]) -> Option<u32> {
  let mut r = BitReader::of_nal_payload(pps.get(1..)?, 16);
  let _pic_parameter_set_id = r.ue()?;
  r.ue()
}

/// The id of the PPS that a slice refers to.
fn pps_id_of(slice: &[u8]) -> Option<u32> {
  let mut r = BitReader::of_nal_payload(slice.get(1..)?, 32);
  let _first_mb_in_slice = r.ue()?;
  let _slice_type = r.ue()?;
  r.ue()
}

/// The size of the lengths before NAL units, from the lengthSizeMinusOne of a record. 3 bytes are
/// reserved.
pub(super) fn length_size(length_size_minus_one: u8) -> Option<u8> {
  match length_size_minus_one & 3 {
    2 => None,
    size => Some(size + 1),
  }
}

/// An AVCDecoderConfigurationRecord (ISO/IEC 14496-15, 5.3.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avcc<'a> {
  /// 1, 2 or 4 bytes.
  pub length_size: u8,
  pub sps: Vec<&'a [u8]>,
  pub pps: Vec<&'a [u8]>,
}

impl<'a> Avcc<'a> {
  pub fn parse(record: &'a [u8]) -> Option<Self> {
    let mut bytes = Bytes(record);
    let header = bytes.take(6)?;
    if header[0] != 1 {
      return None;
    }
    let sps = units(&mut bytes, header[5] & 0x1f)?;
    let count = bytes.u8()?;
    let pps = units(&mut bytes, count)?;
    Some(Self {
      length_size: length_size(header[4])?,
      sps,
      pps,
    })
  }
}

fn units<'a>(bytes: &mut Bytes<'a>, count: u8) -> Option<Vec<&'a [u8]>> {
  (0..count).map(|_| bytes.u16_prefixed()).collect()
}

/// The parts of a sequence parameter set that decide how a decoder is opened, and that the avcC
/// record repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264Sps {
  /// Coded size in pixels (before cropping).
  pub width: u32,
  pub height: u32,
  /// Frames that can precede a frame in decoding order and follow it in output order. `None`
  /// when the stream does not say.
  pub reorder_depth: Option<u8>,
  /// What `reorder_depth` is at most then: MaxDpbFrames, which E.2.1 infers.
  pub max_reorder_depth: u8,
  pub max_ref_frames: u8,
  /// Every picture is a frame. A field gives no frame of its own.
  pub frames_only: bool,
  pub chroma_format_idc: u8,
  pub luma_depth: u8,
  pub chroma_depth: u8,
  /// `None` for a stream with several sets that differ in it.
  pub slice_header: Option<SliceHeaderFormat>,
}

/// What an SPS says about the start of a slice header (7.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceHeaderFormat {
  separate_planes: bool,
  frame_num_bits: u32,
  /// `None` when the header has no POC.
  poc_lsb_bits: Option<u32>,
}

/// The profiles whose SPS has the chroma format, bit depths and scaling lists.
fn is_high_profile(profile_idc: u8) -> bool {
  matches!(
    profile_idc,
    100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
  )
}

impl H264Sps {
  /// Parse an SPS NAL unit (ITU-T H.264, 7.3.2.1.1 and E.1.1).
  pub fn parse(nal: &[u8]) -> Option<Self> {
    let (_, payload) = nal.split_first()?;
    if nal_type(nal) != NAL_SPS {
      return None;
    }
    let mut r = BitReader::of_nal_payload(payload, 4096);
    let profile_idc = r.u8()?;
    let constraints = r.u8()?;
    let level_idc = r.u8()?;
    let _seq_parameter_set_id = r.ue()?;
    let (mut chroma_format_idc, mut luma_depth, mut chroma_depth) = (1, 8, 8);
    let mut separate_planes = false;
    if is_high_profile(profile_idc) {
      chroma_format_idc = u8::try_from(r.ue()?).ok().filter(|&idc| idc <= 3)?;
      if chroma_format_idc == 3 {
        separate_planes = r.bit()?;
      }
      let mut depth = || Some(8 + u8::try_from(r.ue()?).ok().filter(|&bits| bits <= 6)?);
      luma_depth = depth()?;
      chroma_depth = depth()?;
      let _qpprime_y_zero_transform_bypass_flag = r.bit()?;
      if r.bit()? {
        for list in 0..if chroma_format_idc == 3 { 12 } else { 8 } {
          if r.bit()? {
            skip_scaling_list(&mut r, if list < 6 { 16 } else { 64 })?;
          }
        }
      }
    }
    // log2_max_frame_num_minus4 and log2_max_pic_order_cnt_lsb_minus4
    let counter_bits = |r: &mut BitReader| Some(4 + r.ue().filter(|&minus4| minus4 <= 12)?);
    let frame_num_bits = counter_bits(&mut r)?;
    let mut poc_lsb_bits = None;
    let poc_type = r.ue()?;
    match poc_type {
      0 => poc_lsb_bits = Some(counter_bits(&mut r)?),
      1 => {
        r.bit()?;
        r.se()?;
        r.se()?;
        let count = r.ue()?;
        if count > 255 {
          return None;
        }
        for _ in 0..count {
          r.se()?;
        }
      }
      2 => {}
      _ => return None,
    }
    let max_ref_frames = r.ue()?.min(16) as u8;
    let _gaps_in_frame_num_value_allowed_flag = r.bit()?;
    let width_in_mbs = r.ue()?.checked_add(1)?;
    let height_in_map_units = r.ue()?.checked_add(1)?;
    let frames_only = r.bit()?;
    if !frames_only {
      let _mb_adaptive_frame_field_flag = r.bit()?;
    }
    let width = width_in_mbs.checked_mul(16)?;
    let height = height_in_map_units.checked_mul(if frames_only { 16 } else { 32 })?;
    let _direct_8x8_inference_flag = r.bit()?;
    if r.bit()? {
      for _ in 0..4 {
        r.ue()?;
      }
    }
    let signalled = if r.bit()? {
      // A VUI that ends early says nothing about reordering.
      vui_reorder_frames(&mut r).flatten()
    } else {
      None
    };
    let constraint_set3 = constraints & 0x10 != 0;
    let reorder_depth = signalled.or_else(|| {
      // Output order is decoding order for POC type 2 (8.2.1.3), without references, and in the
      // all-intra profiles (E.2.1, max_num_reorder_frames). Not in the Baseline profile: it has no
      // B slices, but P slices may refer to later pictures too.
      let in_order = poc_type == 2
        || max_ref_frames == 0
        || (constraint_set3 && matches!(profile_idc, 44 | 86 | 100 | 110 | 122 | 244));
      in_order.then_some(0)
    });
    let frame_size_in_mbs = u64::from(width / 16) * u64::from(height / 16);
    Some(Self {
      width,
      height,
      reorder_depth,
      max_reorder_depth: max_dpb_frames(level_idc, frame_size_in_mbs)
        .max(max_ref_frames)
        .min(MAX_REORDER_DEPTH),
      max_ref_frames,
      frames_only,
      chroma_format_idc,
      luma_depth,
      chroma_depth,
      slice_header: Some(SliceHeaderFormat {
        separate_planes,
        frame_num_bits,
        poc_lsb_bits,
      }),
    })
  }

  /// The SPS of the picture in `nals`, which can refer to parameter sets among them and to `earlier`
  /// ones. The last with an id counts.
  pub fn of_picture(nals: &[&[u8]], earlier: &[&[u8]]) -> Option<Self> {
    let find = |id| {
      let mut sets = nals.iter().rev().chain(earlier.iter().rev());
      sets.find(|set| parameter_set_id(set) == Some(id))
    };
    let slice = nals.iter().find(|nal| is_slice(nal))?;
    let pps = find((NAL_PPS, pps_id_of(slice)?))?;
    Self::parse(find((NAL_SPS, sps_id_of(pps)?))?)
  }

  /// One answer for several sets, any of which a picture may use. `None` when there is none, or one
  /// that cannot be read.
  pub fn of_all<'a>(sets: impl IntoIterator<Item = &'a [u8]>) -> Option<Self> {
    let mut sets = sets.into_iter().map(Self::parse);
    let first = sets.next()??;
    sets.try_fold(first, |all, sps| {
      let sps = sps?;
      let both = all.reorder_depth.zip(sps.reorder_depth);
      Some(Self {
        width: all.width.max(sps.width),
        height: all.height.max(sps.height),
        reorder_depth: both.map(|(a, b)| a.max(b)),
        max_reorder_depth: all.max_reorder_depth.max(sps.max_reorder_depth),
        max_ref_frames: all.max_ref_frames.max(sps.max_ref_frames),
        frames_only: all.frames_only && sps.frames_only,
        slice_header: all
          .slice_header
          .filter(|_| all.slice_header == sps.slice_header),
        ..all
      })
    })
  }
}

/// MaxDpbFrames (A.3.1 item h, table A-1). Level 1b counts as 1.1, which has the same level_idc in
/// some profiles and allows more.
fn max_dpb_frames(level_idc: u8, frame_size_in_mbs: u64) -> u8 {
  let max_dpb_mbs: u64 = match level_idc {
    9 | 10 => 396,
    11 => 900,
    12 | 13 | 20 => 2376,
    21 => 4752,
    22 | 30 => 8100,
    31 => 18_000,
    32 => 20_480,
    40 | 41 => 32_768,
    42 => 34_816,
    50 => 110_400,
    51 | 52 => 184_320,
    60..=62 => 696_320,
    _ => u64::MAX,
  };
  (max_dpb_mbs / frame_size_in_mbs.max(1)).min(16) as u8
}

fn skip_scaling_list(r: &mut BitReader, size: usize) -> Option<()> {
  let (mut last, mut next) = (8i32, 8i32);
  for _ in 0..size {
    if next != 0 {
      next = (last.wrapping_add(r.se()?)).rem_euclid(256);
    }
    if next != 0 {
      last = next;
    }
  }
  Some(())
}

/// max_num_reorder_frames of a VUI: `None` when it ends early, `Some(None)` when it has no
/// bitstream_restriction or a value no decoder accepts.
fn vui_reorder_frames(r: &mut BitReader) -> Option<Option<u8>> {
  const EXTENDED_SAR: u8 = 255;
  if r.bit()? && r.u8()? == EXTENDED_SAR {
    r.bits(32)?;
  }
  if r.bit()? {
    r.bit()?;
  }
  if r.bit()? {
    r.bits(4)?;
    if r.bit()? {
      r.bits(24)?;
    }
  }
  if r.bit()? {
    r.ue()?;
    r.ue()?;
  }
  if r.bit()? {
    r.bits(32)?;
    r.bits(32)?;
    r.bit()?;
  }
  let nal_hrd = r.bit()?;
  if nal_hrd {
    skip_hrd(r)?;
  }
  let vcl_hrd = r.bit()?;
  if vcl_hrd {
    skip_hrd(r)?;
  }
  if nal_hrd || vcl_hrd {
    r.bit()?;
  }
  r.bit()?;
  if !r.bit()? {
    return Some(None);
  }
  r.bit()?;
  for _ in 0..4 {
    r.ue()?;
  }
  let reorder = r.ue()?;
  Some(u8::try_from(reorder).ok().filter(|frames| *frames <= 16))
}

fn skip_hrd(r: &mut BitReader) -> Option<()> {
  let count = r.ue()?;
  if count > 31 {
    return None;
  }
  r.bits(8)?;
  for _ in 0..=count {
    r.ue()?;
    r.ue()?;
    r.bit()?;
  }
  r.bits(20)?;
  Some(())
}

/// The avcC record for the extradata of an encoder or a container, or for a key frame that brings
/// its own parameter sets. Extradata that is a record already stays as it is.
pub fn avcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  match extradata {
    Some(record) if is_avcc(record) => Some(record.to_vec()),
    Some(extradata) => avcc_from_annexb(extradata),
    None => avcc_from_annexb(key_frame),
  }
}

/// Whether extradata is a record, which starts with its version, rather than Annex B, which
/// starts with a zero.
pub fn is_avcc(extradata: &[u8]) -> bool {
  extradata.first() == Some(&1)
}

fn avcc_from_annexb(data: &[u8]) -> Option<Vec<u8>> {
  let nals = annexb_nals(data);
  let of_type = |wanted: u8, limit: usize| -> Vec<&[u8]> {
    let found = nals.iter().filter(|nal| nal_type(nal) == wanted);
    found.copied().take(limit).collect()
  };
  let sps = of_type(NAL_SPS, 31);
  let pps = of_type(NAL_PPS, 255);
  let &[_, profile, compatibility, level, ..] = *sps.first()? else {
    return None;
  };
  if pps.is_empty() {
    return None;
  }

  let mut record = vec![1, profile, compatibility, level, 0xff];
  record.push(0xe0 | sps.len() as u8);
  push_units(&mut record, &sps)?;
  record.push(pps.len() as u8);
  push_units(&mut record, &pps)?;
  if !matches!(profile, 66 | 77 | 88) {
    let format = H264Sps::parse(sps[0])?;
    record.extend([
      0xfc | format.chroma_format_idc,
      0xf8 | (format.luma_depth - 8),
      0xf8 | (format.chroma_depth - 8),
    ]);
    // No SPS extensions; only auxiliary pictures have them.
    record.push(0);
  }
  Some(record)
}

/// Append the units, each behind its 16-bit length.
pub(super) fn push_units(record: &mut Vec<u8>, units: &[&[u8]]) -> Option<()> {
  for unit in units {
    record.extend(u16::try_from(unit.len()).ok()?.to_be_bytes());
    record.extend(*unit);
  }
  Some(())
}

/// A slice, or the part of it that has its header.
pub(super) fn is_slice(nal: &[u8]) -> bool {
  matches!(nal_type(nal), NAL_NON_IDR | NAL_PARTITION_A | NAL_IDR)
}

/// The first picture is an IDR picture or a recovery point that holds from this picture on. Like
/// Chrome this does not take intra slices for a key frame: the pictures after it may refer to some
/// before it.
pub(super) fn is_key_frame(nals: &[&[u8]]) -> bool {
  let mut recovery_point = false;
  for nal in nals {
    match nal_type(nal) {
      NAL_IDR => return true,
      NAL_NON_IDR | NAL_PARTITION_A => return recovery_point,
      NAL_SEI => recovery_point |= sei_has_immediate_recovery(&nal[1..]),
      _ => {}
    }
  }
  false
}

/// What tells one picture from the next (7.4.1.2.4), as far as two frames need it.
#[derive(Debug, PartialEq, Eq)]
struct Picture {
  is_idr: bool,
  frame_num: u32,
  /// bottom_field_flag of a field
  field: Option<bool>,
  poc_lsb: Option<u32>,
}

impl Picture {
  /// The picture that a slice starts. `None` for one further down in its picture, and when the
  /// header ends early.
  fn started_by(slice: &[u8], sps: &H264Sps) -> Option<Self> {
    let format = sps.slice_header?;
    let mut r = BitReader::of_nal_payload(&slice[1..], 64);
    let first_mb_in_slice = r.ue()?;
    let _slice_type = r.ue()?;
    let _pic_parameter_set_id = r.ue()?;
    if format.separate_planes {
      let _colour_plane_id = r.bits(2)?;
    }
    let frame_num = r.bits(format.frame_num_bits)?;
    let is_field = !sps.frames_only && r.bit()?;
    let field = if is_field { Some(r.bit()?) } else { None };
    let is_idr = nal_type(slice) == NAL_IDR;
    if is_idr {
      let _idr_pic_id = r.ue()?;
    }
    let poc_lsb = match format.poc_lsb_bits {
      Some(bits) => Some(r.bits(bits)?),
      None => None,
    };
    (first_mb_in_slice == 0).then_some(Self {
      is_idr,
      frame_num,
      field,
      poc_lsb,
    })
  }
}

/// Whether the chunk has the pictures of more than one frame, of which a decoder would leave out all
/// but the first. The redundant slices of a Baseline stream repeat their picture.
pub(super) fn has_several_frames(nals: &[&[u8]], sps: &H264Sps) -> bool {
  let slices = nals
    .iter()
    .filter(|nal| matches!(nal_type(nal), NAL_NON_IDR | NAL_IDR));
  let mut pictures: Vec<_> = slices
    .filter_map(|slice| Picture::started_by(slice, sps))
    .collect();
  pictures.dedup();
  let fields = pictures.iter().map(|picture| match picture.field {
    Some(_) => 1,
    None => 2,
  });
  fields.sum::<usize>() > 2
}

/// A recovery point with a recovery_frame_cnt above 0 starts a gradual refresh: the pictures up to
/// its end depend on some that are not there.
fn sei_has_immediate_recovery(payload: &[u8]) -> bool {
  const RECOVERY_POINT: usize = 6;
  let sei = unescape(&payload[..payload.len().min(4096)]);
  let mut bytes = Bytes(&sei);
  let coded_value = |bytes: &mut Bytes| -> Option<usize> {
    let mut value = 0usize;
    loop {
      let byte = bytes.u8()?;
      value = value.checked_add(usize::from(byte))?;
      if byte != 0xff {
        return Some(value);
      }
    }
  };
  // A message needs a type, a size and the trailing bits after it.
  while bytes.0.len() > 2 {
    let (Some(kind), Some(size)) = (coded_value(&mut bytes), coded_value(&mut bytes)) else {
      return false;
    };
    if kind == RECOVERY_POINT {
      // recovery_frame_cnt is ue(v), where a leading 1 stands for 0.
      return bytes.u8().is_some_and(|byte| byte & 0x80 != 0);
    }
    if bytes.take(size).is_none() {
      return false;
    }
  }
  false
}

#[cfg(test)]
mod tests {
  use super::super::bits::Bits;
  use super::super::reorder_depth as declared_depth;
  use super::*;
  use crate::ffi::AVCodecID;

  #[test]
  fn parameter_sets_have_a_type_and_an_id() {
    let sps = |id| {
      Bits::default()
        .u(77, 8)
        .u(0, 8)
        .u(30, 8)
        .ue(id)
        .nal(&[0x67])
    };
    let pps = |id| Bits::default().ue(id).nal(&[0x68]);
    assert_eq!(parameter_set_id(&sps(0)), Some((NAL_SPS, 0)));
    assert_eq!(parameter_set_id(&sps(31)), Some((NAL_SPS, 31)));
    assert_eq!(parameter_set_id(&pps(1)), Some((NAL_PPS, 1)));
    assert_eq!(parameter_set_id(&pps(255)), Some((NAL_PPS, 255)));
    let long = [&pps(1)[..], &[1; 5000]].concat();
    // A slice, SEI, sets that end early, are too long or have an id that does not exist
    let others: [&[u8]; 7] = [
      &[0x65, 0x88],
      &[6, 5],
      &sps(0)[..4],
      &[0x68],
      &long,
      &sps(32),
      &pps(256),
    ];
    for nal in others {
      assert_eq!(parameter_set_id(nal), None, "{nal:?}");
    }
  }

  #[test]
  fn a_picture_names_its_parameter_sets() {
    let sps = |id, refs| {
      let bits = Bits::default().u(77, 8).u(0, 8).u(30, 8).ue(id).ue(4).ue(0);
      let bits = bits.ue(4).ue(refs).u(0, 1).ue(0).ue(0).u(0b11, 2).u(0, 2);
      bits.nal(&[0x67])
    };
    let pps = |id, sps| Bits::default().ue(id).ue(sps).nal(&[0x68]);
    let slice = |pps| Bits::default().ue(0).ue(7).ue(pps).nal(&[0x65]);
    let refs = |nals: &[&[u8]], earlier: &[&[u8]]| {
      H264Sps::of_picture(nals, earlier).map(|sps| sps.max_ref_frames)
    };
    let (first, second, old) = (sps(0, 1), sps(3, 4), sps(3, 2));
    let (to_first, to_second) = (pps(0, 0), pps(9, 3));
    let earlier: [&[u8]; 5] = [&old, &first, &to_first, &second, &to_second];
    assert_eq!(refs(&[&slice(0)], &earlier), Some(1));
    assert_eq!(refs(&[&[9, 0x10], &slice(9)], &earlier), Some(4));
    // Some come with the picture
    assert_eq!(refs(&[&sps(3, 5), &slice(9)], &earlier), Some(5));
    assert_eq!(refs(&[&pps(0, 3), &slice(0)], &earlier), Some(4));
    // No picture, a PPS or an SPS that never came, a slice that ends early
    let (slice, pps) = (slice(1), pps(1, 7));
    let without: [&[&[u8]]; 4] = [&[], &[&slice], &[&pps, &slice], &[&slice[..1]]];
    for nals in without {
      assert_eq!(refs(nals, &earlier), None);
    }
  }

  /// An SPS up to its vui_parameters_present_flag: 320x240, POC type 0.
  fn sps(profile: u32, constraints: u32, poc_type: u32) -> Bits {
    let mut bits = Bits::default()
      .u(profile, 8)
      .u(constraints, 8)
      .u(30, 8)
      .ue(0);
    if profile == 100 {
      bits = bits.ue(1).ue(0).ue(0).u(0, 1).u(0, 1);
    }
    bits = bits.ue(0).ue(poc_type);
    if poc_type == 0 {
      bits = bits.ue(0);
    }
    bits.ue(1).u(0, 1).ue(19).ue(14).u(1, 1).u(1, 1).u(0, 1)
  }

  fn reorder_depth(bits: Bits) -> Option<u8> {
    let sps = H264Sps::parse(&bits.nal(&[0x67])).expect("a valid SPS");
    assert_eq!((sps.width, sps.height), (320, 240));
    assert_eq!((sps.chroma_format_idc, sps.luma_depth), (1, 8));
    sps.reorder_depth
  }

  #[test]
  fn an_sps_says_how_far_the_stream_reorders() {
    // No VUI: known only where the profile or the POC type rules reordering out.
    assert_eq!(reorder_depth(sps(100, 0, 0).u(0, 1)), None);
    assert_eq!(reorder_depth(sps(77, 0, 0).u(0, 1)), None);
    assert_eq!(reorder_depth(sps(77, 0, 2).u(0, 1)), Some(0));
    // P pyramids are allowed, see HCBP2_HHI_A of the conformance streams.
    assert_eq!(reorder_depth(sps(66, 0, 0).u(0, 1)), None);
    assert_eq!(reorder_depth(sps(100, 0x10, 0).u(0, 1)), Some(0));

    // VUI with every optional part, and HRD parameters of two CPBs
    let vui = |reorder: u32| {
      sps(100, 0, 0)
        .u(1, 1)
        .u(1, 1)
        .u(255, 8)
        .u(0x0004_0003, 32)
        .u(0b11, 2)
        .u(1, 1)
        .u(0b1_0111, 5)
        .u(0x01_01_01, 24)
        .u(1, 1)
        .ue(0)
        .ue(0)
        .u(1, 1)
        .u(1, 32)
        .u(60, 32)
        .u(1, 1)
        .u(1, 1)
        .ue(1)
        .u(0, 8)
        .ue(7)
        .ue(9)
        .u(0, 1)
        .ue(7)
        .ue(9)
        .u(0, 1)
        .u(0, 20)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(1, 1)
        .u(1, 1)
        .ue(0)
        .ue(0)
        .ue(9)
        .ue(9)
        .ue(reorder)
        .ue(16)
    };
    assert_eq!(reorder_depth(vui(0)), Some(0));
    assert_eq!(reorder_depth(vui(3)), Some(3));
    assert_eq!(reorder_depth(vui(17)), None);
    // bitstream_restriction_flag = 0
    assert_eq!(reorder_depth(sps(77, 0, 0).u(1, 1).u(0, 9)), None);
  }

  #[test]
  fn the_level_limits_how_far_a_stream_reorders() {
    let frames = |level, width: u64, height: u64| {
      max_dpb_frames(level, width.div_ceil(16) * height.div_ceil(16))
    };
    assert_eq!(frames(30, 720, 480), 6);
    assert_eq!(frames(30, 720, 576), 5);
    assert_eq!(frames(31, 1280, 720), 5);
    assert_eq!(frames(40, 1920, 1080), 4);
    assert_eq!(frames(51, 3840, 2160), 5);
    assert_eq!(frames(31, 176, 144), 16);
    assert_eq!(frames(10, 1920, 1080), 0);
    assert_eq!(frames(0, 1920, 1080), 16);

    // 320x240 at level 3, one reference frame
    let sps = H264Sps::parse(&sps(77, 0, 0).u(0, 1).nal(&[0x67])).unwrap();
    assert_eq!((sps.max_reorder_depth, sps.max_ref_frames), (15, 1));
    assert!(sps.frames_only);
  }

  #[test]
  fn real_parameter_sets_are_read() {
    // extradata of h264_p3.mp4 (two B-frames) and wpt/h264_interlaced.mp4
    let p3 = [
      0x01, 0x64, 0x00, 0x0a, 0xff, 0xe1, 0x00, 0x1d, 0x67, 0x64, 0x00, 0x0a, 0xac, 0x72, 0x04,
      0x44, 0x26, 0xc0, 0x5a, 0x86, 0x06, 0x80, 0xa0, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00,
      0x03, 0x00, 0x41, 0xe2, 0x44, 0xb0, 0x8c, 0x01, 0x00, 0x07, 0x68, 0xe8, 0x43, 0x86, 0xcb,
      0x22, 0xc0, 0xfd, 0xf8, 0xf8, 0x00,
    ];
    let record = Avcc::parse(&p3).unwrap();
    assert_eq!(record.length_size, 4);
    assert_eq!(record.pps, [&p3[40..47]]);
    assert_eq!(
      H264Sps::parse(record.sps[0]),
      Some(H264Sps {
        width: 64,
        height: 64,
        reorder_depth: Some(2),
        max_reorder_depth: 15,
        max_ref_frames: 16,
        frames_only: true,
        chroma_format_idc: 1,
        luma_depth: 8,
        chroma_depth: 8,
        slice_header: Some(SliceHeaderFormat {
          separate_planes: false,
          frame_num_bits: 6,
          poc_lsb_bits: Some(7),
        }),
      })
    );
    let annexb = [&[0, 0, 0, 1], record.sps[0], &[0, 0, 0, 1], record.pps[0]].concat();
    for extradata in [&p3[..], &annexb] {
      assert_eq!(declared_depth(AVCodecID::H264, extradata), Some(2));
    }
    let interlaced = [
      0x67, 0x64, 0x00, 0x15, 0xac, 0xd9, 0x41, 0x41, 0x0f, 0xcb, 0x80, 0x88, 0x00, 0x00, 0x03,
      0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xa0, 0xf8, 0xa1, 0x4c, 0xb0,
    ];
    let sps = H264Sps::parse(&interlaced).unwrap();
    assert_eq!((sps.width, sps.height), (320, 256));
  }

  #[test]
  fn truncated_input_is_not_parsed() {
    let sps = sps(100, 0, 0).u(0, 1).nal(&[0x67]);
    // The last byte only holds the trailing bits.
    for length in 0..sps.len() - 1 {
      assert_eq!(H264Sps::parse(&sps[..length]), None, "{length} bytes");
    }
    let avcc = [
      &[1, 0x64, 0, 30, 0xff, 0xe1, 0, 4][..],
      &sps[..4],
      &[1, 0, 2, 0x68, 0xee],
    ]
    .concat();
    assert!(Avcc::parse(&avcc).is_some());
    for length in 0..avcc.len() {
      assert_eq!(Avcc::parse(&avcc[..length]), None, "{length} bytes");
    }
    // Lengths of 3 bytes do not exist (lengthSizeMinusOne = 2).
    let mut three = avcc;
    three[4] = 0xfe;
    assert_eq!(Avcc::parse(&three), None);
    assert_eq!(nal_type(&[]), 0);
  }
}
