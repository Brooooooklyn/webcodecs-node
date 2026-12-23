//! How failures reject the decode() calls and close the decoder

use super::jpeg_stream::JpegItem;
use super::state::ImageDecoderInner;
use crate::webcodecs::error::{abort_error, invalid_state_error};
use napi::bindgen_prelude::*;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Like Chrome, a reset() made after a decode() call rejects it with AbortError, in every format.
/// The reset() rejects it at once (`ImageDecoder::reset`); its work ends here, on the call's turn,
/// with what it found dropped, and gives the turn to the next call, so the calls made after the
/// reset() do not wait for its result. A close() also moves `cache_epoch`; the work then gets the
/// error of a closed decoder (`closed_error`).
pub(super) fn abort_if_reset(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> Result<()> {
  let guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if !guard.closed && guard.cache_epoch != epoch {
    return Err(abort_error("Aborted by reset."));
  }
  Ok(())
}

/// The RangeError of a decode() of a frame that the image does not have.
pub(super) fn frame_index_error(frame_index: usize, frame_count: usize) -> Error {
  Error::new(
    Status::InvalidArg,
    format!("RangeError: Frame index {frame_index} out of bounds (image has {frame_count} frames)"),
  )
}

/// The RangeError of a decode() of a frame whose data never came.
pub(super) fn unexpected_end(frame_index: usize) -> Error {
  Error::new(
    Status::InvalidArg,
    format!(
      "RangeError: Unexpected end of image. Request for frame index {frame_index} can't be satisfied."
    ),
  )
}

/// The error of a decode() that finds the decoder closed. When the decoder closed because its
/// metadata was rejected, a frame failed (JPEG) or every frame failed (GIF, BMP), Chrome rejects
/// the decodes still pending with EncodingError.
pub(super) fn closed_error(inner: &ImageDecoderInner, frame_index: usize) -> Error {
  if inner.failed() || inner.frames_failed {
    return frame_failure(frame_index);
  }
  invalid_state_error("ImageDecoder is closed")
}

/// The error of a decode() whose own work, made when `cache_epoch` was `epoch`, failed. A JPEG
/// frame failure leaves the decoder open: the decode() applies it on the JS thread
/// (`apply_frame_failure`). A rejected metadata closes the decoder here, unless a reset() came
/// while the work ran.
pub(super) fn decode_failure(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  epoch: u64,
  frame_index: usize,
  error: Error,
) -> Error {
  let Ok(mut guard) = inner.lock() else {
    return error;
  };
  if !guard.closed {
    if guard.frame_failed.is_some() {
      return frame_failure(frame_index);
    }
    if guard.cache_epoch != epoch || !guard.tracks.failed.load(Ordering::Acquire) {
      return error;
    }
    guard.close();
  }
  if guard.failed() {
    closed_error(&guard, frame_index)
  } else {
    error
  }
}

/// Like Chrome, a WebP frame that fails fails the decoder at once (WEBPImageDecoder::Decode,
/// SetFailed), while more data can come too: the decode() of `frame_index`, made when
/// `cache_epoch` was `epoch`, rejects, the decoder closes, and the decode() calls still pending
/// reject with EncodingError (`closed_error`). Not for a decode() that a reset() made stale: like
/// Chrome, whose reset() drops the result of a decode in flight, it rejects with AbortError
/// (`abort_if_reset`), and the decoder stays failed: the next decode() closes it.
pub(super) fn fail_webp_decoder(
  guard: &mut ImageDecoderInner,
  epoch: u64,
  frame_index: usize,
) -> Error {
  guard.frames_failed = true;
  if guard.cache_epoch == epoch {
    guard.close();
  }
  frame_failure(frame_index)
}

/// The EncodingError of a decode() whose frame failed
pub(super) fn frame_failure(frame_index: usize) -> Error {
  Error::new(
    Status::GenericFailure,
    format!("Failed to decode frame at index {frame_index}"),
  )
}

/// On the JS thread, as a decode() made when `cache_epoch` was `epoch` rejects with `error`: a
/// frame failure that left the decoder open (`decode_frame`: a JPEG frame, or every frame
/// of a GIF or BMP) closes it now. Chrome applies a failed decode the same way, on the main
/// thread in a task of its own (ImageDecoderExternal::OnDecodeReady, SetFailed), so a reset()
/// made in the meantime, even in the same task as the decode(), drops it: the call rejects with
/// AbortError and the decoder stays failed for the next decode(). A close() made first wins
/// (`closed_error`).
pub(super) fn apply_frame_failure(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  epoch: u64,
  frame_index: usize,
  error: Error,
) -> Error {
  if error.reason != frame_failure(frame_index).reason {
    return error;
  }
  let Ok(mut guard) = inner.lock() else {
    return error;
  };
  if !guard.closed {
    if guard.cache_epoch != epoch {
      return abort_error("Aborted by reset.");
    }
    if guard.frame_failed.is_none() && !guard.frames_failed {
      return error;
    }
    // A failure kept from before a reset(), while the JS thread has yet to settle the end of the
    // stream (`end_deferred`): this decode() was made after the end was read (a try it posted
    // would own the failure, see `take_frame_failure`). Chrome answers the end first
    // (OnMetadata), so the data is complete and `completed` resolves (see `StreamEnd`).
    if guard.end_deferred && !frame_failure_pending(&guard) {
      guard.complete.store(true, Ordering::Release);
    }
    guard.close();
    // The collector stops reading, like Chrome's close (`StreamItem::Failed`)
    guard.send_jpeg_item(JpegItem::Failed);
  }
  closed_error(&guard, frame_index)
}

/// For the try of the data so far that a decode() posted when `cache_epoch` was `epoch`
/// (`StreamItem::Decode`): when a frame failure is already recorded and no reset() came since
/// the decode(), the try fails at once and the failure is now this epoch's. Returns whether it
/// did.
pub(super) fn take_frame_failure(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> bool {
  let Ok(mut guard) = inner.lock() else {
    return false;
  };
  if guard.closed || guard.cache_epoch != epoch || guard.frame_failed.is_none() {
    return false;
  }
  guard.frame_failed = Some(epoch);
  true
}

/// Whether a JPEG frame failure waits for a decode() of the current epoch to apply it: no reset()
/// came since the work that found it (see `ImageDecoderInner::frame_failed`).
pub(super) fn frame_failure_pending(inner: &ImageDecoderInner) -> bool {
  !inner.closed && inner.frame_failed == Some(inner.cache_epoch)
}

/// Whether the decoder closed on a failure, not on a close()
pub(super) fn closed_on_failure(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  inner
    .lock()
    .is_ok_and(|guard| guard.closed && guard.failed())
}

/// Whether the decoder closed on a metadata or frame failure
pub(super) fn closed_on_frame_failure(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  inner
    .lock()
    .is_ok_and(|guard| guard.closed_on_frame_failure())
}

/// Reject the metadata. The caller then closes the decoder with `close_if_metadata_failed`.
/// `at_end`: the data ends before the header does. Chrome finds that only once all the data is
/// in, so the data is complete and `completed` resolves.
pub(super) fn reject_metadata(inner: &Arc<Mutex<ImageDecoderInner>>, at_end: bool) -> Error {
  if let Ok(guard) = inner.lock()
    && !guard.closed
  {
    guard.tracks.failed.store(true, Ordering::Release);
    if at_end {
      guard.complete.store(true, Ordering::Release);
    }
  }
  invalid_state_error("Failed to retrieve track metadata.")
}

/// Close the decoder if its metadata was rejected (`tracks.ready` rejects): the decode() calls
/// still pending reject (see `closed_error`). Like Chrome (ImageDecoderExternal::OnMetadata),
/// whatever reset() came since. Returns whether it was rejected.
pub(super) fn close_if_metadata_failed(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  let Ok(mut guard) = inner.lock() else {
    return false;
  };
  let failed = guard.tracks.failed.load(Ordering::Acquire);
  if failed && !guard.closed {
    guard.close();
  }
  failed
}

/// Whether a frame failed (see `ImageDecoderInner::frame_failed`)
pub(super) fn frame_failed(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  inner.lock().is_ok_and(|guard| guard.frame_failed.is_some())
}
