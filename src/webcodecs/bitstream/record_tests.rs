//! The records made here against the ones of FFmpeg's MP4 muxer, with real encoders.

use std::ffi::{c_int, c_void};
use std::ptr;

use super::{description, reorder_depth};
use crate::codec::Frame;
use crate::codec::encoder::{
  Chroma, EncoderCandidate, EncoderPlan, EncoderSession, FrameParams, LevelVariant, VideoCodec,
  VideoEncoderSettings, test_settings,
};
use crate::ffi::AVCodecID;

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

fn codec_id(codec: VideoCodec) -> AVCodecID {
  match codec {
    VideoCodec::H264 => AVCodecID::H264,
    VideoCodec::Hevc => AVCodecID::Hevc,
    _ => AVCodecID::Av1,
  }
}

fn avcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  description(AVCodecID::H264, extradata, key_frame)
}

fn hvcc(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  description(AVCodecID::Hevc, extradata, key_frame)
}

fn av1c(extradata: Option<&[u8]>, key_frame: &[u8]) -> Option<Vec<u8>> {
  description(AVCodecID::Av1, extradata, key_frame)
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
    prefers_hardware: false,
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

fn settings(codec: VideoCodec, profile: u8, bit_depth: u8, chroma: Chroma) -> VideoEncoderSettings {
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
    let id = codec_id(codec);
    let record = description(id, Some(&extradata), &key_frame).expect(&label);
    let mut expected = ffmpeg_record(codec, &extradata);
    if codec == Hevc {
      // x265 puts its version message next to the parameter sets, and FFmpeg takes it along.
      expected.truncate(record.len());
      expected[22] = 3;
    }
    assert_eq!(record, expected, "{label}");
    // The record of a record is itself.
    let again = description(id, Some(&record), &key_frame);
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
  let extradata = extradata.as_deref().unwrap_or(&key_frame);
  assert_eq!(av1c(None, &key_frame), av1c(Some(extradata), &[]));
}

#[test]
fn parameter_sets_say_how_far_pictures_are_reordered() {
  for realtime in [true, false] {
    let (_, extradata) = encode(VideoEncoderSettings {
      realtime,
      global_header: true,
      ..test_settings(VideoCodec::Hevc)
    });
    let extradata = extradata.unwrap();
    // x265 makes a pyramid of B-frames.
    let depth = Some(if realtime { 0 } else { 2 });
    assert_eq!(reorder_depth(AVCodecID::Hevc, &extradata), depth);
    let record = hvcc(Some(&extradata), &[]).unwrap();
    assert_eq!(reorder_depth(AVCodecID::Hevc, &record), depth);
    for length in 0..record.len() {
      let _ = reorder_depth(AVCodecID::Hevc, &record[..length]);
    }
  }
  assert_eq!(reorder_depth(AVCodecID::H264, &[]), None);
  assert_eq!(reorder_depth(AVCodecID::Av1, &[0x81, 0, 0, 0]), None);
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
    let _ = av1c(Some(&av1[..length.min(av1.len())]), &[]);
  }
  assert_eq!(avcc(Some(&[0, 0, 1, 0x67]), &[]), None);
  assert_eq!(avcc(None, &[]), None);
  assert_eq!(hvcc(None, &[0, 0, 1, 0x42, 1, 1]), None);
  assert_eq!(av1c(None, &[0x0a, 0xff]), None);
}
