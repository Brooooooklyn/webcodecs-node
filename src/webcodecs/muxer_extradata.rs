//! The codec description of a muxer's track.
//!
//! FFmpeg's muxers need it as "extradata" before the first packet. In WebCodecs
//! it is the `description` of the decoder config, which for several codecs is
//! not there: then the first key chunk, or the config itself, has what a
//! decoder needs.

use crate::ffi::AVCodecID;
use crate::webcodecs::container_codec::FLAC_STREAMINFO_LEN;

/// Sampling rates in the order that an AAC AudioSpecificConfig numbers them
const AAC_SAMPLE_RATES: [u32; 13] = [
  96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
  7_350,
];

/// The extradata of a video track, or `None` when the codec has none.
///
/// `description` comes from the track or chunk config, `first_chunk` is the
/// first chunk of the track.
pub fn video_extradata(
  codec_id: AVCodecID,
  description: Option<&[u8]>,
  first_chunk: &[u8],
) -> Result<Option<Vec<u8>>, String> {
  match codec_id {
    AVCodecID::H264 => {
      avc_extradata(codec_id, "H.264", "avcC", 7, description, first_chunk).map(Some)
    }
    AVCodecID::Hevc => {
      avc_extradata(codec_id, "HEVC", "hvcC", 23, description, first_chunk).map(Some)
    }
    AVCodecID::Av1 => av1_extradata(description, first_chunk).map(Some),
    // Their registrations define no description
    AVCodecID::Vp8 | AVCodecID::Vp9 => Ok(None),
    _ => Ok(description.map(<[u8]>::to_vec)),
  }
}

/// `min_len`: the length of a record with nothing optional in it.
fn avc_extradata(
  codec_id: AVCodecID,
  codec: &str,
  record: &str,
  min_len: usize,
  description: Option<&[u8]>,
  first_chunk: &[u8],
) -> Result<Vec<u8>, String> {
  match description {
    Some([1, ..]) if first_chunk.starts_with(&[0, 0, 0, 1]) => Err(format!(
      "The {codec} chunk looks like Annex B (start code), but the track description says length-prefixed NAL units"
    )),
    // Version 0 is in old HEVC files
    Some(data) if data.len() >= min_len && data[0] <= 1 || is_annexb(data) => Ok(data.to_vec()),
    Some(_) => Err(format!("The {codec} description is not an {record} record")),
    None => parameter_sets(codec_id, first_chunk).ok_or_else(|| {
      format!(
        "The {codec} track has no description, and its first chunk is not an Annex B key frame with parameter sets"
      )
    }),
  }
}

/// A sequence header, of which FFmpeg makes the av1C record. Better than a
/// record from outside, whose first four bytes only repeat what the sequence
/// header says, and may be wrong.
fn av1_extradata(description: Option<&[u8]>, first_chunk: &[u8]) -> Result<Vec<u8>, String> {
  let record = description.filter(|data| is_av1c(data));
  if description.is_some() && record.is_none() {
    return Err("The AV1 description is not an av1C record".to_string());
  }
  record
    .and_then(|data| sequence_header(&data[4..]))
    .or_else(|| sequence_header(first_chunk))
    // The sequence header is optional in the record
    .or(record)
    .map(<[u8]>::to_vec)
    .ok_or_else(|| {
      "The AV1 track has no description, and its first chunk has no sequence header".to_string()
    })
}

/// Marker and version, then three bytes before the configuration OBUs
pub fn is_av1c(data: &[u8]) -> bool {
  data.len() >= 4 && data[0] == 0x81
}

fn is_annexb(data: &[u8]) -> bool {
  data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// The SPS and PPS (and VPS) of an Annex B access unit, in Annex B form.
fn parameter_sets(codec_id: AVCodecID, access_unit: &[u8]) -> Option<Vec<u8>> {
  if !is_annexb(access_unit) {
    return None;
  }
  let is_h264 = codec_id == AVCodecID::H264;
  let needed: &[u8] = if is_h264 { &[7, 8] } else { &[32, 33, 34] };
  let mut found = 0u8;
  let mut sets = Vec::new();
  for nal in annexb_nal_units(access_unit) {
    let header = *nal.first()?;
    let nal_type = if is_h264 {
      header & 0x1F
    } else {
      header >> 1 & 0x3F
    };
    if let Some(i) = needed.iter().position(|&wanted| wanted == nal_type) {
      found |= 1 << i;
      sets.extend_from_slice(&[0, 0, 0, 1]);
      sets.extend_from_slice(nal);
    }
  }
  (found.count_ones() as usize == needed.len()).then_some(sets)
}

/// The NAL units between the start codes of `data`, without trailing zeros.
fn annexb_nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
  let mut rest = next_nal_unit(data);
  std::iter::from_fn(move || {
    let nal = rest?;
    let end = nal
      .windows(3)
      .position(|w| w == [0, 0, 1])
      .unwrap_or(nal.len());
    rest = next_nal_unit(&nal[end..]);
    let len = nal[..end]
      .iter()
      .rposition(|&byte| byte != 0)
      .map_or(0, |i| i + 1);
    Some(&nal[..len])
  })
  .filter(|nal| !nal.is_empty())
}

/// What follows the first start code.
fn next_nal_unit(data: &[u8]) -> Option<&[u8]> {
  let start = data.windows(3).position(|w| w == [0, 0, 1])?;
  data.get(start + 3..)
}

/// The first sequence header OBU in a series of OBUs, with its header.
fn sequence_header(mut data: &[u8]) -> Option<&[u8]> {
  const OBU_SEQUENCE_HEADER: u8 = 1;
  while let Some(&header) = data.first() {
    let has_extension = header & 0b100 != 0;
    let has_size = header & 0b10 != 0;
    // The forbidden bit is set, or the end is not known
    if header & 0x80 != 0 || !has_size {
      return None;
    }
    let size_at = 1 + usize::from(has_extension);
    let (size, size_len) = leb128(data.get(size_at..)?)?;
    let end = (size_at + size_len).checked_add(size)?;
    let obu = data.get(..end)?;
    if header >> 3 & 0b1111 == OBU_SEQUENCE_HEADER {
      return Some(obu);
    }
    data = &data[end..];
  }
  None
}

/// An AV1 leb128 value that fits 32 bits, and its length.
fn leb128(data: &[u8]) -> Option<(usize, usize)> {
  let mut value = 0u64;
  for (i, &byte) in data.iter().take(8).enumerate() {
    value |= u64::from(byte & 0x7F) << (i * 7);
    if byte & 0x80 == 0 {
      let value = u32::try_from(value).ok()?;
      return Some((usize::try_from(value).ok()?, i + 1));
    }
  }
  None
}

/// What the config of an audio track says
pub struct AudioTrackParameters<'a> {
  pub codec_id: AVCodecID,
  pub codec: &'a str,
  pub sample_rate: u32,
  pub channels: u32,
}

/// The extradata of an audio track, or `None` when the codec has none.
pub fn audio_extradata(
  track: &AudioTrackParameters,
  description: Option<&[u8]>,
  first_chunk: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, String> {
  match track.codec_id {
    AVCodecID::Aac => match description {
      Some(data) => Ok(Some(data.to_vec())),
      // Without a description the chunks are ADTS frames, which say it
      None => first_chunk
        .and_then(adts_config)
        .or_else(|| aac_config(track))
        .map(|config| Some(config.to_vec()))
        .ok_or_else(|| "The AAC track needs a description (AudioSpecificConfig)".to_string()),
    },
    AVCodecID::Opus => match description {
      Some(data) if data.starts_with(b"OpusHead") => Ok(Some(data.to_vec())),
      Some(_) => Err("The Opus description is not an OpusHead identification header".to_string()),
      None => opus_head(track).map(Some),
    },
    AVCodecID::Flac => {
      let info = description.ok_or("The FLAC track needs a description (fLaC and STREAMINFO)")?;
      flac_stream_info(info)
        .map(|info| Some(info.to_vec()))
        .ok_or_else(|| "The FLAC description has no STREAMINFO block".to_string())
    }
    AVCodecID::Vorbis => description
      .map(|data| Some(data.to_vec()))
      .ok_or_else(|| "The Vorbis track needs a description (its three headers)".to_string()),
    AVCodecID::Mp3 | AVCodecID::Ac3 => Ok(None),
    _ => Ok(description.map(<[u8]>::to_vec)),
  }
}

/// The length of the ADTS header that `chunk` starts with, if it is an ADTS frame.
pub fn adts_header_len(chunk: &[u8]) -> Option<usize> {
  // syncword, then the MPEG version, then a layer that is always 0
  if chunk.len() < 7 || chunk[0] != 0xFF || chunk[1] & 0xF6 != 0xF0 {
    return None;
  }
  let has_crc = chunk[1] & 1 == 0;
  let frame_len =
    usize::from(chunk[3] & 0b11) << 11 | usize::from(chunk[4]) << 3 | usize::from(chunk[5] >> 5);
  (frame_len == chunk.len()).then_some(if has_crc { 9 } else { 7 })
}

/// The AudioSpecificConfig that an ADTS header stands for.
fn adts_config(chunk: &[u8]) -> Option<[u8; 2]> {
  adts_header_len(chunk)?;
  let object_type = (chunk[2] >> 6) + 1;
  let rate_index = chunk[2] >> 2 & 0b1111;
  let channels = (chunk[2] & 1) << 2 | chunk[3] >> 6;
  Some(audio_specific_config(object_type, rate_index, channels))
}

/// The AudioSpecificConfig of raw AAC, as far as the track config tells it.
fn aac_config(track: &AudioTrackParameters) -> Option<[u8; 2]> {
  let object_type = match track.codec.rsplit('.').next()?.parse().ok() {
    None | Some(2) => 2,
    Some(object_type @ (1 | 3 | 4)) => object_type,
    // SBR and the later object types need more than two bytes
    Some(_) => return None,
  };
  let rate_index = AAC_SAMPLE_RATES
    .iter()
    .position(|&rate| rate == track.sample_rate)?;
  let channels = match track.channels {
    8 => 7,
    channels @ 1..=6 => channels as u8,
    _ => return None,
  };
  Some(audio_specific_config(
    object_type,
    rate_index as u8,
    channels,
  ))
}

fn audio_specific_config(object_type: u8, rate_index: u8, channels: u8) -> [u8; 2] {
  [
    object_type << 3 | rate_index >> 1,
    rate_index << 7 | channels << 3,
  ]
}

/// The identification header of an Opus stream that came without one: channel
/// mapping family 0, and nothing to skip, since nobody said how much.
fn opus_head(track: &AudioTrackParameters) -> Result<Vec<u8>, String> {
  let channels = match track.channels {
    channels @ 1..=2 => channels as u8,
    _ => return Err("Opus with more than 2 channels needs a description (OpusHead)".to_string()),
  };
  let mut head = b"OpusHead\x01".to_vec();
  head.push(channels);
  head.extend_from_slice(&0u16.to_le_bytes()); // pre-skip
  head.extend_from_slice(&track.sample_rate.to_le_bytes());
  head.extend_from_slice(&0u16.to_le_bytes()); // output gain
  head.push(0); // mapping family
  Ok(head)
}

/// The STREAMINFO block of a FLAC description, with or without the `fLaC`
/// marker and the block header before it.
fn flac_stream_info(description: &[u8]) -> Option<&[u8]> {
  if description.len() == FLAC_STREAMINFO_LEN {
    return Some(description);
  }
  let blocks = description.strip_prefix(b"fLaC")?;
  // STREAMINFO is block type 0 and always comes first
  if blocks.first()? & 0x7F != 0 {
    return None;
  }
  blocks.get(4..4 + FLAC_STREAMINFO_LEN)
}

/// Whether a file cannot say what the codec is set up for without a description.
pub fn needs_description(codec_id: AVCodecID) -> bool {
  matches!(
    codec_id,
    AVCodecID::H264
      | AVCodecID::Hevc
      | AVCodecID::Av1
      | AVCodecID::Aac
      | AVCodecID::Opus
      | AVCodecID::Flac
      | AVCodecID::Vorbis
      | AVCodecID::Alac
  )
}

/// Whether a decoder set up with `old` can go on with chunks for `new`.
pub fn same_configuration(codec_id: AVCodecID, old: Option<&[u8]>, new: Option<&[u8]>) -> bool {
  match (codec_id, old, new) {
    (_, _, None) => true,
    // Sample rate, channels and bit depth. The rest are statistics, which an
    // encoder only knows at the end.
    (AVCodecID::Flac, Some(old), Some(new)) => {
      old.get(10..14).map(rate_and_format) == new.get(10..14).map(rate_and_format)
    }
    // In the chunk itself, before every key frame
    (AVCodecID::Av1, ..) => true,
    (_, old, new) => old == new,
  }
}

/// The 28 bits of STREAMINFO that describe the samples
fn rate_and_format(bytes: &[u8]) -> [u8; 4] {
  [bytes[0], bytes[1], bytes[2], bytes[3] & 0xF0]
}

#[cfg(test)]
mod tests {
  use super::*;

  const SPS: &[u8] = &[0x67, 0x42, 0x00, 0x1F, 0xAB];
  const PPS: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
  const IDR: &[u8] = &[0x65, 0x88, 0x84];

  fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    let mut data = Vec::new();
    for (i, nal) in nals.iter().enumerate() {
      // both start codes are common
      data.extend_from_slice(if i % 2 == 0 {
        &[0, 0, 0, 1]
      } else {
        &[0, 0, 1]
      });
      data.extend_from_slice(nal);
    }
    data
  }

  fn track(
    codec_id: AVCodecID,
    codec: &str,
    sample_rate: u32,
    channels: u32,
  ) -> AudioTrackParameters<'_> {
    AudioTrackParameters {
      codec_id,
      codec,
      sample_rate,
      channels,
    }
  }

  #[test]
  fn h264_parameter_sets_come_from_the_first_key_chunk() {
    let chunk = annexb(&[&[0x09, 0xF0], SPS, PPS, IDR]);
    let extradata = video_extradata(AVCodecID::H264, None, &chunk).unwrap();
    let expected = [&[0, 0, 0, 1], SPS, &[0, 0, 0, 1], PPS].concat();
    assert_eq!(extradata, Some(expected));

    // no PPS, no key frame, or length-prefixed
    for chunk in [
      annexb(&[SPS, IDR]),
      annexb(&[IDR]),
      b"\0\0\0\x03\x65\x88\x84".to_vec(),
      vec![],
    ] {
      assert!(video_extradata(AVCodecID::H264, None, &chunk).is_err());
    }
  }

  #[test]
  fn hevc_needs_all_three_parameter_sets() {
    let (vps, sps, pps) = (&[0x40, 1, 2][..], &[0x42, 1, 3][..], &[0x44, 1, 4][..]);
    let sei = &[0x4E, 1, 5][..];
    let extradata = video_extradata(AVCodecID::Hevc, None, &annexb(&[vps, sps, pps, sei])).unwrap();
    let start = &[0, 0, 0, 1][..];
    assert_eq!(
      extradata,
      Some([start, vps, start, sps, start, pps].concat())
    );
    assert!(video_extradata(AVCodecID::Hevc, None, &annexb(&[vps, sps, sei])).is_err());
  }

  #[test]
  fn annexb_chunks_do_not_fit_a_length_prefixed_track() {
    let avcc = [1, 0x42, 0, 0x1F, 0xFF, 0xE0, 0];
    let error = video_extradata(AVCodecID::H264, Some(&avcc), &annexb(&[IDR])).unwrap_err();
    assert!(error.contains("Annex B"), "{error}");
    let chunk = b"\0\0\0\x03\x65\x88\x84";
    assert_eq!(
      video_extradata(AVCodecID::H264, Some(&avcc), chunk),
      Ok(Some(avcc.to_vec()))
    );
    for (codec_id, description) in [
      (AVCodecID::H264, &avcc[..6]),
      (AVCodecID::H264, b"avcC\x01\x42\0\x1F"),
      (AVCodecID::Hevc, &avcc),
      (AVCodecID::Av1, &avcc),
      (AVCodecID::Av1, &[0x81, 0]),
    ] {
      let error = video_extradata(codec_id, Some(description), chunk).unwrap_err();
      assert!(error.contains("is not an"), "{error}");
    }
  }

  #[test]
  fn av1_sequence_header_from_the_record_or_the_chunk() {
    let header = [0x0A, 0x03, 1, 2, 3];
    let temporal_delimiter = [0x12, 0x00];
    let frame = [0x32, 0x02, 9, 9];
    let chunk = [&temporal_delimiter[..], &header, &frame].concat();
    let record = [&[0x81, 0x04, 0x0C, 0][..], &header].concat();
    let empty_record = [0x81, 0x04, 0x0C, 0];

    let extradata = |description, chunk| video_extradata(AVCodecID::Av1, description, chunk);
    assert_eq!(extradata(None, &chunk), Ok(Some(header.to_vec())));
    assert_eq!(extradata(Some(&record), &frame), Ok(Some(header.to_vec())));
    assert_eq!(
      extradata(Some(&empty_record), &chunk),
      Ok(Some(header.to_vec()))
    );
    assert_eq!(
      extradata(Some(&empty_record), &frame),
      Ok(Some(empty_record.to_vec()))
    );
    assert!(extradata(None, &frame).is_err());
    // sizes that run past the end, or that do not end
    for broken in [
      &[0x0A, 0x7F, 1][..],
      &[0x0A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
      &[0x0A],
      &[0x0E],
    ] {
      assert!(extradata(None, broken).is_err());
    }
  }

  #[test]
  fn aac_config_from_adts_or_the_track() {
    // LC, 44.1 kHz, stereo, 9 bytes in all
    let adts = [0xFF, 0xF1, 0x50, 0x80, 0x01, 0x3F, 0xFC, 1, 2];
    assert_eq!(adts_header_len(&adts), Some(7));
    let aac = track(AVCodecID::Aac, "mp4a.40.2", 48_000, 1);
    assert_eq!(
      audio_extradata(&aac, None, Some(&adts)),
      Ok(Some(vec![0x12, 0x10]))
    );
    // the frame length does not match: raw AAC that starts like ADTS
    assert_eq!(adts_header_len(&adts[..8]), None);
    assert_eq!(
      audio_extradata(&aac, None, Some(&[1, 2])),
      Ok(Some(vec![0x11, 0x88]))
    );
    assert_eq!(
      audio_extradata(&aac, Some(&[7]), Some(&adts)),
      Ok(Some(vec![7]))
    );
    let sbr = track(AVCodecID::Aac, "mp4a.40.5", 48_000, 2);
    assert!(audio_extradata(&sbr, None, Some(&[1, 2])).is_err());
    let odd_rate = track(AVCodecID::Aac, "mp4a.40.2", 47_999, 2);
    assert!(audio_extradata(&odd_rate, None, None).is_err());
  }

  #[test]
  fn opus_head_is_made_for_mono_and_stereo() {
    let stereo = track(AVCodecID::Opus, "opus", 48_000, 2);
    let head = audio_extradata(&stereo, None, None).unwrap().unwrap();
    assert_eq!(head, b"OpusHead\x01\x02\0\0\x80\xBB\0\0\0\0\0");
    assert!(audio_extradata(&stereo, Some(b"dOps"), None).is_err());
    let surround = track(AVCodecID::Opus, "opus", 48_000, 6);
    assert!(audio_extradata(&surround, None, None).is_err());
  }

  #[test]
  fn flac_stream_info_with_and_without_marker() {
    let flac = track(AVCodecID::Flac, "flac", 48_000, 2);
    let info = [5; FLAC_STREAMINFO_LEN];
    let padding = [0x81, 0, 0, 1, 0];
    let full = [&b"fLaC\0\0\0\x22"[..], &info, &padding].concat();
    for description in [&info[..], &full] {
      assert_eq!(
        audio_extradata(&flac, Some(description), None),
        Ok(Some(info.to_vec()))
      );
    }
    assert!(audio_extradata(&flac, Some(&full[..20]), None).is_err());
    assert!(audio_extradata(&flac, Some(b"fLaC\x04\0\0\0"), None).is_err());
    assert!(audio_extradata(&flac, None, None).is_err());
  }

  #[test]
  fn only_a_change_that_decoders_see_counts() {
    let mut info = [5; FLAC_STREAMINFO_LEN];
    let old = info;
    info[20] = 9;
    assert!(same_configuration(AVCodecID::Flac, Some(&old), Some(&info)));
    info[11] = 9;
    assert!(!same_configuration(
      AVCodecID::Flac,
      Some(&old),
      Some(&info)
    ));
    assert!(!same_configuration(
      AVCodecID::H264,
      Some(&[1, 2]),
      Some(&[1, 3])
    ));
    assert!(same_configuration(AVCodecID::H264, Some(&[1, 2]), None));
  }
}
