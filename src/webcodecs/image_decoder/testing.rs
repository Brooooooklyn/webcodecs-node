//! What the unit tests of the decoder share

use super::cores::FRAMES;
use super::decode::decode_frame;
use super::hooks::{AFTER_JPEG_DECODE, BEFORE_FRAME};
use super::read::{FrameCall, read_data};
use super::state::{ImageDecoderInner, close_decoder};
use super::stream_reader::{ReaderRefs, StreamItem, StreamReader};
use crate::ffi::AVCodecID;
use napi::tokio::sync::SemaphorePermit;
use napi::tokio::sync::mpsc::unbounded_channel;
use parking_lot::Mutex;
use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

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
  Arc::new(Mutex::new(ImageDecoderInner {
    data: Arc::new(data.to_vec()),
    mime_type: mime_type.to_string(),
    codec_id: Some(codec_id),
    complete: Arc::new(AtomicBool::new(true)),
    all_data: true,
    ready: true,
    ..Default::default()
  }))
}

/// The error reason of a result, or "ok"
pub(super) fn reason<T>(result: napi::Result<T>) -> String {
  match result {
    Ok(_) => "ok".to_string(),
    Err(error) => error.reason,
  }
}

pub(super) fn poll<T>(work: &mut Pin<&mut impl Future<Output = T>>) -> Poll<T> {
  work.as_mut().poll(&mut Context::from_waker(Waker::noop()))
}

/// Polls the work until this is `done`, and fails when that takes a minute: then it never will be
pub(super) fn poll_until<T>(
  work: &mut Pin<&mut impl Future<Output = T>>,
  done: impl Fn(&Poll<T>) -> bool,
) -> Poll<T> {
  let start = Instant::now();
  loop {
    let result = poll(work);
    if done(&result) {
      return result;
    }
    assert!(result.is_pending() && start.elapsed().as_secs() < 60);
    std::thread::sleep(Duration::from_millis(1));
  }
}

/// All the cores that decode frames: the other tests wait meanwhile
pub(super) async fn all_frames() -> SemaphorePermit<'static> {
  let count = std::thread::available_parallelism().map_or(1, |n| n.get());
  FRAMES.acquire_many(count.max(2) as u32).await.unwrap()
}

/// The collector's end of a stream that has given `items`
pub(super) fn stream_of(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  items: impl IntoIterator<Item = StreamItem>,
) -> StreamReader {
  let (sender, receiver) = unbounded_channel();
  for item in items {
    inner.lock().unhandled += 1;
    assert!(sender.send(item).is_ok());
  }
  let refs = ReaderRefs {
    read: None,
    cancel: None,
    reactions: None,
    error: None,
    thread: std::thread::current().id(),
  };
  StreamReader {
    items: receiver,
    refs: Arc::new(Mutex::new(refs)),
  }
}

/// `decode_frame` for a decode() made at `epoch`, with `hook` run where libjpeg has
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
  let result = decode_frame(inner, frame_index, epoch);
  AFTER_JPEG_DECODE.with(|slot| *slot.borrow_mut() = None);
  (reason(result), ran.get())
}

/// What `ImageDecoder::reset` does to an open decoder (the method needs an Env)
pub(super) fn reset(inner: &Arc<Mutex<ImageDecoderInner>>) {
  let mut guard = inner.lock();
  assert!(!guard.closed);
  guard.reset();
}

/// What `ImageDecoder::close` does to the decoder (the method needs an Env)
pub(super) fn close(inner: &Arc<Mutex<ImageDecoderInner>>) {
  close_decoder(inner);
}

/// A JPEG that decodes
pub(super) const JPEG_420: &[u8] = include_bytes!("../../../__test__/fixtures/jpeg/420-37x9.jpg");

/// `decode_frame` of frame 0 for a decode() made at `epoch`, on another thread (no hook
/// there): "pending", "frame" or the error reason
pub(super) fn decode_elsewhere(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> String {
  let inner = inner.clone();
  std::thread::spawn(move || match decode_frame(&inner, 0, epoch) {
    Ok(None) => "pending".to_string(),
    Ok(Some(_)) => "frame".to_string(),
    Err(error) => error.reason,
  })
  .join()
  .unwrap()
}

/// A decoder before its tracks are ready and its data is read: made from a buffer (`open` false),
/// or from a stream that is still open and has given all of `data`
pub(super) fn unread_decoder(
  data: &[u8],
  codec_id: AVCodecID,
  open: bool,
) -> Arc<Mutex<ImageDecoderInner>> {
  let inner = decoder(data, codec_id, "");
  {
    let mut guard = inner.lock();
    guard.ready = false;
    if open {
      guard.all_data = false;
      guard.complete.store(false, Ordering::Release);
    }
  }
  inner
}

/// A track as (animated, frameCount, repetitionCount)
pub(super) type TrackOf = (bool, u32, f64);

/// The selected track of a decoder
pub(super) fn track_of(inner: &Arc<Mutex<ImageDecoderInner>>) -> TrackOf {
  let track = inner.lock().tracks.lock().selected_data();
  (track.animated, track.frame_count, track.repetition_count)
}

/// `run`, with `hook` run before each frame that it decodes (`before_frame`), given how many it ran
/// before. Returns what `run` does, and how many times the hook ran.
pub(super) fn with_frame_hook<T>(
  run: impl FnOnce() -> T,
  mut hook: impl FnMut(usize) + 'static,
) -> (T, usize) {
  let ran = Rc::new(Cell::new(0));
  let hook_ran = ran.clone();
  BEFORE_FRAME.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      let n = hook_ran.get();
      hook_ran.set(n + 1);
      hook(n);
    }))
  });
  let result = run();
  BEFORE_FRAME.with(|slot| *slot.borrow_mut() = None);
  (result, ran.get())
}

/// A 12-bit JPEG: Chrome fails its frame as soon as it decodes it, also with part of the data
pub(super) const TWELVE_BIT_JPEG: &[u8] =
  include_bytes!("../../../__test__/fixtures/jpeg/12-bit.jpg");

/// The state of an ImageDecoder on an open stream that has read all of `data`, once a decode()
/// made at epoch 0 had the collector try it (`StreamItem::Decode`), which found a frame failure
pub(super) fn failed_open_jpeg_stream(data: &[u8]) -> Arc<Mutex<ImageDecoderInner>> {
  let inner = jpeg_decoder(data);
  {
    let mut guard = inner.lock();
    guard.all_data = false;
    guard.complete.store(false, Ordering::Release);
    guard.jpeg_requests = 1;
  }
  assert_eq!(
    reason(read_data(&inner, FrameCall::Arrival(0), false, false)),
    "Failed to decode frame at index 0"
  );
  inner
}
