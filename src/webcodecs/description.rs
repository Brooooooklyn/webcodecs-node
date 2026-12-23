//! Builds the `description` of a decoder config: the avcC, hvcC and av1C records of ISO/IEC
//! 14496-15 and the AV1 ISOBMFF binding, from the parameter sets an encoder returns.

/// MSB-first bit reader over a parameter set.
struct BitReader<'a> {
  data: &'a [u8],
  position: usize,
}

impl<'a> BitReader<'a> {
  fn new(data: &'a [u8]) -> Self {
    Self { data, position: 0 }
  }

  fn bits(&mut self, count: usize) -> Option<u32> {
    let mut value = 0;
    for _ in 0..count {
      let byte = self.data.get(self.position / 8)?;
      value = value << 1 | u32::from(byte >> (7 - self.position % 8) & 1);
      self.position += 1;
    }
    Some(value)
  }

  fn flag(&mut self) -> Option<bool> {
    self.bits(1).map(|bit| bit == 1)
  }

  fn skip(&mut self, count: usize) {
    self.position += count;
  }

  /// Exp-Golomb code, ue(v) in H.264 and HEVC and uvlc() in AV1.
  fn unsigned_golomb(&mut self) -> Option<u32> {
    let mut zeros = 0;
    while !self.flag()? {
      zeros += 1;
      if zeros > 31 {
        return None;
      }
    }
    Some((1 << zeros) - 1 + self.bits(zeros)?)
  }
}

/// The NAL units of an Annex B byte stream, without start codes and the zeros before them.
fn annexb_nal_units(data: &[u8]) -> Vec<&[u8]> {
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
  let units = starts.iter().zip(ends).map(|(&start, end)| {
    let unit = &data[start..end];
    let zeros = unit.iter().rev().take_while(|byte| **byte == 0).count();
    &unit[..unit.len() - zeros]
  });
  units.filter(|unit| !unit.is_empty()).collect()
}

/// The payload of a NAL unit without its emulation prevention bytes.
fn unescape(unit: &[u8]) -> Vec<u8> {
  let mut payload = Vec::with_capacity(unit.len());
  let mut zeros = 0;
  for &byte in unit {
    if zeros >= 2 && byte == 3 {
      zeros = 0;
      continue;
    }
    zeros = if byte == 0 { zeros + 1 } else { 0 };
    payload.push(byte);
  }
  payload
}

/// Replace the start codes of an Annex B access unit by 4-byte lengths.
pub fn convert_annexb_to_length_prefixed(data: &[u8]) -> Vec<u8> {
  let mut result = Vec::with_capacity(data.len() + 16);
  for unit in annexb_nal_units(data) {
    result.extend((unit.len() as u32).to_be_bytes());
    result.extend(unit);
  }
  result
}

/// Append the units, each behind its 16-bit length.
fn push_units(record: &mut Vec<u8>, units: &[&[u8]]) {
  for unit in units {
    record.extend((unit.len() as u16).to_be_bytes());
    record.extend(*unit);
  }
}

struct SampleFormat {
  chroma_format_idc: u8,
  luma_depth_minus8: u8,
  chroma_depth_minus8: u8,
}

/// The sample format in an SPS, which only the high profiles write.
fn h264_sample_format(sps: &[u8]) -> Option<SampleFormat> {
  let payload = unescape(sps);
  let mut reader = BitReader::new(&payload);
  reader.skip(32);
  reader.unsigned_golomb()?;
  let chroma_format_idc = reader.unsigned_golomb()? as u8;
  if chroma_format_idc == 3 {
    reader.skip(1);
  }
  Some(SampleFormat {
    chroma_format_idc,
    luma_depth_minus8: reader.unsigned_golomb()? as u8,
    chroma_depth_minus8: reader.unsigned_golomb()? as u8,
  })
}

/// Build an AVCDecoderConfigurationRecord from Annex B parameter sets.
pub fn convert_annexb_extradata_to_avcc(data: &[u8]) -> Option<Vec<u8>> {
  let units = annexb_nal_units(data);
  let of_type = |wanted: u8| -> Vec<&[u8]> {
    let found = units.iter().filter(|unit| unit[0] & 0x1f == wanted);
    found.copied().collect()
  };
  let mut sps = of_type(7);
  let mut pps = of_type(8);
  sps.truncate(31);
  pps.truncate(255);
  let &[_, profile, compatibility, level, ..] = *sps.first()? else {
    return None;
  };
  if pps.is_empty() {
    return None;
  }

  let mut record = vec![1, profile, compatibility, level, 0xff];
  record.push(0xe0 | sps.len() as u8);
  push_units(&mut record, &sps);
  record.push(pps.len() as u8);
  push_units(&mut record, &pps);
  if !matches!(profile, 66 | 77 | 88) {
    let format = h264_sample_format(sps[0])?;
    record.extend([
      0xfc | format.chroma_format_idc,
      0xf8 | format.luma_depth_minus8,
      0xf8 | format.chroma_depth_minus8,
    ]);
    // No SPS extensions; only auxiliary pictures have them.
    record.push(0);
  }
  Some(record)
}

/// Build an HEVCDecoderConfigurationRecord from Annex B parameter sets.
pub fn convert_annexb_extradata_to_hvcc(data: &[u8]) -> Option<Vec<u8>> {
  hvcc_record(data, true)
}

/// `complete` promises that the samples hold no parameter sets.
fn hvcc_record(data: &[u8], complete: bool) -> Option<Vec<u8>> {
  let units = annexb_nal_units(data);
  let of_type = |wanted: u8| -> Vec<&[u8]> {
    let found = units.iter().filter(|unit| unit[0] >> 1 & 0x3f == wanted);
    found.copied().collect()
  };
  let (vps, sps, pps) = (of_type(32), of_type(33), of_type(34));
  if pps.is_empty() {
    return None;
  }

  let payload = unescape(sps.first()?);
  let mut reader = BitReader::new(&payload);
  // NAL header and sps_video_parameter_set_id
  reader.skip(20);
  let sub_layers_minus1 = reader.bits(3)? as usize;
  let id_nesting = reader.bits(1)? as u8;
  // Profile, tier, compatibility and constraint flags, level: 12 bytes, as in the record.
  let profile_tier_level = payload.get(3..15)?;
  reader.skip(96);
  let sub_layer_flags: Vec<(bool, bool)> = (0..sub_layers_minus1)
    .map(|_| Some((reader.flag()?, reader.flag()?)))
    .collect::<Option<_>>()?;
  if sub_layers_minus1 > 0 {
    reader.skip(2 * (8 - sub_layers_minus1));
  }
  for (has_profile, has_level) in sub_layer_flags {
    reader.skip(88 * usize::from(has_profile) + 8 * usize::from(has_level));
  }
  reader.unsigned_golomb()?;
  let chroma_format_idc = reader.unsigned_golomb()? as u8;
  if chroma_format_idc == 3 {
    reader.skip(1);
  }
  reader.unsigned_golomb()?;
  reader.unsigned_golomb()?;
  if reader.flag()? {
    for _ in 0..4 {
      reader.unsigned_golomb()?;
    }
  }
  let luma_depth_minus8 = reader.unsigned_golomb()? as u8;
  let chroma_depth_minus8 = reader.unsigned_golomb()? as u8;

  let mut record = vec![1];
  record.extend(profile_tier_level);
  // Spatial segmentation and parallelism are unknown, which is 0.
  record.extend([0xf0, 0, 0xfc]);
  record.push(0xfc | chroma_format_idc);
  record.push(0xf8 | luma_depth_minus8);
  record.push(0xf8 | chroma_depth_minus8);
  // Unknown average and constant frame rate; 4-byte lengths.
  record.extend([0, 0]);
  record.push((sub_layers_minus1 as u8 + 1) << 3 | id_nesting << 2 | 3);
  let arrays = [(32, vps), (33, sps), (34, pps)];
  let arrays = arrays.iter().filter(|(_, units)| !units.is_empty());
  record.push(arrays.clone().count() as u8);
  for (nal_type, units) in arrays {
    record.push(u8::from(complete) << 7 | nal_type);
    record.extend((units.len() as u16).to_be_bytes());
    push_units(&mut record, units);
  }
  Some(record)
}

/// Whether H.264 or HEVC extradata is already a configuration record, which starts with its
/// version. Annex B data starts with a zero.
pub fn is_configuration_record(extradata: &[u8]) -> bool {
  extradata.first() == Some(&1)
}

/// The avcC record for the extradata of an encoder, or for a key frame that brings its own
/// parameter sets.
pub fn avcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  match extradata {
    Some(record) if is_configuration_record(record) => Some(record.to_vec()),
    Some(extradata) => convert_annexb_extradata_to_avcc(extradata),
    None => convert_annexb_extradata_to_avcc(key_frame),
  }
}

/// The hvcC record, from the same sources as `avcc`.
pub fn hvcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  match extradata {
    Some(record) if is_configuration_record(record) => Some(record.to_vec()),
    Some(extradata) => convert_annexb_extradata_to_hvcc(extradata),
    None => hvcc_record(key_frame, false),
  }
}

fn leb128(data: &[u8]) -> Option<(usize, usize)> {
  let mut value = 0;
  for (index, byte) in data.iter().take(8).enumerate() {
    value |= usize::from(byte & 0x7f) << (index * 7);
    if byte & 0x80 == 0 {
      return Some((value, index + 1));
    }
  }
  None
}

/// The first sequence header OBU: all its bytes and where its payload starts.
fn sequence_header_obu(mut data: &[u8]) -> Option<(&[u8], usize)> {
  while let Some(&header) = data.first() {
    let mut start = if header & 4 != 0 { 2 } else { 1 };
    let mut size = data.len().checked_sub(start)?;
    if header & 2 != 0 {
      let (value, length) = leb128(&data[start..])?;
      start += length;
      size = value;
    }
    let end = start.checked_add(size)?;
    if header >> 3 & 0xf == 1 {
      return Some((data.get(..end)?, start));
    }
    data = data.get(end..)?;
  }
  None
}

/// Bytes 1 and 2 of the av1C record, read from a sequence header (AV1 specification 5.5).
fn av1_configuration(payload: &[u8]) -> Option<[u8; 2]> {
  let mut reader = BitReader::new(payload);
  let profile = reader.bits(3)? as u8;
  reader.skip(1);
  let reduced = reader.flag()?;
  let (level, tier) = if reduced {
    (reader.bits(5)? as u8, 0)
  } else {
    av1_operating_points(&mut reader)?
  };

  let width_bits = reader.bits(4)? as usize + 1;
  let height_bits = reader.bits(4)? as usize + 1;
  reader.skip(width_bits + height_bits);
  if !reduced && reader.flag()? {
    reader.skip(7);
  }
  // Superblock size, filter intra, intra edge filter
  reader.skip(3);
  if !reduced {
    // Compound tools, warped motion, dual filter
    reader.skip(4);
    let order_hint = reader.flag()?;
    if order_hint {
      reader.skip(2);
    }
    let screen_content_tools = reader.flag()? || reader.flag()?;
    if screen_content_tools && !reader.flag()? {
      reader.skip(1);
    }
    if order_hint {
      reader.skip(3);
    }
  }
  // Superres, CDEF, loop restoration
  reader.skip(3);

  let high_bitdepth = reader.flag()?;
  let twelve_bit = profile == 2 && high_bitdepth && reader.flag()?;
  let monochrome = profile != 1 && reader.flag()?;
  let color = if reader.flag()? {
    [reader.bits(8)?, reader.bits(8)?, reader.bits(8)?]
  } else {
    [2, 2, 2]
  };
  const SRGB: [u32; 3] = [1, 13, 0];
  let (subsampling_x, subsampling_y) = if monochrome {
    (true, true)
  } else if color == SRGB {
    (false, false)
  } else {
    // Range
    reader.skip(1);
    match profile {
      0 => (true, true),
      1 => (false, false),
      _ if twelve_bit => {
        let x = reader.flag()?;
        (x, x && reader.flag()?)
      }
      _ => (true, false),
    }
  };
  let position = if !monochrome && subsampling_x && subsampling_y {
    reader.bits(2)? as u8
  } else {
    0
  };
  let flags = [
    tier == 1,
    high_bitdepth,
    twelve_bit,
    monochrome,
    subsampling_x,
    subsampling_y,
  ];
  let flags = flags
    .iter()
    .fold(0, |byte, flag| byte << 1 | u8::from(*flag));
  Some([profile << 5 | level, flags << 2 | position])
}

/// Read up to the end of the operating points. Returns the level and tier of the first.
fn av1_operating_points(reader: &mut BitReader) -> Option<(u8, u8)> {
  let mut delay_bits = None;
  if reader.flag()? {
    reader.skip(64);
    if reader.flag()? {
      reader.unsigned_golomb()?;
    }
    if reader.flag()? {
      delay_bits = Some(reader.bits(5)? as usize + 1);
      reader.skip(42);
    }
  }
  let has_display_delay = reader.flag()?;
  let mut first = None;
  for _ in 0..=reader.bits(5)? {
    reader.skip(12);
    let level = reader.bits(5)? as u8;
    let tier = if level > 7 { reader.bits(1)? as u8 } else { 0 };
    if let Some(bits) = delay_bits
      && reader.flag()?
    {
      reader.skip(2 * bits + 1);
    }
    if has_display_delay && reader.flag()? {
      reader.skip(4);
    }
    first.get_or_insert((level, tier));
  }
  first
}

/// Build an AV1CodecConfigurationRecord from OBUs. The record itself is returned as it is.
pub fn convert_obu_extradata_to_av1c(data: &[u8]) -> Option<Vec<u8>> {
  // Marker and version; as an OBU header this byte would have the forbidden bit set.
  if data.first() == Some(&0x81) && data.len() >= 4 {
    return Some(data.to_vec());
  }
  let (obu, start) = sequence_header_obu(data)?;
  let [profile_level, format] = av1_configuration(&obu[start..])?;
  let mut record = vec![0x81, profile_level, format, 0];
  record.extend(obu);
  Some(record)
}

#[cfg(test)]
mod tests {
  use std::ffi::{c_int, c_void};
  use std::ptr;

  use super::*;
  use crate::codec::Frame;
  use crate::codec::encoder::{
    Chroma, EncoderCandidate, EncoderPlan, EncoderSession, FrameParams, LevelVariant, VideoCodec,
    VideoEncoderSettings, test_settings,
  };

  // The writers of FFmpeg's MP4 muxer.
  unsafe extern "C" {
    fn avio_open_dyn_buf(context: *mut *mut c_void) -> c_int;
    fn avio_close_dyn_buf(context: *mut c_void, buffer: *mut *mut u8) -> c_int;
    fn av_free(pointer: *mut c_void);
    fn ff_isom_write_avcc(context: *mut c_void, data: *const u8, size: c_int) -> c_int;
    fn ff_isom_write_hvcc(
      context: *mut c_void,
      data: *const u8,
      size: c_int,
      complete: c_int,
      log: *mut c_void,
    ) -> c_int;
    fn ff_isom_write_av1c(
      context: *mut c_void,
      data: *const u8,
      size: c_int,
      write_sequence_header: c_int,
    ) -> c_int;
  }

  fn ffmpeg_record(codec: VideoCodec, data: &[u8]) -> Vec<u8> {
    unsafe {
      let mut context = ptr::null_mut();
      assert_eq!(avio_open_dyn_buf(&mut context), 0);
      let (data, size) = (data.as_ptr(), data.len() as c_int);
      let result = match codec {
        VideoCodec::H264 => ff_isom_write_avcc(context, data, size),
        VideoCodec::Hevc => ff_isom_write_hvcc(context, data, size, 1, ptr::null_mut()),
        _ => ff_isom_write_av1c(context, data, size, 1),
      };
      assert!(result >= 0);
      let mut buffer = ptr::null_mut();
      let size = avio_close_dyn_buf(context, &mut buffer);
      let record = std::slice::from_raw_parts(buffer, size as usize).to_vec();
      av_free(buffer.cast());
      record
    }
  }

  /// The first packet and the extradata of an encoder.
  fn encode(settings: VideoEncoderSettings) -> (Vec<u8>, Option<Vec<u8>>) {
    let mut frame =
      Frame::new_video(settings.width, settings.height, settings.pixel_format()).unwrap();
    for plane in 0..3 {
      frame.plane_data_mut(plane).unwrap().fill(0);
    }
    let mut session = EncoderSession::new(EncoderPlan {
      software: EncoderCandidate::software(&settings).unwrap(),
      hardware: None,
      settings,
    });
    let mut packets = Vec::new();
    session
      .encode(&frame, FrameParams::default(), &mut packets)
      .unwrap();
    session.flush(&mut packets).unwrap();
    let data = packets[0].packet.as_slice().to_vec();
    (data, packets[0].stream.extradata.clone())
  }

  fn settings(
    codec: VideoCodec,
    profile: u8,
    bit_depth: u8,
    chroma: Chroma,
  ) -> VideoEncoderSettings {
    VideoEncoderSettings {
      profile,
      bit_depth,
      chroma,
      global_header: true,
      ..test_settings(codec)
    }
  }

  #[test]
  fn records_match_the_ones_of_ffmpeg() {
    use Chroma::{Yuv420, Yuv422, Yuv444};
    use VideoCodec::{Av1, H264, Hevc};
    for (codec, profile, bit_depth, chroma) in [
      (H264, 66, 8, Yuv420),
      (H264, 77, 8, Yuv420),
      (H264, 100, 8, Yuv420),
      (H264, 110, 10, Yuv420),
      (H264, 122, 10, Yuv422),
      (H264, 244, 8, Yuv444),
      (Hevc, 1, 8, Yuv420),
      (Hevc, 2, 10, Yuv420),
      (Hevc, 4, 8, Yuv444),
      (Hevc, 4, 10, Yuv422),
      (Hevc, 4, 12, Yuv420),
      (Av1, 0, 8, Yuv420),
      (Av1, 0, 10, Yuv420),
      (Av1, 1, 8, Yuv444),
      (Av1, 1, 10, Yuv444),
      (Av1, 2, 8, Yuv422),
      (Av1, 2, 12, Yuv420),
      (Av1, 2, 12, Yuv422),
      (Av1, 2, 12, Yuv444),
    ] {
      let label = format!("{codec:?} {profile} {bit_depth} {chroma:?}");
      let (key_frame, extradata) = encode(settings(codec, profile, bit_depth, chroma));
      let extradata = match codec {
        // rav1e has it only in the key frame.
        Av1 => extradata.unwrap_or_else(|| key_frame.clone()),
        _ => extradata.expect("a global header"),
      };
      let record = match codec {
        H264 => avcc(Some(&extradata), &key_frame),
        Hevc => hvcc(Some(&extradata), &key_frame),
        _ => convert_obu_extradata_to_av1c(&extradata),
      }
      .expect(&label);
      let mut expected = ffmpeg_record(codec, &extradata);
      if codec == Hevc {
        // x265 puts its version message next to the parameter sets, and FFmpeg takes it along.
        expected.truncate(record.len());
        expected[22] = 3;
      }
      assert_eq!(record, expected, "{label}");
      // The record of a record is itself.
      let again = match codec {
        H264 => avcc(Some(&record), &key_frame),
        Hevc => hvcc(Some(&record), &key_frame),
        _ => convert_obu_extradata_to_av1c(&record),
      };
      assert_eq!(again, Some(record), "{label}");
    }
  }

  #[test]
  fn parameter_sets_inside_a_key_frame() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
      let (outside, extradata) = encode(VideoEncoderSettings {
        global_header: true,
        ..test_settings(codec)
      });
      let (inside, _) = encode(test_settings(codec));
      assert!(inside.len() > outside.len());
      if codec == VideoCodec::H264 {
        assert_eq!(avcc(None, &inside), avcc(extradata.as_deref(), &outside));
        assert_eq!(avcc(None, &outside), None);
      } else {
        let mut record = hvcc(extradata.as_deref(), &outside).unwrap();
        // The three arrays are no longer complete: the sets are in the stream.
        let mut position = 23;
        for _ in 0..3 {
          record[position] &= 0x3f;
          position += 5
            + usize::from(u16::from_be_bytes([
              record[position + 3],
              record[position + 4],
            ]));
        }
        assert_eq!(hvcc(None, &inside), Some(record));
        assert_eq!(hvcc(None, &outside), None);
      }
    }
    let (key_frame, extradata) = encode(settings(VideoCodec::Av1, 0, 8, Chroma::Yuv420));
    assert_eq!(
      convert_obu_extradata_to_av1c(&key_frame),
      convert_obu_extradata_to_av1c(extradata.as_ref().unwrap_or(&key_frame))
    );
  }

  #[test]
  fn records_keep_the_level() {
    let (_, extradata) = encode(VideoEncoderSettings {
      level: Some(41),
      ..settings(VideoCodec::H264, 100, 8, Chroma::Yuv420)
    });
    assert_eq!(avcc(extradata.as_deref(), &[]).unwrap()[3], 41);
    let (_, extradata) = encode(VideoEncoderSettings {
      level: Some(150),
      level_variant: LevelVariant::HevcHighTier,
      ..settings(VideoCodec::Hevc, 1, 8, Chroma::Yuv420)
    });
    let record = hvcc(extradata.as_deref(), &[]).unwrap();
    // x265 raises the tier only for rates that need it.
    assert_eq!((record[1], record[12]), (0x01, 150));
  }

  #[test]
  fn start_codes_become_lengths() {
    let stream = [
      0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 0, 0, 3, 0, 0, 0, 0, 1, 0x65, 2, 3, 0, 0,
    ];
    let expected = [
      0, 0, 0, 2, 0x67, 1, 0, 0, 0, 4, 0x68, 0, 0, 3, 0, 0, 0, 3, 0x65, 2, 3,
    ];
    assert_eq!(convert_annexb_to_length_prefixed(&stream), expected);
    assert!(convert_annexb_to_length_prefixed(&[]).is_empty());
  }

  #[test]
  fn broken_parameter_sets_give_no_record() {
    let (_, extradata) = encode(settings(VideoCodec::Hevc, 1, 8, Chroma::Yuv420));
    let hevc = extradata.unwrap();
    let (_, extradata) = encode(settings(VideoCodec::H264, 100, 8, Chroma::Yuv420));
    let h264 = extradata.unwrap();
    let (key_frame, extradata) = encode(settings(VideoCodec::Av1, 0, 8, Chroma::Yuv420));
    let av1 = extradata.unwrap_or(key_frame);
    for length in 0..hevc.len().max(h264.len()).max(av1.len()) {
      // Some prefixes are whole sets. What matters is that none panics.
      let _ = avcc(Some(&h264[..length.min(h264.len())]), &[]);
      let _ = hvcc(Some(&hevc[..length.min(hevc.len())]), &[]);
      let _ = convert_obu_extradata_to_av1c(&av1[..length.min(av1.len())]);
    }
    assert_eq!(avcc(Some(&[0, 0, 1, 0x67]), &[]), None);
    assert_eq!(avcc(None, &[]), None);
    assert_eq!(hvcc(None, &[0, 0, 1, 0x42, 1, 1]), None);
    assert_eq!(convert_obu_extradata_to_av1c(&[0x0a, 0xff]), None);
  }
}
