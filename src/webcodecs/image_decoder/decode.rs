//! The work of a decode() call: its turn, and its frame

use super::cores::Core;
use super::failure::{
  abort_if_reset, closed_error, decode_failure, fail_webp_decoder, frame_failure,
  frame_index_error, unexpected_end,
};
use super::frame_cache::DecodedFrame;
use super::frames::{Image, Outcome, Work};
use super::init::{ColorSpaceConversion, ImageDecodeResult};
use super::jpeg::{JpegFill, read_jpeg};
use super::pixels::tagged_by_samples;
use super::read::{FrameCall, INCOMPLETE};
use super::state::{ImageDecoderInner, wait_for_change};
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoFrame;
use crate::webcodecs::error::invalid_state_error;
use crate::webcodecs::video_frame::{VideoColorSpace, color_space_from_frame};
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The frame of a decode() call, or None while a streamed image may still grow to contain it. Only
/// whole frames, also with completeFramesOnly=false, which allows that.
type Answer = Result<Option<ImageDecodeResult>>;

/// What it takes to answer a decode() call
enum Found<'a> {
  /// Nothing
  Answer(Answer),
  /// `decode_jpeg`
  Jpeg,
  /// This frame has to be decoded
  Frame(Arc<Image>, Work<'a>),
}

/// Look up a requested frame, and decode it if it takes that
pub(super) fn decode_frame(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
) -> Answer {
  match find_frame(inner, frame_index, epoch) {
    Found::Answer(answer) => answer,
    Found::Jpeg => decode_jpeg(inner, frame_index, epoch),
    Found::Frame(image, work) => {
      let frames = image.frames.as_ref();
      let outcome = frames.map_or(Outcome::FrameFailed, |frames| {
        frames.decode(&work, frame_index)
      });
      answer(inner, frame_index, epoch, &image, &work, outcome)
    }
  }
}

/// `decode_frame` as far as it goes without decoding
fn find_frame(inner: &Arc<Mutex<ImageDecoderInner>>, frame_index: usize, epoch: u64) -> Found<'_> {
  let (image, work) = {
    let mut guard = inner.lock();
    if guard.closed {
      return Found::Answer(Err(closed_error(&guard, frame_index)));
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
        return Found::Answer(Ok(None));
      }
      return Found::Answer(Err(frame_failure(frame_index)));
    }
    if guard.codec_id == Some(AVCodecID::Mjpeg) {
      return find_jpeg(&mut guard, frame_index, epoch).map_or(Found::Jpeg, Found::Answer);
    }
    let Some(image) = guard.selected_image() else {
      if !complete {
        return Found::Answer(Ok(None));
      }
      drop(guard);
      let error = Error::from_reason(INCOMPLETE);
      return Found::Answer(Err(decode_failure(inner, epoch, frame_index, error)));
    };
    if frame_index >= image.frame_count && image.frames.is_some() {
      return Found::Answer(if complete {
        Err(frame_index_error(frame_index, image.frame_count))
      } else {
        Ok(None)
      });
    }
    if let Some(frame) = guard.frames.get(frame_index) {
      return Found::Answer(Ok(Some(decode_result(&guard, frame))));
    }
    let work = Work::new(inner, &guard, &image, complete);
    (image, work)
  };
  let frames = image.frames.as_ref();
  match frames.and_then(|frames| frames.known(&work, frame_index)) {
    Some(outcome) => Found::Answer(answer(inner, frame_index, epoch, &image, &work, outcome)),
    None => Found::Frame(image, work),
  }
}

/// What the outcome of the work says to the decode() call, and to the decoder
fn answer(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
  image: &Image,
  work: &Work,
  outcome: Outcome,
) -> Answer {
  let mut guard = inner.lock();
  if guard.closed {
    return Err(closed_error(&guard, frame_index));
  }
  if epoch < guard.track_epoch {
    // JS selected another track meanwhile, which has no part in what came of this one
    return Ok(None);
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
      if !work.complete() {
        return Ok(None);
      }
      Err(unexpected_end(frame_index))
    }
  }
}

/// `find_frame` for a JPEG. None: `decode_jpeg` decodes it.
fn find_jpeg(guard: &mut ImageDecoderInner, frame_index: usize, epoch: u64) -> Option<Answer> {
  // All the data is here, and Chrome has answered that
  let complete = guard.complete.load(Ordering::Acquire);
  // Like Chrome, a JPEG has one frame: another index fails once the data is complete, before
  // any decode.
  if frame_index > 0 {
    return Some(if complete {
      Err(frame_index_error(frame_index, 1))
    } else {
      Ok(None)
    });
  }
  if let Some(frame) = guard.frames.get(0) {
    return Some(Ok(Some(decode_result(guard, frame))));
  }
  // A JPEG stream's data so far is tried by the collector, in the stream's order
  // (`FrameCall::Arrival`); by `decode_jpeg` only once the data is complete (`FrameCall::Decode`).
  // One decode() at a time does that: another one made in the same epoch waits for it, and takes
  // its frame or its failure (see `JpegFill`).
  (!complete || guard.jpeg_fill == Some(epoch)).then_some(Ok(None))
}

/// `decode_frame` for a JPEG
fn decode_jpeg(inner: &Arc<Mutex<ImageDecoderInner>>, frame_index: usize, epoch: u64) -> Answer {
  let _fill = {
    let mut guard = inner.lock();
    // Another decode() may have started since `find_frame`
    if let Some(answer) = find_jpeg(&mut guard, frame_index, epoch) {
      return answer;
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
    guard.wake();
  }
}

/// The work of a decode() call
pub(super) struct DecodeWork {
  pub(super) inner: Arc<Mutex<ImageDecoderInner>>,
  pub(super) frame_index: usize,
  /// Its turn (see `DecodeTurn`)
  pub(super) ticket: u64,
  /// `cache_epoch` when it was made
  pub(super) epoch: u64,
  /// Made on a decoder that a failure closed while calls made before it were pending: like Chrome,
  /// it rejects with InvalidStateError, after those calls, which reject on their turns.
  pub(super) closed: bool,
}

impl DecodeWork {
  /// The first decode() call of a decoder
  #[cfg(test)]
  pub(super) fn first(inner: &Arc<Mutex<ImageDecoderInner>>) -> Self {
    Self {
      inner: inner.clone(),
      frame_index: 0,
      ticket: 0,
      epoch: 0,
      closed: false,
    }
  }

  /// Waits for the tracks, for its turn and, while more of a stream can come, for its frame. A
  /// reset() or a close() has rejected the call at once: then its work only takes its turn.
  pub(super) async fn run(self) -> Result<ImageDecodeResult> {
    loop {
      // Read first: what changes from here on ends the wait below
      let (seen, turn) = {
        let guard = self.inner.lock();
        let turn = guard.decode_turn == self.ticket;
        let tracks = guard.ready || guard.cache_epoch != self.epoch;
        (guard.changes, turn && tracks)
      };
      // Only on its turn: every result, an error too, gives the turn to the next call
      if turn && let Some(result) = self.decode().await? {
        return Ok(result);
      }
      wait_for_change(&self.inner, seen).await;
    }
  }

  async fn decode(&self) -> Answer {
    if self.closed {
      return Err(invalid_state_error("ImageDecoder is closed"));
    }
    let (frame_index, epoch) = (self.frame_index, self.epoch);
    abort_if_reset(&self.inner, epoch)?;
    // Only what takes a decode waits for a core. It holds nothing of the image meanwhile.
    let known = match find_frame(&self.inner, frame_index, epoch) {
      Found::Answer(answer) => Some(answer),
      Found::Jpeg | Found::Frame(..) => None,
    };
    let answer = if let Some(answer) = known {
      answer
    } else {
      let core = Core::for_frame(&self.inner, epoch).await;
      abort_if_reset(&self.inner, epoch)?;
      {
        let guard = self.inner.lock();
        if guard.closed {
          return Err(closed_error(&guard, frame_index));
        }
      }
      let inner = self.inner.clone();
      let decode = move || decode_frame(&inner, frame_index, epoch);
      core.run(decode).await?
    };
    // A reset() that came meanwhile: what it found is dropped.
    abort_if_reset(&self.inner, epoch)?;
    answer
  }
}

#[cfg(test)]
mod tests {
  use super::super::frames::{Image, ImageFrames, Outcome, Work};
  use super::super::state::{ImageDecoderInner, signal_tracks_ready, wait_for_change};
  use super::super::testing::{JPEG_420, close, decoder, jpeg_decoder, poll, reason, reset};
  use super::super::tracks::ImageTrackData;
  use super::{DecodeTurn, DecodeWork, decode_frame};
  use crate::ffi::AVCodecID;
  use napi::tokio::runtime::Builder;
  use parking_lot::Mutex;
  use std::sync::Arc;

  /// `jpeg_decoder` before its tracks are ready
  fn before_the_tracks() -> Arc<Mutex<ImageDecoderInner>> {
    let inner = jpeg_decoder(JPEG_420);
    inner.lock().ready = false;
    inner
  }

  fn work(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> DecodeWork {
    DecodeWork {
      epoch,
      ..DecodeWork::first(inner)
    }
  }

  #[test]
  fn neither_a_turn_nor_a_reset_makes_the_tracks_ready() {
    let inner = before_the_tracks();
    let mut call = std::pin::pin!(wait_for_change(&inner, 0));
    assert!(poll(&mut call).is_pending());
    assert_eq!(inner.lock().waiting, 1);
    // A decode() call gives its turn (a call that a reset() rejected while the tracks are not
    // ready, say). The calls after it look again.
    drop(DecodeTurn(inner.clone()));
    assert_eq!(inner.lock().decode_turn, 1);
    assert_eq!(inner.lock().waiting, 0);
    assert!(poll(&mut call).is_ready());

    let mut call = std::pin::pin!(wait_for_change(&inner, 1));
    assert!(poll(&mut call).is_pending());
    // The work of the calls that the reset() rejected goes on to its turn
    reset(&inner);
    assert!(poll(&mut call).is_ready());
    assert!(!inner.lock().ready);
    assert!(inner.lock().settle_ready().is_none());
  }

  #[test]
  fn a_call_that_missed_a_change_does_not_wait() {
    let inner = before_the_tracks();
    let seen = inner.lock().changes;
    signal_tracks_ready(&inner);
    let mut call = std::pin::pin!(wait_for_change(&inner, seen));
    assert!(poll(&mut call).is_ready());
    assert_eq!(inner.lock().waiting, 0);
  }

  #[test]
  fn the_wait_for_the_tracks_ends_at_a_reset_or_a_close() {
    for close_it in [false, true] {
      let inner = before_the_tracks();
      let mut call = std::pin::pin!(work(&inner, 0).run());
      assert!(poll(&mut call).is_pending());
      // Data that came does not end it, nor does a wake
      inner.lock().wake();
      assert!(poll(&mut call).is_pending());
      if close_it {
        close(&inner);
      } else {
        reset(&inner);
      }
      let runtime = Builder::new_current_thread().build().unwrap();
      let result = reason(runtime.block_on(call));
      let expected = if close_it {
        "InvalidStateError: ImageDecoder is closed"
      } else {
        "AbortError: Aborted by reset."
      };
      assert_eq!(result, expected);
      // A call made after the reset() waits on
      if !close_it {
        let mut later = std::pin::pin!(work(&inner, 1).run());
        assert!(poll(&mut later).is_pending());
      }
    }
  }

  #[test]
  fn a_track_change_during_a_decode_drops_what_came_of_it() {
    struct SelectsAndFails(Arc<Mutex<ImageDecoderInner>>);
    impl ImageFrames for SelectsAndFails {
      fn decode(&self, _: &Work, _: usize) -> Outcome {
        self.0.lock().change_track();
        Outcome::FrameFailed
      }
    }
    let inner = decoder(b"", AVCodecID::Av1, "image/avif");
    let image = Image {
      data_len: 0,
      frame_count: 1,
      frames: Some(Box::new(SelectsAndFails(inner.clone()))),
    };
    {
      let mut guard = inner.lock();
      guard.images = vec![Arc::new(image)];
      let track = ImageTrackData::new(1, None);
      guard.tracks.lock().update(vec![track], 0);
    }
    assert!(matches!(decode_frame(&inner, 0, 0), Ok(None)));
    // The decoder of the new track did not fail
    assert!(inner.lock().frame_failed.is_none());
    inner.lock().images.clear();
  }

  #[test]
  fn a_track_change_forgets_a_failure() {
    let inner = decoder(b"", AVCodecID::Av1, "image/avif");
    {
      let mut guard = inner.lock();
      guard.frames_failed = true;
      guard.failed_frames.insert(0);
      guard.frame_failed = Some(0);
      guard.change_track();
      assert_eq!(guard.cache_epoch, 1);
      assert!(!guard.frames_failed && guard.failed_frames.is_empty());
      assert!(guard.frame_failed.is_none());
    }
  }
}
