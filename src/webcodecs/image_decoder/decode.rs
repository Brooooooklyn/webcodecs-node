//! The work of a decode() call: its turn, and its frame

use super::failure::{
  closed_error, decode_failure, fail_webp_decoder, frame_failure, frame_index_error, unexpected_end,
};
use super::frame_cache::DecodedFrame;
use super::frames::{Outcome, Work};
use super::init::{ColorSpaceConversion, ImageDecodeResult};
use super::jpeg::{JpegFill, read_jpeg};
use super::pixels::tagged_by_samples;
use super::read::FrameCall;
use super::state::ImageDecoderInner;
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoFrame;
use crate::webcodecs::video_frame::{VideoColorSpace, color_space_from_frame};
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Return a requested frame, or None while a streamed image may still grow to contain that frame.
/// This implementation only emits complete frames; completeFramesOnly=false therefore retains the
/// allowed complete-frame behavior rather than exposing partial progressive generations.
pub(super) fn decode_frame(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
) -> Result<Option<ImageDecodeResult>> {
  let (image, work, complete) = {
    let mut guard = inner.lock();
    if guard.closed {
      return Err(closed_error(&guard, frame_index));
    }
    let complete = guard.complete.load(Ordering::Acquire);
    // A frame failure that left the decoder open: one that the collector found for this
    // decode(), or one that a reset() kept (`frame_failed`, and the frames that all failed
    // below). Like Chrome's decoder, which stays failed, the decode() fails, whatever the frame
    // index. It closes the decoder on the JS thread, where a reset() made first still keeps the
    // failure (`apply_frame_failure`). Once the JS thread has read the end of a JPEG stream, it
    // waits for the end's result (`complete`), as Chrome answers in the order it was asked,
    // unless the collector left that to the JS thread (`end_deferred`).
    if (guard.frame_failed.is_some() || guard.frames_failed) && guard.cache_epoch == epoch {
      if guard.stream_ended && !complete && !guard.end_deferred {
        return Ok(None);
      }
      return Err(frame_failure(frame_index));
    }
    if guard.codec_id == Some(AVCodecID::Mjpeg) {
      drop(guard);
      return decode_jpeg(inner, frame_index, epoch, complete);
    }
    let Some(image) = guard.image.clone() else {
      if !complete {
        return Ok(None);
      }
      let reason = guard.unread.clone().unwrap_or_default();
      drop(guard);
      let error = Error::from_reason(reason);
      return Err(decode_failure(inner, epoch, frame_index, error));
    };
    if frame_index >= image.frame_count {
      return if complete {
        Err(frame_index_error(frame_index, image.frame_count))
      } else {
        Ok(None)
      };
    }
    if let Some(frame) = guard.frames.get(frame_index) {
      return Ok(Some(decode_result(&guard, frame)));
    }
    let work = Work::new(inner, &guard, &image, complete);
    (image, work, complete)
  };
  let outcome = image.frames.decode(&work, frame_index);
  let mut guard = inner.lock();
  if guard.closed {
    return Err(closed_error(&guard, frame_index));
  }
  match outcome {
    Outcome::Frame(frame) => Ok(Some(decode_result(&guard, frame))),
    Outcome::Pending | Outcome::Stopped => Ok(None),
    Outcome::UnexpectedEnd => Err(unexpected_end(frame_index)),
    Outcome::Error(error) => Err(error),
    Outcome::DecoderFailed => Err(fail_webp_decoder(&mut guard, epoch, frame_index)),
    Outcome::FrameFailed => {
      guard.frame_failed = Some(epoch);
      Err(frame_failure(frame_index))
    }
    // Chrome remembers the frames that it tried and that failed
    Outcome::Failed(frames) => {
      guard.failed_frames.extend(frames);
      // Once every frame failed, Chrome fails the decoder and closes it. While more data can
      // come, it waits for the data before it rejects.
      if guard.failed_frames.len() == image.frame_count {
        guard.frames_failed = true;
        // Not for a decode() that a reset() made stale: like Chrome, whose reset() drops the
        // result of a decode in flight, it rejects with AbortError (`abort_if_reset`), and the
        // decoder stays failed: the next decode() closes it.
        if guard.cache_epoch == epoch {
          guard.close();
        }
        return Err(frame_failure(frame_index));
      }
      if !complete {
        return Ok(None);
      }
      Err(unexpected_end(frame_index))
    }
  }
}

/// `decode_frame` for a JPEG (`complete`: all the data is here, and Chrome has answered that)
fn decode_jpeg(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
  complete: bool,
) -> Result<Option<ImageDecodeResult>> {
  // Like Chrome, a JPEG has one frame: another index fails once the data is complete, before
  // any decode.
  if frame_index > 0 {
    return if complete {
      Err(frame_index_error(frame_index, 1))
    } else {
      Ok(None)
    };
  }
  // A JPEG stream's data so far is tried by the collector, in the stream's order
  // (`FrameCall::Arrival`); here only once the data is complete (`FrameCall::Decode`). One
  // decode() at a time does that: another one made in the same epoch waits for it, and takes its
  // frame or its failure (see `JpegFill`).
  let _fill = {
    let mut guard = inner.lock();
    if let Some(frame) = guard.frames.get(0) {
      return Ok(Some(decode_result(&guard, frame)));
    }
    if !complete || guard.jpeg_fill == Some(epoch) {
      return Ok(None);
    }
    (guard.cache_epoch == epoch).then(|| {
      guard.jpeg_fill = Some(epoch);
      JpegFill { inner, epoch }
    })
  };
  read_jpeg(inner, FrameCall::Decode(epoch))
    .map_err(|error| decode_failure(inner, epoch, frame_index, error))?;
  let mut guard = inner.lock();
  if guard.closed {
    return Err(closed_error(&guard, frame_index));
  }
  let frame = guard.frames.get(0);
  Ok(frame.map(|frame| decode_result(&guard, frame)))
}

/// The result shares the frame with the cache: no pixels are copied.
fn decode_result(guard: &ImageDecoderInner, frame: DecodedFrame) -> ImageDecodeResult {
  let timestamp = frame.frame.pts();
  // Like in Chrome, 'none' leaves out what the file says about its colours
  let (pixels, color_space) = match guard.color_space_conversion {
    ColorSpaceConversion::None if frame.format.is_rgb() => {
      (frame.frame, VideoColorSpace::default())
    }
    ColorSpaceConversion::None => {
      let pixels = tagged_by_samples(frame.frame);
      let color_space = color_space_from_frame(&pixels);
      (pixels, color_space)
    }
    ColorSpaceConversion::Default => {
      let color_space = color_space_from_frame(&frame.frame);
      (frame.frame, color_space)
    }
  };
  ImageDecodeResult {
    image: VideoFrame::from_shared(
      pixels,
      frame.format,
      timestamp,
      frame.duration,
      color_space,
      frame.orientation,
    ),
    complete: true,
  }
}

/// The turn of a decode() call: dropping it gives the turn to the next call. decode() drops it on
/// the JS thread, in the callback that settles the call's promise (unless a reset() or a close()
/// did), so the next call starts only once this one settles, and the promises settle in call
/// order, like Chrome's. Given away on the worker thread instead, the next call could finish and
/// settle first while that thread waits to settle this one. It also drops when the callback never
/// runs (the environment goes away), so the calls after it do not wait forever.
pub(super) struct DecodeTurn(pub(super) Arc<Mutex<ImageDecoderInner>>);

impl Drop for DecodeTurn {
  fn drop(&mut self) {
    let mut guard = self.0.lock();
    guard.decode_turn += 1;
    guard.decode_notify.notify_waiters();
  }
}

/// Wait for the turn of the decode() call with this ticket (see `DecodeTurn`)
pub(super) async fn wait_for_turn(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  ticket: u64,
) -> Result<()> {
  let notify = inner.lock().decode_notify.clone();
  loop {
    // Registered before the check, so a turn given in between still wakes it
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    let turn = inner.lock().decode_turn;
    if turn == ticket {
      return Ok(());
    }
    notified.await;
  }
}

#[cfg(test)]
mod tests {
  use super::super::state::{ImageDecoderInner, reset_or_closed};
  use super::super::testing::{JPEG_420, close, jpeg_decoder, reset};
  use super::super::tracks::signal_tracks_ready;
  use super::DecodeTurn;
  use napi::tokio::sync::Notify;
  use parking_lot::Mutex;
  use std::sync::Arc;
  use std::sync::atomic::Ordering;

  /// `jpeg_decoder` before its tracks are ready, with a waiter enabled on `tracks.ready_notify`
  /// (what `tracks.ready` waits on) and one on `decode_notify` (what decode() calls wait on)
  fn waiters_before_the_tracks() -> (Arc<Mutex<ImageDecoderInner>>, Arc<Notify>, Arc<Notify>) {
    let inner = jpeg_decoder(JPEG_420);
    let (ready_notify, decode_notify) = {
      let guard = inner.lock();
      guard.tracks.ready.store(false, Ordering::Release);
      (
        guard.tracks.ready_notify.clone(),
        guard.decode_notify.clone(),
      )
    };
    (inner, ready_notify, decode_notify)
  }

  #[test]
  fn a_turn_given_before_the_tracks_are_ready_does_not_wake_tracks_ready() {
    let (inner, ready_notify, decode_notify) = waiters_before_the_tracks();
    let mut ready = std::pin::pin!(ready_notify.notified());
    ready.as_mut().enable();
    let mut decode = std::pin::pin!(decode_notify.notified());
    decode.as_mut().enable();
    // A decode() call gives its turn (a call that a reset() rejected while the tracks are not
    // ready, say)
    drop(DecodeTurn(inner.clone()));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert_eq!(inner.lock().decode_turn, 1);
    assert!(decode.as_mut().poll(&mut cx).is_ready());
    // tracks.ready still waits, like Chrome's
    assert!(ready.as_mut().poll(&mut cx).is_pending());
  }

  #[test]
  fn a_reset_before_the_tracks_are_ready_wakes_the_decode_calls_not_tracks_ready() {
    let (inner, ready_notify, decode_notify) = waiters_before_the_tracks();
    let mut ready = std::pin::pin!(ready_notify.notified());
    ready.as_mut().enable();
    let mut decode = std::pin::pin!(decode_notify.notified());
    decode.as_mut().enable();
    reset(&inner);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    // The work of the calls that the reset() rejected goes on to its turn
    assert!(decode.as_mut().poll(&mut cx).is_ready());
    assert!(ready.as_mut().poll(&mut cx).is_pending());
    assert!(!inner.lock().tracks.ready.load(Ordering::Acquire));
  }

  #[test]
  fn the_wait_for_the_tracks_ends_at_a_reset_or_a_close() {
    for close_it in [false, true] {
      let (inner, _, _) = waiters_before_the_tracks();
      let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
      let mut wait = std::pin::pin!(reset_or_closed(&inner, 0));
      assert!(wait.as_mut().poll(&mut cx).is_pending());
      // A turn given, or data that came, does not end it
      drop(DecodeTurn(inner.clone()));
      signal_tracks_ready(&inner);
      assert!(wait.as_mut().poll(&mut cx).is_pending());
      if close_it {
        close(&inner);
      } else {
        reset(&inner);
      }
      assert!(wait.as_mut().poll(&mut cx).is_ready(), "close: {close_it}");
      // A call made after the reset() waits on
      if !close_it {
        let mut later = std::pin::pin!(reset_or_closed(&inner, 1));
        assert!(later.as_mut().poll(&mut cx).is_pending());
      }
    }
  }
}
