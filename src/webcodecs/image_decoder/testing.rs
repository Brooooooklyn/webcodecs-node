//! What the unit tests of the decoder share

use super::decode::decode_cached_frame;
use super::decode::{FrameCall, cache_decoded_frames};
use super::hooks::AFTER_JPEG_DECODE;
use super::init::{ColorSpaceConversion, ImageDecoderData};
use super::state::{ImageDecoderInner, close_decoder};
use super::tracks::{ImageTrackData, ImageTrackList, ImageTrackListInner};
use crate::ffi::AVCodecID;
use napi::tokio::sync::Notify;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A JPEG whose data ends inside its scan: Chrome fails its frame at a decode()
pub(super) const TRUNCATED_JPEG: &[u8] =
  include_bytes!("../../../__test__/fixtures/jpeg/truncated.jpg");

/// The state of an ImageDecoder made from a BufferSource with `data`, once its tracks are ready
pub(super) fn jpeg_decoder(data: &[u8]) -> Arc<Mutex<ImageDecoderInner>> {
  decoder(data, AVCodecID::Mjpeg, "image/jpeg")
}

/// `jpeg_decoder` for another format
pub(super) fn decoder(
  data: &[u8],
  codec_id: AVCodecID,
  mime_type: &str,
) -> Arc<Mutex<ImageDecoderInner>> {
  let tracks = ImageTrackList {
    inner: Arc::new(Mutex::new(ImageTrackListInner {
      tracks: vec![ImageTrackData {
        animated: false,
        frame_count: 1,
        repetition_count: 0.0,
      }],
      selected_index: Some(0),
    })),
    ready: Arc::new(AtomicBool::new(true)),
    failed: Arc::default(),
    aborted: Arc::default(),
    ready_notify: Arc::new(Notify::new()),
  };
  Arc::new(Mutex::new(ImageDecoderInner {
    data: ImageDecoderData::Vec(data.to_vec()),
    mime_type: mime_type.to_string(),
    codec_id: Some(codec_id),
    context: None,
    complete: Arc::new(AtomicBool::new(true)),
    all_data: true,
    rgb_decode: false,
    stream_bytes: 0,
    stream_ended: false,
    decode_posted_bytes: 0,
    stream_reads: 0,
    stream_closed: false,
    jpeg_unposted: 0,
    jpeg_drains: Vec::new(),
    jpeg_items: None,
    jpeg_requests: 0,
    jpeg_fill: None,
    frame_failed: None,
    end_deferred: false,
    terminal_stream: false,
    declared_samples: None,
    corrupt_sample: None,
    missing_item: None,
    layered: super::state::LayeredState::default(),
    tracks,
    decode_notify: Arc::new(Notify::new()),
    closed: false,
    close_called: false,
    cached_frames: None,
    failed_frames: HashSet::new(),
    frames_failed: false,
    next_decode: 0,
    decode_turn: 0,
    cache_epoch: 0,
    cached_data_len: 0,
    color_space_conversion: ColorSpaceConversion::Default,
    desired_width: None,
    desired_height: None,
    prefer_animation: None,
  }))
}

/// The error reason of a result, or "ok"
pub(super) fn reason<T>(result: napi::Result<T>) -> String {
  match result {
    Ok(_) => "ok".to_string(),
    Err(error) => error.reason,
  }
}

/// `decode_cached_frame` for a decode() made at `epoch`, with `hook` run where libjpeg has
/// decoded (`after_jpeg_decode`). Returns the error reason, and whether libjpeg ran.
pub(super) fn decode_with_hook(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
  mut hook: impl FnMut() + 'static,
) -> (String, bool) {
  let ran = Rc::new(Cell::new(false));
  let hook_ran = ran.clone();
  AFTER_JPEG_DECODE.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      hook_ran.set(true);
      hook();
    }))
  });
  let result = decode_cached_frame(inner, frame_index, epoch);
  AFTER_JPEG_DECODE.with(|slot| *slot.borrow_mut() = None);
  (reason(result), ran.get())
}

/// What `ImageDecoder::reset` does to an open decoder (the method needs an Env)
pub(super) fn reset(inner: &Arc<Mutex<ImageDecoderInner>>) {
  let mut guard = inner.lock().unwrap();
  assert!(!guard.closed);
  guard.reset();
}

/// What `ImageDecoder::close` does to the decoder (the method needs an Env)
pub(super) fn close(inner: &Arc<Mutex<ImageDecoderInner>>) {
  close_decoder(inner).unwrap();
}

/// A JPEG that decodes
pub(super) const JPEG_420: &[u8] = include_bytes!("../../../__test__/fixtures/jpeg/420-37x9.jpg");

/// `decode_cached_frame` of frame 0 for a decode() made at `epoch`, on another thread (no hook
/// there): "pending", "frame" or the error reason
pub(super) fn decode_elsewhere(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> String {
  let inner = inner.clone();
  std::thread::spawn(move || match decode_cached_frame(&inner, 0, epoch) {
    Ok(None) => "pending".to_string(),
    Ok(Some(_)) => "frame".to_string(),
    Err(error) => error.reason,
  })
  .join()
  .unwrap()
}

/// A PNG or a WebP decoder before its tracks are ready: made from a buffer (`open` false), or
/// from a stream that is still open and has given all of `data`
pub(super) fn layered_decoder(
  data: &[u8],
  codec_id: AVCodecID,
  open: bool,
) -> Arc<Mutex<ImageDecoderInner>> {
  let mime_type = if codec_id == AVCodecID::Png {
    "image/png"
  } else {
    "image/webp"
  };
  let inner = decoder(data, codec_id, mime_type);
  {
    let mut guard = inner.lock().unwrap();
    guard.tracks.ready.store(false, Ordering::Release);
    guard.tracks.inner.lock().unwrap().tracks[0] = ImageTrackData::initial(Some(codec_id));
    if open {
      guard.all_data = false;
      guard.complete.store(false, Ordering::Release);
    }
  }
  inner
}

/// A track as (animated, frameCount, repetitionCount)
pub(super) type TrackOf = (bool, u32, f64);

/// The track of a decoder
pub(super) fn track_of(inner: &Arc<Mutex<ImageDecoderInner>>) -> TrackOf {
  let guard = inner.lock().unwrap();
  let tracks = guard.tracks.inner.lock().unwrap();
  let track = &tracks.tracks[0];
  (track.animated, track.frame_count, track.repetition_count)
}

/// Whether every cached frame is decoded, and how many there are
pub(super) fn decoded_frames(inner: &Arc<Mutex<ImageDecoderInner>>) -> Option<(bool, usize)> {
  let guard = inner.lock().unwrap();
  guard.cached_frames.as_ref().map(|frames| {
    (
      frames
        .iter()
        .all(|frame| matches!(frame, super::state::CachedFrame::Decoded { .. })),
      frames.len(),
    )
  })
}

/// A 12-bit JPEG: Chrome fails its frame as soon as it decodes it, also with part of the data
pub(super) const TWELVE_BIT_JPEG: &[u8] =
  include_bytes!("../../../__test__/fixtures/jpeg/12-bit.jpg");

/// The state of an ImageDecoder on an open stream that has read all of `data`, once a decode()
/// made at epoch 0 had the collector try it (`StreamItem::Decode`), which found a frame failure
pub(super) fn failed_open_jpeg_stream(data: &[u8]) -> Arc<Mutex<ImageDecoderInner>> {
  let inner = jpeg_decoder(data);
  {
    let mut guard = inner.lock().unwrap();
    guard.all_data = false;
    guard.complete.store(false, Ordering::Release);
    guard.jpeg_requests = 1;
  }
  assert_eq!(
    reason(cache_decoded_frames(
      &inner,
      FrameCall::Arrival(0),
      false,
      false
    )),
    "Failed to decode frame at index 0"
  );
  inner
}
