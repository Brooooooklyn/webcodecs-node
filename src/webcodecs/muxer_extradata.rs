//! The codec description of a muxer's track.
//!
//! FFmpeg's muxers need it as "extradata" before the first packet. In WebCodecs
//! it is the `description` of the decoder config, which for several codecs is
//! not there: then the first key chunk, or the config itself, has what a
//! decoder needs.

use crate::codec::audio::{OpusHead, aac};
use crate::ffi::AVCodecID;
use crate::webcodecs::bitstream;
use crate::webcodecs::bitstream::av1::{av1c_obus, is_av1c, sequence_header};
use crate::webcodecs::bitstream::bits::Bytes;
use crate::webcodecs::bitstream::h264::{self, Avcc};
use crate::webcodecs::bitstream::hevc::{self, Hvcc};
use crate::webcodecs::bitstream::nal::{annexb_nals, has_start_code, to_annexb};
use crate::webcodecs::container_codec::FLAC_STREAMINFO_LEN;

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
    AVCodecID::H264 | AVCodecID::Hevc => {
      nal_unit_extradata(codec_id, description, first_chunk).map(Some)
    }
    AVCodecID::Av1 => av1_extradata(description, first_chunk).map(Some),
    // Their registrations define no description
    AVCodecID::Vp8 | AVCodecID::Vp9 => Ok(None),
    _ => Ok(description.map(<[u8]>::to_vec)),
  }
}

/// A record, or parameter sets in Annex B form. The latter make FFmpeg take
/// Annex B chunks.
fn nal_unit_extradata(
  codec_id: AVCodecID,
  description: Option<&[u8]>,
  first_chunk: &[u8],
) -> Result<Vec<u8>, String> {
  let (codec, record) = match codec_id {
    AVCodecID::H264 => ("H.264", "avcC"),
    _ => ("HEVC", "hvcC"),
  };
  let Some(description) = description else {
    return parameter_sets(codec_id, first_chunk).ok_or_else(|| {
      format!(
        "The {codec} track has no description, and its first chunk is not an Annex B key frame with parameter sets"
      )
    });
  };
  if has_start_code(description) {
    return Ok(description.to_vec());
  }
  let is_record = match codec_id {
    AVCodecID::H264 => Avcc::parse(description).is_some(),
    _ => Hvcc::parse(description).is_some(),
  };
  if !is_record {
    return Err(format!("The {codec} description is not an {record} record"));
  }
  if first_chunk.starts_with(&[0, 0, 0, 1]) {
    return Err(format!(
      "The {codec} chunk looks like Annex B (start code), but the track description says length-prefixed NAL units"
    ));
  }
  // FFmpeg writes an empty box for the hvcC of an old file, whose version is 0
  bitstream::description(codec_id, Some(description), &[])
    .ok_or_else(|| format!("The {codec} description is not an {record} record"))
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
    .and_then(|data| sequence_header(av1c_obus(data)))
    .or_else(|| sequence_header(first_chunk))
    // The sequence header is optional in the record
    .or_else(|| record.map(<[u8]>::to_vec))
    .ok_or_else(|| {
      "The AV1 track has no description, and its first chunk has no sequence header".to_string()
    })
}

/// The SPS and PPS (and VPS) of an Annex B access unit, in Annex B form.
fn parameter_sets(codec_id: AVCodecID, access_unit: &[u8]) -> Option<Vec<u8>> {
  if !has_start_code(access_unit) {
    return None;
  }
  let nal_type = match codec_id {
    AVCodecID::H264 => h264::nal_type,
    _ => hevc::nal_type,
  };
  let needed: &[u8] = match codec_id {
    AVCodecID::H264 => &[h264::NAL_SPS, h264::NAL_PPS],
    _ => &[hevc::NAL_VPS, hevc::NAL_SPS, hevc::NAL_PPS],
  };
  let mut sets = annexb_nals(access_unit);
  sets.retain(|nal| needed.contains(&nal_type(nal)));
  let is_complete = needed
    .iter()
    .all(|&wanted| sets.iter().any(|nal| nal_type(nal) == wanted));
  is_complete.then(|| to_annexb(&sets))
}

/// What the config of an audio track says
pub struct AudioTrackParameters<'a> {
  pub codec_id: AVCodecID,
  pub codec: &'a str,
  pub sample_rate: u32,
  pub channels: u32,
  /// Samples at 48 kHz that an Opus encoder says to skip at the start
  pub pre_skip: u16,
}

/// The extradata of an audio track, or `None` when the codec has none.
pub fn audio_extradata(
  track: &AudioTrackParameters,
  description: Option<&[u8]>,
  first_chunk: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, String> {
  match track.codec_id {
    AVCodecID::Aac => match description {
      Some(data) if is_audio_specific_config(data) => Ok(Some(data.to_vec())),
      Some(_) => Err("The AAC description is not an AudioSpecificConfig".to_string()),
      // Without a description the chunks are ADTS frames, which say it
      None => first_chunk
        .and_then(adts_config)
        .or_else(|| aac_config(track))
        .map(|config| Some(config.to_vec()))
        .ok_or_else(|| "The AAC track needs a description (AudioSpecificConfig)".to_string()),
    },
    AVCodecID::Opus => match description {
      Some(data) if OpusHead::parse(data).is_some() => Ok(Some(data.to_vec())),
      Some(_) => Err("The Opus description is not an OpusHead identification header".to_string()),
      None => opus_head(track).map(Some),
    },
    AVCodecID::Flac => {
      let info = description.ok_or("The FLAC track needs a description (fLaC and STREAMINFO)")?;
      flac_stream_info(info)
        .map(|info| Some(info.to_vec()))
        .ok_or_else(|| "The FLAC description has no STREAMINFO block".to_string())
    }
    AVCodecID::Vorbis => match description {
      Some(data) if are_vorbis_headers(data) => Ok(Some(data.to_vec())),
      Some(_) => {
        Err("The Vorbis description does not have the three headers of Vorbis".to_string())
      }
      None => Err("The Vorbis track needs a description (its three headers)".to_string()),
    },
    AVCodecID::Alac => {
      let config = description.ok_or("The ALAC track needs a description (magic cookie)")?;
      alac_box(config)
        .map(Some)
        .ok_or_else(|| "The ALAC description is not a magic cookie".to_string())
    }
    AVCodecID::Mp3 | AVCodecID::Ac3 => Ok(None),
    _ => Ok(description.map(<[u8]>::to_vec)),
  }
}

/// Whether `data` can be an AudioSpecificConfig: its object type and sampling rate have a meaning.
fn is_audio_specific_config(data: &[u8]) -> bool {
  let &[first, second, ..] = data else {
    return false;
  };
  const ESCAPE: u8 = 31;
  let object_type = first >> 3;
  let rate_index = (first & 0b111) << 1 | second >> 7;
  object_type == ESCAPE || object_type != 0 && !(13..=14).contains(&rate_index)
}

/// Whether `data` is the three headers of Vorbis, with their lengths as Matroska or FFmpeg store
/// them.
fn are_vorbis_headers(data: &[u8]) -> bool {
  const IDENTIFICATION_LEN: usize = 30;
  let headers = if data.first() == Some(&2) {
    split_xiph_lacing(data)
  } else {
    let mut rest = Bytes(data);
    let mut header = || rest.u16_prefixed();
    (|| Some([header()?, header()?, header()?]))()
  };
  headers.is_some_and(|headers| {
    let starts: [&[u8]; 3] = [b"\x01vorbis", b"\x03vorbis", b"\x05vorbis"];
    headers[0].len() == IDENTIFICATION_LEN
      && headers
        .iter()
        .zip(starts)
        .all(|(h, start)| h.starts_with(start))
  })
}

/// Three headers behind the lengths of the first two, each of which goes on after a byte of 255.
fn split_xiph_lacing(data: &[u8]) -> Option<[&[u8]; 3]> {
  let mut rest = Bytes(data.get(1..)?);
  let mut lengths = [0; 2];
  for length in &mut lengths {
    let mut byte = u8::MAX;
    while byte == u8::MAX {
      byte = rest.u8()?;
      *length += usize::from(byte);
    }
  }
  Some([rest.take(lengths[0])?, rest.take(lengths[1])?, rest.0])
}

/// The length of the ADTS header that `chunk` starts with, if it is an ADTS frame.
pub fn adts_header_len(chunk: &[u8]) -> Option<usize> {
  // syncword, then the MPEG version, then a layer that is always 0
  if chunk.len() < 7 || chunk[0] != 0xFF || chunk[1] & 0xF6 != 0xF0 {
    return None;
  }
  let has_crc = chunk[1] & 1 == 0;
  let header_len = if has_crc { 9 } else { 7 };
  let frame_len =
    usize::from(chunk[3] & 0b11) << 11 | usize::from(chunk[4]) << 3 | usize::from(chunk[5] >> 5);
  (frame_len == chunk.len() && chunk.len() >= header_len).then_some(header_len)
}

/// The AudioSpecificConfig that an ADTS header stands for.
fn adts_config(chunk: &[u8]) -> Option<[u8; 2]> {
  adts_header_len(chunk)?;
  let object_type = (chunk[2] >> 6) + 1;
  let rate_index = chunk[2] >> 2 & 0b1111;
  if rate_index >= 13 {
    return None;
  }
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
  let rate_index = aac::sample_rate_index(track.sample_rate)?;
  let channels = aac::channel_configuration(track.channels)?;
  Some(audio_specific_config(object_type, rate_index, channels))
}

fn audio_specific_config(object_type: u8, rate_index: u8, channels: u8) -> [u8; 2] {
  [
    object_type << 3 | rate_index >> 1,
    rate_index << 7 | channels << 3,
  ]
}

/// The identification header of an Opus stream that came without one: channel
/// mapping family 0.
fn opus_head(track: &AudioTrackParameters) -> Result<Vec<u8>, String> {
  let channels = match track.channels {
    channels @ 1..=2 => channels as u8,
    _ => return Err("Opus with more than 2 channels needs a description (OpusHead)".to_string()),
  };
  let mut head = b"OpusHead\x01".to_vec();
  head.push(channels);
  head.extend_from_slice(&track.pre_skip.to_le_bytes());
  head.extend_from_slice(&track.sample_rate.to_le_bytes());
  head.extend_from_slice(&0u16.to_le_bytes()); // output gain
  head.push(0); // mapping family
  Ok(head)
}

/// The bits of a sample, as the extradata of a lossless codec says. MP4 and Matroska files repeat
/// them, and Chrome refuses a FLAC track where they differ.
pub fn bits_per_sample(codec_id: AVCodecID, extradata: Option<&[u8]>) -> Option<u8> {
  let extradata = extradata?;
  match codec_id {
    // 20 bits of sample rate, 3 of channels, then 5 of bits per sample minus one
    AVCodecID::Flac => {
      let bits = extradata.get(12..14)?;
      Some(((bits[0] & 1) << 4 | bits[1] >> 4) + 1)
    }
    // The box header, then frame length, version and bit depth
    AVCodecID::Alac => extradata.get(ALAC_BOX_HEADER.len() + 5).copied(),
    _ => None,
  }
}

/// The 'alac' box around an ALACSpecificConfig, which FFmpeg wants to have
const ALAC_BOX_HEADER: [u8; 12] = *b"\0\0\0\x24alac\0\0\0\0";

/// The 'alac' box of an ALAC description, which is that or only what is in it.
fn alac_box(description: &[u8]) -> Option<Vec<u8>> {
  let config = match description.strip_prefix(&ALAC_BOX_HEADER) {
    Some(config) => config,
    None => description,
  };
  (config.len() == 24).then(|| [&ALAC_BOX_HEADER, config].concat())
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
      pre_skip: 0,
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
  fn sample_size_of_lossless_codecs() {
    // STREAMINFO: 48 kHz, 2 channels, 24 bits
    let mut stream_info = vec![0; 34];
    stream_info[10..14].copy_from_slice(&[0x0B, 0xB8, 0x03, 0x70]);
    let mut cookie = vec![0, 0, 0x10, 0, 0, 20];
    cookie.resize(24, 0);
    let boxed = alac_box(&cookie).unwrap();
    assert_eq!((boxed.len(), alac_box(&boxed)), (36, Some(boxed.clone())));
    assert_eq!(alac_box(&cookie[..20]), None);
    for (codec_id, extradata, expected) in [
      (AVCodecID::Flac, Some(&stream_info), Some(24)),
      (AVCodecID::Flac, Some(&vec![0; 9]), None),
      (AVCodecID::Alac, Some(&boxed), Some(20)),
      (AVCodecID::Alac, None, None),
      (AVCodecID::Aac, Some(&cookie), None),
    ] {
      let size = bits_per_sample(codec_id, extradata.map(|data| &data[..]));
      assert_eq!(size, expected, "{codec_id:?} {extradata:?}");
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
    // Version 0 of old files, as the standard has it now
    let mut hvcc = [0; 23];
    (hvcc[1], hvcc[21]) = (1, 3);
    let extradata = video_extradata(AVCodecID::Hevc, Some(&hvcc), chunk).unwrap();
    hvcc[0] = 1;
    assert_eq!(extradata, Some(hvcc.to_vec()));
    for (codec_id, description) in [
      (AVCodecID::H264, &avcc[..6]),
      // a set that is longer than the record
      (
        AVCodecID::H264,
        &[1, 0x42, 0, 0x1F, 0xFF, 0xE1, 0, 9, 0x67, 0],
      ),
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
      audio_extradata(&aac, Some(&[0x13, 0x08]), Some(&adts)),
      Ok(Some(vec![0x13, 0x08]))
    );
    let sbr = track(AVCodecID::Aac, "mp4a.40.5", 48_000, 2);
    assert!(audio_extradata(&sbr, None, Some(&[1, 2])).is_err());
    let odd_rate = track(AVCodecID::Aac, "mp4a.40.2", 47_999, 2);
    assert!(audio_extradata(&odd_rate, None, None).is_err());
  }

  #[test]
  fn adts_with_crc_requires_at_least_nine_bytes() {
    // protection_absent = 0 (CRC present -> 9-byte header)
    let crc_7 = [0xFF, 0xF0, 0x50, 0x80, 0x00, 0xFF, 0xFC];
    let crc_8 = [0xFF, 0xF0, 0x50, 0x80, 0x01, 0x1F, 0xFC, 0x00];
    let crc_9 = [0xFF, 0xF0, 0x50, 0x80, 0x01, 0x3F, 0xFC, 0x00, 0x00];
    let crc_11 = [0xFF, 0xF0, 0x50, 0x80, 0x01, 0x7F, 0xFC, 0x00, 0x00, 1, 2];
    assert_eq!(adts_header_len(&crc_7), None);
    assert_eq!(adts_header_len(&crc_8), None);
    assert_eq!(adts_header_len(&crc_9), Some(9));
    assert_eq!(adts_header_len(&crc_11), Some(9));
  }

  #[test]
  fn adts_config_rejects_reserved_and_escape_rate_indices() {
    let odd_rate = track(AVCodecID::Aac, "mp4a.40.2", 47_999, 2);
    for rate_index in 13u8..=15 {
      // LC (profile = 1), stereo, 9 bytes in all, invalid sampling_frequency_index
      let adts = [
        0xFF,
        0xF1,
        0x40 | (rate_index << 2),
        0x80,
        0x01,
        0x3F,
        0xFC,
        1,
        2,
      ];
      assert_eq!(adts_header_len(&adts), Some(7));
      assert_eq!(adts_config(&adts), None, "rate_index {rate_index}");
      assert!(audio_extradata(&odd_rate, None, Some(&adts)).is_err());
    }
  }

  #[test]
  fn opus_head_is_made_for_mono_and_stereo() {
    let stereo = track(AVCodecID::Opus, "opus", 48_000, 2);
    let head = audio_extradata(&stereo, None, None).unwrap().unwrap();
    assert_eq!(head, b"OpusHead\x01\x02\0\0\x80\xBB\0\0\0\0\0");
    assert!(audio_extradata(&stereo, Some(b"dOps"), None).is_err());
    assert!(audio_extradata(&stereo, Some(&head[..18]), None).is_err());
    let surround = track(AVCodecID::Opus, "opus", 48_000, 6);
    assert!(audio_extradata(&surround, None, None).is_err());
  }

  #[test]
  fn aac_description_is_an_audio_specific_config() {
    let aac = track(AVCodecID::Aac, "mp4a.40.2", 48_000, 2);
    // LC at 48 kHz, xHE-AAC with an escaped object type, a rate of its own
    for config in [&[0x11, 0x90][..], &[0xF9, 0x46], &[0x17, 0x80, 0, 0, 0]] {
      assert!(audio_extradata(&aac, Some(config), None).is_ok());
    }
    // Too short, no object type, a reserved rate
    for config in [&[0x11][..], &[1, 2, 3], &[0x16, 0x90]] {
      assert!(audio_extradata(&aac, Some(config), None).is_err());
    }
  }

  #[test]
  fn vorbis_description_is_three_headers() {
    let vorbis = track(AVCodecID::Vorbis, "vorbis", 48_000, 2);
    let header = |kind: u8, len: usize| {
      let mut header = [&[kind], &b"vorbis"[..]].concat();
      header.resize(len, 9);
      header
    };
    let [first, second, third] = [header(1, 30), header(3, 300), header(5, 40)];
    let is_ok = |data: &[u8]| audio_extradata(&vorbis, Some(data), None).is_ok();
    let laced = [&[2, 30, 255, 45][..], &first, &second, &third].concat();
    assert!(is_ok(&laced));
    let prefixed = [&[0, 30][..], &first, &[1, 44], &second, &[0, 40], &third].concat();
    assert!(is_ok(&prefixed));
    let swapped = [&[2, 30, 40][..], &first, &third, &second].concat();
    for data in [
      &[1, 2, 3][..],
      &[2],
      &[2, 30, 255],
      &laced[..300],
      &prefixed[..prefixed.len() - 1],
      &swapped,
    ] {
      assert!(!is_ok(data), "{data:?}");
    }
    assert!(audio_extradata(&vorbis, None, None).is_err());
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
