//! What the VideoDecoder reads from an encoded chunk before FFmpeg does: how its NAL units are
//! framed, whether it really is a key frame, how many frames it displays and how far an H.264
//! stream reorders. Everything here works on untrusted bytes: a parse that fails returns `None`.

use std::borrow::Cow;

use crate::ffi::AVCodecID;
use crate::webcodecs::{convert_avcc_to_annexb, is_avcc_format};

/// How the chunks of an H.264 or HEVC stream separate their NAL units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NalFraming {
  /// Start codes. The codec without a `description` (avc3/hev1 or Annex B streams).
  AnnexB,
  /// A big-endian length of this many bytes (1, 2 or 4), from the avcC/hvcC description.
  LengthPrefixed(u8),
}

fn has_start_code(data: &[u8]) -> bool {
  data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// The NAL units between the start codes of `data`.
fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
  let mut starts = Vec::new();
  let mut i = 0;
  while i + 3 <= data.len() {
    if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
      starts.push((i, i + 3));
      i += 3;
    } else {
      i += 1;
    }
  }
  let ends = starts
    .iter()
    .skip(1)
    .map(|&(code, _)| code)
    .chain([data.len()]);
  starts
    .iter()
    .zip(ends)
    .map(|(&(_, start), end)| {
      let mut nal = &data[start..end];
      // trailing_zero_8bits and the first byte of a 4-byte start code. A NAL unit never ends in 0.
      while let [rest @ .., 0] = nal {
        nal = rest;
      }
      nal
    })
    .filter(|nal| !nal.is_empty())
    .collect()
}

/// The NAL units of a length-prefixed access unit, or `None` when the lengths do not add up to
/// exactly `data`.
fn length_prefixed_nals(data: &[u8], length_size: u8) -> Option<Vec<&[u8]>> {
  let length_size = usize::from(length_size);
  let mut nals = Vec::new();
  let mut rest = data;
  while !rest.is_empty() {
    let (length, tail) = rest.split_at_checked(length_size)?;
    let length = length
      .iter()
      .fold(0usize, |length, byte| length << 8 | usize::from(*byte));
    let (nal, tail) = tail.split_at_checked(length)?;
    if !nal.is_empty() {
      nals.push(nal);
    }
    rest = tail;
  }
  (!nals.is_empty()).then_some(nals)
}

/// The NAL units of a chunk already in the decoder's `framing`.
fn nals(data: &[u8], framing: NalFraming) -> Vec<&[u8]> {
  match framing {
    NalFraming::AnnexB => annexb_nals(data),
    NalFraming::LengthPrefixed(size) => length_prefixed_nals(data, size).unwrap_or_default(),
  }
}

/// Gives a chunk the framing its decoder was opened with. A chunk that already has it is
/// borrowed; only a stream whose chunks do not match its description is rewritten.
pub(super) fn to_framing(data: &[u8], framing: NalFraming) -> Cow<'_, [u8]> {
  match framing {
    NalFraming::AnnexB => {
      if !has_start_code(data) && is_avcc_format(data) {
        Cow::Owned(convert_avcc_to_annexb(data))
      } else {
        Cow::Borrowed(data)
      }
    }
    NalFraming::LengthPrefixed(size) => {
      if !has_start_code(data) || length_prefixed_nals(data, size).is_some() {
        return Cow::Borrowed(data);
      }
      let mut out = Vec::with_capacity(data.len() + 16);
      for nal in annexb_nals(data) {
        let length = (nal.len() as u64).to_be_bytes();
        let (high, low) = length.split_at(8 - usize::from(size));
        if high.iter().any(|byte| *byte != 0) {
          // Too long for the prefix: let the decoder reject the chunk as it is.
          return Cow::Borrowed(data);
        }
        out.extend_from_slice(low);
        out.extend_from_slice(nal);
      }
      Cow::Owned(out)
    }
  }
}

/// What a decoder needs from an avcC or hvcC description.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParameterSets<'a> {
  /// 1, 2 or 4 bytes.
  pub(super) length_size: u8,
  pub(super) sps: Vec<&'a [u8]>,
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
  fn take(&mut self, count: usize) -> Option<&'a [u8]> {
    let (taken, rest) = self.0.split_at_checked(count)?;
    self.0 = rest;
    Some(taken)
  }

  fn u8(&mut self) -> Option<u8> {
    self.take(1).map(|bytes| bytes[0])
  }

  fn u16_prefixed(&mut self) -> Option<&'a [u8]> {
    let length = self.take(2)?;
    self.take(usize::from(u16::from_be_bytes([length[0], length[1]])))
  }
}

fn nal_length_size(length_size_minus_one: u8) -> Option<u8> {
  match length_size_minus_one & 3 {
    2 => None,
    size => Some(size + 1),
  }
}

/// Parses an AVCDecoderConfigurationRecord (ISO/IEC 14496-15, 5.3.3.1).
pub(super) fn parse_avcc(description: &[u8]) -> Option<ParameterSets<'_>> {
  let mut bytes = Bytes(description);
  let header = bytes.take(6)?;
  if header[0] != 1 {
    return None;
  }
  let length_size = nal_length_size(header[4])?;
  let sps = (0..header[5] & 0x1f)
    .map(|_| bytes.u16_prefixed())
    .collect::<Option<Vec<_>>>()?;
  for _ in 0..bytes.u8()? {
    bytes.u16_prefixed()?;
  }
  Some(ParameterSets { length_size, sps })
}

/// Parses an HEVCDecoderConfigurationRecord (ISO/IEC 14496-15, 8.3.3.1).
pub(super) fn parse_hvcc(description: &[u8]) -> Option<ParameterSets<'_>> {
  const SPS_NUT: u8 = 33;
  let mut bytes = Bytes(description);
  let header = bytes.take(23)?;
  if header[0] != 1 {
    return None;
  }
  let length_size = nal_length_size(header[21])?;
  let mut sps = Vec::new();
  for _ in 0..header[22] {
    let nal_type = bytes.u8()? & 0x3f;
    let count = bytes.take(2)?;
    for _ in 0..u16::from_be_bytes([count[0], count[1]]) {
      let nal = bytes.u16_prefixed()?;
      if nal_type == SPS_NUT {
        sps.push(nal);
      }
    }
  }
  Some(ParameterSets { length_size, sps })
}

/// Whether `description` holds parameter sets with start codes instead of an avcC/hvcC record.
pub(super) fn is_annexb_description(description: &[u8]) -> bool {
  has_start_code(description)
}

/// Reads the RBSP of a NAL unit bit by bit.
struct BitReader {
  data: Vec<u8>,
  position: usize,
}

impl BitReader {
  /// `payload`: the NAL unit after its header, with emulation prevention bytes. Only the first
  /// `limit` bytes are read.
  fn new(payload: &[u8], limit: usize) -> Self {
    let payload = &payload[..payload.len().min(limit)];
    let mut data = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
      if zeros >= 2 && byte == 3 {
        zeros = 0;
        continue;
      }
      zeros = if byte == 0 { zeros + 1 } else { 0 };
      data.push(byte);
    }
    Self { data, position: 0 }
  }

  fn bit(&mut self) -> Option<bool> {
    let byte = *self.data.get(self.position / 8)?;
    let bit = byte >> (7 - self.position % 8) & 1 != 0;
    self.position += 1;
    Some(bit)
  }

  fn bits(&mut self, count: u32) -> Option<u32> {
    (0..count).try_fold(0u32, |value, _| Some(value << 1 | u32::from(self.bit()?)))
  }

  /// ue(v)
  fn ue(&mut self) -> Option<u32> {
    let mut zeros = 0;
    while !self.bit()? {
      zeros += 1;
      if zeros > 31 {
        return None;
      }
    }
    Some((1u32 << zeros) - 1 + self.bits(zeros)?)
  }

  /// se(v), for the elements whose value is not needed
  fn skip_se(&mut self) -> Option<()> {
    self.ue().map(|_| ())
  }

  fn se(&mut self) -> Option<i32> {
    let code = i64::from(self.ue()?);
    let magnitude = (code + 1) / 2;
    i32::try_from(if code % 2 == 0 { -magnitude } else { magnitude }).ok()
  }
}

/// The parts of an H.264 SPS that decide how a decoder is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct H264Sps {
  /// Coded size in pixels (before cropping).
  pub(super) width: u32,
  pub(super) height: u32,
  /// Frames that can precede a frame in decoding order and follow it in output order. `None`
  /// when the stream does not say.
  pub(super) reorder_depth: Option<u8>,
}

const H264_NAL_NON_IDR: u8 = 1;
const H264_NAL_PARTITION_A: u8 = 2;
const H264_NAL_IDR: u8 = 5;
const H264_NAL_SEI: u8 = 6;
const H264_NAL_SPS: u8 = 7;
const H264_NAL_PPS: u8 = 8;

/// Parses an H.264 SPS NAL unit (ITU-T H.264, 7.3.2.1.1 and E.1.1).
pub(super) fn parse_h264_sps(nal: &[u8]) -> Option<H264Sps> {
  let (&header, payload) = nal.split_first()?;
  if header & 0x1f != H264_NAL_SPS {
    return None;
  }
  let mut r = BitReader::new(payload, 4096);
  let profile_idc = r.bits(8)?;
  let constraints = r.bits(8)?;
  let _level_idc = r.bits(8)?;
  let _seq_parameter_set_id = r.ue()?;
  if matches!(
    profile_idc,
    100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
  ) {
    let chroma_format_idc = r.ue()?;
    if chroma_format_idc == 3 {
      let _separate_colour_plane_flag = r.bit()?;
    }
    let _bit_depth_luma_minus8 = r.ue()?;
    let _bit_depth_chroma_minus8 = r.ue()?;
    let _qpprime_y_zero_transform_bypass_flag = r.bit()?;
    if r.bit()? {
      for list in 0..if chroma_format_idc == 3 { 12 } else { 8 } {
        if r.bit()? {
          skip_scaling_list(&mut r, if list < 6 { 16 } else { 64 })?;
        }
      }
    }
  }
  let _log2_max_frame_num_minus4 = r.ue()?;
  let poc_type = r.ue()?;
  match poc_type {
    0 => {
      r.ue()?;
    }
    1 => {
      r.bit()?;
      r.skip_se()?;
      r.skip_se()?;
      let count = r.ue()?;
      if count > 255 {
        return None;
      }
      for _ in 0..count {
        r.skip_se()?;
      }
    }
    2 => {}
    _ => return None,
  }
  let _max_num_ref_frames = r.ue()?;
  let _gaps_in_frame_num_value_allowed_flag = r.bit()?;
  let width_in_mbs = r.ue()?.checked_add(1)?;
  let height_in_map_units = r.ue()?.checked_add(1)?;
  let frame_mbs_only = r.bit()?;
  if !frame_mbs_only {
    let _mb_adaptive_frame_field_flag = r.bit()?;
  }
  let width = width_in_mbs.checked_mul(16)?;
  let height = height_in_map_units.checked_mul(if frame_mbs_only { 16 } else { 32 })?;
  let _direct_8x8_inference_flag = r.bit()?;
  if r.bit()? {
    for _ in 0..4 {
      r.ue()?;
    }
  }
  let signalled = if r.bit()? {
    // A VUI that ends early says nothing about reordering.
    h264_vui_reorder_frames(&mut r).flatten()
  } else {
    None
  };
  let constraint_set3 = constraints & 0x10 != 0;
  let reorder_depth = signalled.or_else(|| {
    // Output order is decoding order for POC type 2 (8.2.1.3), in the Baseline profile (no B
    // slices) and in the all-intra profiles (E.2.1, max_num_reorder_frames).
    let in_order = poc_type == 2
      || profile_idc == 66
      || (constraint_set3 && matches!(profile_idc, 44 | 86 | 100 | 110 | 122 | 244));
    in_order.then_some(0)
  });
  Some(H264Sps {
    width,
    height,
    reorder_depth,
  })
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
fn h264_vui_reorder_frames(r: &mut BitReader) -> Option<Option<u8>> {
  const EXTENDED_SAR: u32 = 255;
  if r.bit()? && r.bits(8)? == EXTENDED_SAR {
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

/// Whether a chunk has a NAL unit a decoder looks at. One whose header starts with a 1 is damaged,
/// and skipped (forbidden_zero_bit in H.264 7.4.1 and H.265 7.4.2.2). Lengths that do not add up
/// are left to the decoder, which reports them.
pub(super) fn has_valid_nal(data: &[u8], framing: NalFraming) -> bool {
  match framing {
    NalFraming::AnnexB => data
      .windows(4)
      .any(|bytes| bytes[..3] == [0, 0, 1] && bytes[3] & 0x80 == 0),
    NalFraming::LengthPrefixed(size) => {
      length_prefixed_nals(data, size).is_none_or(|nals| nals.iter().any(|nal| nal[0] & 0x80 == 0))
    }
  }
}

/// The SPS of a chunk that carries its own parameter sets (SPS and PPS).
pub(super) fn h264_in_band_sps(data: &[u8], framing: NalFraming) -> Option<H264Sps> {
  let nals = nals(data, framing);
  let of_type = |kind: u8| nals.iter().find(move |nal| nal[0] & 0x1f == kind);
  of_type(H264_NAL_PPS)?;
  parse_h264_sps(of_type(H264_NAL_SPS)?)
}

/// Whether the frame a `key` chunk holds really is one a decoder can start from. As in Chrome, a
/// VP8, VP9 or AV1 chunk whose headers make no sense is not. `None` for an H.264 or HEVC chunk
/// without a picture: parameter sets may come in a chunk of their own.
pub(super) fn is_key_frame(codec: AVCodecID, data: &[u8], framing: NalFraming) -> Option<bool> {
  match codec {
    AVCodecID::H264 => h264_is_key_frame(data, framing),
    AVCodecID::Hevc => hevc_is_key_frame(data, framing),
    AVCodecID::Vp8 => Some(vp8_is_key_frame(data)),
    AVCodecID::Vp9 => Some(vp9_is_key_frame(data)),
    AVCodecID::Av1 => Some(av1_is_key_frame(data).unwrap_or(false)),
    _ => None,
  }
}

/// An IDR picture, a recovery point, or a picture with intra slices only.
fn h264_is_key_frame(data: &[u8], framing: NalFraming) -> Option<bool> {
  let mut intra_only = None;
  for nal in nals(data, framing) {
    match nal[0] & 0x1f {
      H264_NAL_IDR => return Some(true),
      H264_NAL_SEI if sei_has_recovery_point(&nal[1..]) => return Some(true),
      H264_NAL_NON_IDR | H264_NAL_PARTITION_A => {
        let mut r = BitReader::new(&nal[1..], 16);
        let _first_mb_in_slice = r.ue()?;
        // 2, 4, 7 and 9: I and SI slices
        let intra = matches!(r.ue()?, 2 | 4 | 7 | 9);
        intra_only = Some(intra_only.unwrap_or(true) && intra);
      }
      _ => {}
    }
  }
  intra_only
}

fn sei_has_recovery_point(payload: &[u8]) -> bool {
  const RECOVERY_POINT: usize = 6;
  let sei = BitReader::new(payload, 4096).data;
  let mut bytes = Bytes(&sei);
  let coded_value = |bytes: &mut Bytes| -> Option<usize> {
    let mut value = 0;
    loop {
      let byte = bytes.u8()?;
      value += usize::from(byte);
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
      return true;
    }
    if bytes.take(size).is_none() {
      return false;
    }
  }
  false
}

/// The first picture is an IRAP picture (ITU-T H.265, table 7-1: types 16 to 23).
fn hevc_is_key_frame(data: &[u8], framing: NalFraming) -> Option<bool> {
  nals(data, framing)
    .iter()
    .map(|nal| nal[0] >> 1 & 0x3f)
    .find(|kind| *kind < 32)
    .map(|kind| (16..=23).contains(&kind))
}

/// RFC 6386, 9.1: bit 0 of the frame tag is 0 for a key frame, whose tag has a start code after it.
fn vp8_is_key_frame(data: &[u8]) -> bool {
  data.len() >= 10 && data[0] & 1 == 0 && data[3..6] == [0x9d, 0x01, 0x2a]
}

fn vp9_is_key_frame(data: &[u8]) -> bool {
  let frame = match vp9_superframe_constituents(data) {
    Some(ranges) => &data[ranges[0].0..ranges[0].1],
    None => data,
  };
  vp9_header(frame).is_some_and(|header| !header.show_existing && header.key)
}

/// The first frame header of the temporal unit is a KEY_FRAME (AV1 spec, 5.9.2). `None` when the
/// unit has no frame header, or is no sequence of OBUs at all.
fn av1_is_key_frame(data: &[u8]) -> Option<bool> {
  const OBU_SEQUENCE_HEADER: u8 = 1;
  const OBU_FRAME_HEADER: u8 = 3;
  const OBU_FRAME: u8 = 6;
  let mut bytes = Bytes(data);
  loop {
    let header = bytes.u8()?;
    if header & 0x80 != 0 {
      return None;
    }
    let kind = header >> 3 & 0xf;
    if header & 0x4 != 0 {
      bytes.u8()?;
    }
    let size = if header & 0x2 != 0 {
      read_leb128(&mut bytes)?
    } else {
      bytes.0.len()
    };
    let payload = bytes.take(size)?;
    match kind {
      OBU_SEQUENCE_HEADER => {
        // reduced_still_picture_header: the frame header has no type then, it is a key frame.
        let reduced = *payload.first()? & 0x08 != 0;
        if reduced {
          return Some(true);
        }
      }
      OBU_FRAME_HEADER | OBU_FRAME => {
        let first = *payload.first()?;
        let show_existing_frame = first & 0x80 != 0;
        return Some(!show_existing_frame && first >> 5 & 0x3 == 0);
      }
      _ => {}
    }
  }
}

fn read_leb128(bytes: &mut Bytes) -> Option<usize> {
  let mut value = 0u64;
  for i in 0..8 {
    let byte = bytes.u8()?;
    value |= u64::from(byte & 0x7f) << (i * 7);
    if byte & 0x80 == 0 {
      return usize::try_from(value).ok();
    }
  }
  None
}

/// The start of a VP9 uncompressed header (VP9 spec, 6.2).
struct Vp9Header {
  show_existing: bool,
  key: bool,
  show_frame: bool,
}

/// `None` for a malformed or short header.
fn vp9_header(data: &[u8]) -> Option<Vp9Header> {
  let bit = |i: usize| -> Option<bool> { Some(data.get(i / 8)? & (0x80 >> (i % 8)) != 0) };
  if !bit(0)? || bit(1)? {
    return None; // frame marker must be 0b10
  }
  let profile = u8::from(bit(2)?) | u8::from(bit(3)?) << 1;
  let position = 4 + usize::from(profile == 3);
  if bit(position)? {
    // Shows a stored reference again: a display event of its own.
    return Some(Vp9Header {
      show_existing: true,
      key: false,
      show_frame: true,
    });
  }
  Some(Vp9Header {
    show_existing: false,
    key: !bit(position + 1)?,
    show_frame: bit(position + 2)?,
  })
}

/// VP9 superframe constituent ranges, per the vp9_superframe_split layout:
/// the packet ends with [marker][LE frame sizes][marker]; the marker holds
/// 0b110 in bits 7-5, (length_size-1) in bits 4-3 and (nb_frames-1) in
/// bits 2-0. None when the packet is not a well-formed superframe.
fn vp9_superframe_constituents(data: &[u8]) -> Option<Vec<(usize, usize)>> {
  let &marker = data.last()?;
  if marker & 0xe0 != 0xc0 {
    return None;
  }
  let length_size = 1 + ((marker as usize >> 3) & 0x3);
  let nb_frames = 1 + (marker as usize & 0x7);
  let idx_size = 2 + nb_frames * length_size;
  if data.len() < idx_size || data[data.len() - idx_size] != marker {
    return None;
  }
  let sizes_start = data.len() - idx_size + 1;
  let mut ranges = Vec::with_capacity(nb_frames);
  let mut offset = 0usize;
  for i in 0..nb_frames {
    let at = sizes_start + i * length_size;
    let mut size = 0usize;
    for (j, b) in data[at..at + length_size].iter().enumerate() {
      size |= (*b as usize) << (j * 8);
    }
    let end = offset.checked_add(size)?;
    if size == 0 || end > data.len() - idx_size {
      return None;
    }
    ranges.push((offset, end));
    offset = end;
  }
  Some(ranges)
}

/// Frames a chunk displays. A VP9 chunk whose constituents are all invisible (show_frame=0)
/// displays none: they are stored as references and only shown by a later show_existing_frame
/// packet. A VP9 superframe displays one per visible constituent (vp9_superframe_split makes one
/// packet of each, all with the chunk's opaque tag). Any other chunk displays one. Only VP9 is
/// parsed: its decoder (vp9.c) is the one that outputs stored references again with the
/// metadata of the packet that made them.
pub(super) fn display_event_count(codec: AVCodecID, data: &[u8]) -> u32 {
  if codec != AVCodecID::Vp9 {
    return 1;
  }
  let is_display = |frame: &[u8]| vp9_header(frame).is_none_or(|header| header.show_frame);
  match vp9_superframe_constituents(data) {
    Some(ranges) => ranges
      .iter()
      .filter(|&&(start, end)| is_display(&data[start..end]))
      .count() as u32,
    None => u32::from(is_display(data)),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Writes RBSP bits, and the NAL unit they make.
  #[derive(Default)]
  struct Bits(Vec<bool>);

  impl Bits {
    fn u(mut self, value: u32, count: u32) -> Self {
      self
        .0
        .extend((0..count).rev().map(|bit| value >> bit & 1 != 0));
      self
    }

    fn ue(self, value: u32) -> Self {
      let bits = (value + 1).ilog2();
      self.u(0, bits).u(value + 1, bits + 1)
    }

    fn nal(self, header: u8) -> Vec<u8> {
      let mut bits = self.u(1, 1).0;
      bits.resize(bits.len().next_multiple_of(8), false);
      let mut nal = vec![header];
      let mut zeros = 0;
      for byte in bits.chunks(8) {
        let byte = byte.iter().fold(0, |byte, bit| byte << 1 | u8::from(*bit));
        if zeros == 2 && byte <= 3 {
          nal.push(3);
          zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        nal.push(byte);
      }
      nal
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
    let sps = parse_h264_sps(&bits.nal(0x67)).expect("a valid SPS");
    assert_eq!((sps.width, sps.height), (320, 240));
    sps.reorder_depth
  }

  #[test]
  fn an_sps_says_how_far_the_stream_reorders() {
    // No VUI: known only where the profile or the POC type rules reordering out.
    assert_eq!(reorder_depth(sps(100, 0, 0).u(0, 1)), None);
    assert_eq!(reorder_depth(sps(77, 0, 0).u(0, 1)), None);
    assert_eq!(reorder_depth(sps(77, 0, 2).u(0, 1)), Some(0));
    assert_eq!(reorder_depth(sps(66, 0, 0).u(0, 1)), Some(0));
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
  fn real_parameter_sets_are_read() {
    // extradata of h264_p3.mp4 (two B-frames) and wpt/h264_interlaced.mp4
    let p3 = [
      0x01, 0x64, 0x00, 0x0a, 0xff, 0xe1, 0x00, 0x1d, 0x67, 0x64, 0x00, 0x0a, 0xac, 0x72, 0x04,
      0x44, 0x26, 0xc0, 0x5a, 0x86, 0x06, 0x80, 0xa0, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00,
      0x03, 0x00, 0x41, 0xe2, 0x44, 0xb0, 0x8c, 0x01, 0x00, 0x07, 0x68, 0xe8, 0x43, 0x86, 0xcb,
      0x22, 0xc0, 0xfd, 0xf8, 0xf8, 0x00,
    ];
    let sets = parse_avcc(&p3).unwrap();
    assert_eq!(sets.length_size, 4);
    assert_eq!(
      parse_h264_sps(sets.sps[0]),
      Some(H264Sps {
        width: 64,
        height: 64,
        reorder_depth: Some(2)
      })
    );
    let interlaced = [
      0x67, 0x64, 0x00, 0x15, 0xac, 0xd9, 0x41, 0x41, 0x0f, 0xcb, 0x80, 0x88, 0x00, 0x00, 0x03,
      0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xa0, 0xf8, 0xa1, 0x4c, 0xb0,
    ];
    let sps = parse_h264_sps(&interlaced).unwrap();
    assert_eq!((sps.width, sps.height), (320, 256));
  }

  #[test]
  fn truncated_input_is_not_parsed() {
    let sps = sps(100, 0, 0).u(0, 1).nal(0x67);
    // The last byte only holds the trailing bits.
    for length in 0..sps.len() - 1 {
      assert_eq!(parse_h264_sps(&sps[..length]), None, "{length} bytes");
    }
    let avcc = [
      &[1, 0x64, 0, 30, 0xff, 0xe1, 0, 4][..],
      &sps[..4],
      &[1, 0, 2, 0x68, 0xee],
    ]
    .concat();
    assert!(parse_avcc(&avcc).is_some());
    for length in 0..avcc.len() {
      assert_eq!(parse_avcc(&avcc[..length]), None, "{length} bytes");
    }
    // Lengths of 3 bytes do not exist (lengthSizeMinusOne = 2).
    let mut three = avcc;
    three[4] = 0xfe;
    assert_eq!(parse_avcc(&three), None);
  }

  #[test]
  fn hvcc_sps_are_found() {
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1;
    hvcc[21] = 0x0d; // 2-byte lengths
    hvcc[22] = 2;
    hvcc.extend_from_slice(&[0xa0, 0, 1, 0, 2, 0x40, 1]); // VPS
    hvcc.extend_from_slice(&[0xa1, 0, 1, 0, 3, 0x42, 1, 9]); // SPS
    assert_eq!(
      parse_hvcc(&hvcc),
      Some(ParameterSets {
        length_size: 2,
        sps: vec![&[0x42, 1, 9]]
      })
    );
    hvcc.pop();
    assert_eq!(parse_hvcc(&hvcc), None);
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

    // A length that reads as a start code: 1 and 256 to 511 bytes
    let mut looks_like_annexb = vec![0, 0, 1, 2];
    looks_like_annexb.resize(4 + 0x102, 0x41);
    assert!(matches!(
      to_framing(&looks_like_annexb, NalFraming::LengthPrefixed(4)),
      Cow::Borrowed(_)
    ));
    // A NAL unit too long for a 1-byte length stays as it is.
    let mut long = vec![0, 0, 1];
    long.resize(3 + 256, 0x41);
    assert_eq!(framed(&long, NalFraming::LengthPrefixed(1)), long);
  }

  #[test]
  fn h264_key_frames() {
    let key = |nals: &[&[u8]]| {
      let mut data = Vec::new();
      for nal in nals {
        data.extend_from_slice(&[0, 0, 1]);
        data.extend_from_slice(nal);
      }
      is_key_frame(AVCodecID::H264, &data, NalFraming::AnnexB)
    };
    let slice = |slice_type| Bits::default().ue(0).ue(slice_type).u(0xff, 8).nal(0x41);
    let (p, i, all_i) = (slice(5), slice(2), slice(7));
    let recovery_point = [6, 6, 1, 0xc4, 0x80];
    let user_data = [6, 5, 2, 6, 6, 0x80];
    assert_eq!(key(&[&[0x67, 1], &[0x68, 1], &[0x65, 0x88]]), Some(true));
    assert_eq!(key(&[&p]), Some(false));
    assert_eq!(key(&[&i]), Some(true));
    assert_eq!(key(&[&all_i, &all_i]), Some(true));
    assert_eq!(key(&[&i, &p]), Some(false));
    assert_eq!(key(&[&recovery_point, &p]), Some(true));
    assert_eq!(key(&[&user_data, &p]), Some(false));
    // Nothing to judge by: left to the decoder.
    assert_eq!(key(&[&[0x67, 1], &[0x68, 1]]), None);
    assert_eq!(key(&[]), None);
    assert_eq!(
      is_key_frame(
        AVCodecID::H264,
        &[0, 0, 9, 1],
        NalFraming::LengthPrefixed(2)
      ),
      None
    );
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

  #[test]
  fn key_frames_of_the_other_codecs() {
    let key = |codec, data: &[u8]| is_key_frame(codec, data, NalFraming::AnnexB);
    // IDR_W_RADL, CRA and TRAIL_R after parameter sets
    for (nal, expected) in [(19 << 1, true), (21 << 1, true), (1 << 1, false)] {
      let data = [0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, nal, 1, 0xff];
      assert_eq!(key(AVCodecID::Hevc, &data), Some(expected));
    }
    assert_eq!(key(AVCodecID::Hevc, &[0, 0, 1, 0x40, 1]), None);

    let vp8 = [0x10, 0, 0, 0x9d, 0x01, 0x2a, 64, 0, 64, 0];
    assert_eq!(key(AVCodecID::Vp8, &vp8), Some(true));
    assert_eq!(key(AVCodecID::Vp8, &vp8[..9]), Some(false));
    assert_eq!(key(AVCodecID::Vp8, &[0x10; 10]), Some(false));
    assert_eq!(key(AVCodecID::Vp8, &[0x11; 10]), Some(false));

    // frame_marker, profile, show_existing_frame, frame_type, show_frame
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_0010, 0]), Some(true));
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_0110, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_1000, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0b1011_0001, 0]), Some(true));
    assert_eq!(key(AVCodecID::Vp9, &[0b1011_0010, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0]), Some(false));

    // temporal delimiter, sequence header, then a frame: KEY_FRAME, INTER_FRAME, shown again
    for (first, expected) in [(0x10, true), (0x30, false), (0x80, false)] {
      let data = [0x12, 0, 0x0a, 2, 0, 0, 0x32, 1, first];
      assert_eq!(key(AVCodecID::Av1, &data), Some(expected));
    }
    assert_eq!(key(AVCodecID::Av1, &[0x0a, 2, 0x18, 0]), Some(true));
    // Cut short, without a frame, and a VP8 key frame
    assert_eq!(key(AVCodecID::Av1, &[0x12, 0, 0x32, 9, 0x10]), Some(false));
    assert_eq!(key(AVCodecID::Av1, &[0x12, 0, 0x0a, 2, 0, 0]), Some(false));
    assert_eq!(key(AVCodecID::Av1, &vp8), Some(false));
  }

  #[test]
  fn vp9_display_events() {
    let count = |data: &[u8]| display_event_count(AVCodecID::Vp9, data);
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
    assert_eq!(display_event_count(AVCodecID::Vp8, &[hidden]), 1);
  }
}
