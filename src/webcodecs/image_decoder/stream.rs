//! What reads a ReadableStream into the decoder, and how it ends

use super::decode::{FrameCall, cache_decoded_frames};
use super::failure::frame_failure_pending;
use super::failure::{
  close_if_metadata_failed, closed_on_failure, closed_on_frame_failure, frame_failed,
  take_frame_failure,
};
use super::init::ImageDecoderData;
use super::jpeg_stream::{JpegChunkReader, JpegItem, JpegRefs, release_jpeg_refs};
use super::jpeg_tries::{JpegRetries, jpeg_try_wanted};
use super::layered::layered_codec;
use super::promises::clear_pending_exception;
use super::state::ImageDecoderInner;
use super::state::wait_until;
use super::tracks::signal_tracks_ready;
use crate::ffi::AVCodecID;
use crate::webcodecs::buffer_source::Uint8ArrayCopy;
use futures::future::{Either, select};
use futures::stream::StreamExt;
use napi::bindgen_prelude::*;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

/// Read a stream until its end, an error or the close of the decoder. Ends with whether the decoder
/// failed before the data was complete: Chrome then closes it and stops reading, and `completed`
/// rejects (see `StreamEnd`).
pub(super) async fn collect(
  reader: ChunkReader,
  inner: Arc<Mutex<ImageDecoderInner>>,
  codec_id: Option<AVCodecID>,
) -> Result<StreamEnd> {
  // close() ends the collector wherever it waits.
  let close_inner = inner.clone();
  let closed = std::pin::pin!(wait_until(&close_inner, |inner| inner.close_called));
  match select(closed, std::pin::pin!(read_all(reader, inner, codec_id))).await {
    Either::Left(_) => Ok(StreamEnd::Aborted(true)),
    Either::Right((end, _)) => end,
  }
}

async fn read_all(
  mut reader: ChunkReader,
  inner: Arc<Mutex<ImageDecoderInner>>,
  codec_id: Option<AVCodecID>,
) -> Result<StreamEnd> {
  let data_complete = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?
    .complete
    .clone();
  let mut next_probe_size = 1usize;
  let jpeg = matches!(reader, ChunkReader::Jpeg(_));
  let mut retries = JpegRetries::default();
  // A PNG or a WebP is read again for every chunk: like Chrome, which reads each chunk, its
  // header and each frame count once the read of the chunk that brings their bytes is done
  // (see `layered_frames`).
  let layered = layered_codec(codec_id);
  let watch_failure = layered
    || matches!(
      codec_id,
      Some(AVCodecID::Gif | AVCodecID::Bmp | AVCodecID::Av1)
    );

  loop {
    // Like Chrome's close, a GIF, BMP, PNG, WebP or AVIF decoder that a failure closed (a
    // decode() of a frame that fails it) stops reading at once, and `completed` rejects
    // while the data is not complete.
    let item = if watch_failure {
      match select(
        std::pin::pin!(reader.next()),
        std::pin::pin!(wait_until(
          &inner,
          ImageDecoderInner::closed_on_frame_failure
        )),
      )
      .await
      {
        Either::Left((item, _)) => item,
        Either::Right(((), _)) => {
          return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
        }
      }
    } else {
      reader.next().await
    };
    let Some(item) = item else {
      break;
    };
    let (chunk, arrival) = match item {
      Ok(StreamItem::Chunk(chunk, arrival)) => {
        if jpeg {
          retries.chunk(&chunk);
        }
        let arrival =
          arrival.filter(|&epoch| jpeg_try_wanted(&inner, epoch) && retries.run(&inner, epoch));
        (chunk, arrival)
      }
      // A JPEG decode() that waits tries the data so far, here, in the order of the
      // stream's results, as Chrome's decoder thread does (`FrameCall::Arrival`).
      Ok(StreamItem::Decode(epoch)) => {
        // Like Chrome's decoder thread, a decoder that failed fails the try at once
        // (ImageDecoderCore::Decode): the decode() that posted it applies the failure, and
        // its answer comes before what the stream sends later (the end, say).
        if take_frame_failure(&inner, epoch) {
          signal_tracks_ready(&inner);
          continue;
        }
        if jpeg_try_wanted(&inner, epoch) && retries.run(&inner, epoch) {
          let decode_inner = inner.clone();
          let tried = spawn_blocking(move || {
            cache_decoded_frames(&decode_inner, FrameCall::Arrival(epoch), false, false)
          })
          .await;
          // A rejected metadata closes the decoder here, as for a probe.
          if close_if_metadata_failed(&inner) {
            return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
          }
          // A frame failure does not: Chrome applies a failed decode on the main thread,
          // in a task of its own, and a reset() made before that drops it
          // (ImageDecoderExternal::OnDecodeReady). The decode() that waits applies it on
          // the JS thread (`apply_frame_failure`). Either way the header is fine: the
          // tracks are ready, and the decode() wakes.
          if matches!(tried, Ok(Ok(()))) || frame_failed(&inner) {
            signal_tracks_ready(&inner);
          }
        }
        continue;
      }
      // A decode() closed the decoder on a frame failure (`apply_frame_failure`): like
      // Chrome's close, the stream is no longer read, and `completed` rejects.
      Ok(StreamItem::Failed) => {
        if closed_on_failure(&inner) {
          return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
        }
        continue;
      }
      Err(error) => {
        // The decoder closed on a failure before the error (a rejected metadata, or a
        // frame failure that a decode() applied): like Chrome, that close rejects
        // `completed`, and the stream is no longer read.
        if close_if_metadata_failed(&inner)
          || closed_on_failure(&inner)
          || (layered && closed_on_frame_failure(&inner))
        {
          return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
        }
        // A stream error is terminal. Like Chrome, decode the data that came, as at EOF,
        // and mark the input complete before waking decode waiters so they reject instead
        // of waiting for an update that can never arrive. A JPEG frame failure found
        // before the error that a decode() has not applied yet comes first: the JS thread
        // decides (`end_with_frame_failure`).
        let pending = begin_terminal_refresh(&inner);
        let final_inner = inner.clone();
        let _ =
          spawn_blocking(move || cache_decoded_frames(&final_inner, FrameCall::Probe, true, true))
            .await;
        // A metadata that this refresh rejects closes the decoder, and `completed` rejects
        // with the error. So does a close on a failure that a decode() made meanwhile,
        // unless the failure was pending: the JS thread decides. A frame failure that the
        // refresh finds is only recorded (see `ImageDecoderInner::frame_failed`).
        if close_if_metadata_failed(&inner)
          || (!pending && closed_on_failure(&inner))
          || (layered && closed_on_frame_failure(&inner))
        {
          return Err(error);
        }
        if let Ok(mut inner_guard) = inner.lock() {
          if pending {
            inner_guard.end_deferred = true;
          } else {
            inner_guard.set_complete();
          }
        }
        signal_tracks_ready(&inner);
        if pending {
          return Ok(StreamEnd::FrameFailure(Some(error)));
        }
        return Err(error);
      }
    };
    let buffered_len = {
      let mut inner_guard = inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
      match &mut inner_guard.data {
        ImageDecoderData::Vec(data) => data.extend_from_slice(&chunk),
        _ => inner_guard.data = ImageDecoderData::Vec(chunk.into_vec()),
      }
      match &inner_guard.data {
        ImageDecoderData::Vec(data) => data.len(),
        _ => 0,
      }
    };

    // A chunk that came to an idle JPEG stream while a decode() waits is decoded now,
    // before the reader sees what came with it (the close, say), as Chrome does, unless
    // the try can only give what the last one gave (`JpegRetries`).
    let probe = buffered_len >= next_probe_size || layered;
    if probe || arrival.is_some() {
      let call = arrival.map_or(FrameCall::Probe, FrameCall::Arrival);
      let probe_inner = inner.clone();
      let tried =
        spawn_blocking(move || cache_decoded_frames(&probe_inner, call, false, false)).await;
      // A rejected metadata closes the decoder at once. A frame failure does not (see
      // `StreamItem::Decode`): a decode() that waits wakes and applies it. A PNG or a WebP
      // has drawn the whole frames of the chunk by now, and stored them with the track.
      if close_if_metadata_failed(&inner) || (layered && closed_on_frame_failure(&inner)) {
        return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
      }
      if matches!(tried, Ok(Ok(()))) || frame_failed(&inner) {
        signal_tracks_ready(&inner);
      }
      if probe {
        next_probe_size = buffered_len.saturating_mul(2).max(next_probe_size * 2);
      }
    }
  }

  // Refresh once at EOF so animated images include frames that arrived
  // after an early successful probe. Like Chrome, the data is complete only
  // once it is decoded: a metadata rejected here still rejects `completed`
  // (not for an AVIF that lacks a box, see `cache_decoded_frames`).
  // A JPEG frame failure found before the end that a decode() has not applied yet comes
  // first, as Chrome's failed decode does: the JS thread decides (`end_with_frame_failure`).
  let pending = begin_terminal_refresh(&inner);
  let final_inner = inner.clone();
  let _ =
    spawn_blocking(move || cache_decoded_frames(&final_inner, FrameCall::Probe, true, true)).await;
  if close_if_metadata_failed(&inner)
    || closed_on_failure(&inner)
    || (layered && closed_on_frame_failure(&inner))
  {
    return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
  }
  if let Ok(mut inner_guard) = inner.lock() {
    if pending {
      inner_guard.end_deferred = true;
    } else {
      inner_guard.set_complete();
    }
  }
  signal_tracks_ready(&inner);
  if pending {
    return Ok(StreamEnd::FrameFailure(None));
  }
  Ok(StreamEnd::Aborted(false))
}

/// Mark a stream EOF or error before starting its final refresh. The return value lets the
/// collector defer its end to a pending JPEG frame failure.
pub(super) fn begin_terminal_refresh(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  inner.lock().is_ok_and(|mut guard| {
    guard.all_data = true;
    guard.terminal_stream = true;
    frame_failure_pending(&guard)
  })
}

/// How the collector of a stream ends. `completed` settles on the JS thread.
pub(super) enum StreamEnd {
  /// Whether `completed` rejects with AbortError: the decoder closed on a failure before the
  /// data was complete (Chrome then stops reading). Otherwise it resolves.
  Aborted(bool),
  /// The stream ended (or failed, with this error) while a JPEG frame failure found before the
  /// end waited for a decode() to apply it (`end_with_frame_failure`)
  FrameFailure(Option<Error>),
}

/// On the JS thread, for `StreamEnd::FrameFailure`. Chrome's failed decode comes before the end
/// (ImageDecoderExternal::OnDecodeReady, then OnMetadata). With no reset() since the decode()
/// that owns it, the decoder closes now (if that decode() has not closed it yet): the decode()
/// calls still pending reject (`closed_error`), and `completed` rejects. A reset() made before
/// drops it, as Chrome's reset() drops the result of a decode in flight: the data is complete,
/// `completed` settles as at any end, and the next decode() fails and closes the decoder.
/// Returns whether `completed` rejects with AbortError.
pub(super) fn end_with_frame_failure(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  let Ok(mut guard) = inner.lock() else {
    return false;
  };
  if frame_failure_pending(&guard) {
    guard.close();
  }
  // Closed on the failure, before the end or, by a decode() made after it, once the data was
  // complete (`apply_frame_failure`)
  if guard.closed && guard.failed() {
    return !guard.complete.load(Ordering::Acquire);
  }
  guard.set_complete();
  drop(guard);
  signal_tracks_ready(inner);
  false
}

/// What the collector reads of a stream
pub(super) enum StreamItem {
  /// A chunk, and, when a JPEG decode() that waits tries it at once (`FrameCall::Arrival`), the
  /// `cache_epoch` then (see `jpeg_try_wanted`)
  Chunk(Uint8ArrayCopy, Option<u64>),
  /// A JPEG decode() that waits tries the data so far (made when `cache_epoch` was this)
  Decode(u64),
  /// A JPEG decode() closed the decoder on a frame failure (`apply_frame_failure`)
  Failed,
}

/// What the JS thread needs of a decoder's stream once it reads no more
#[derive(Clone)]
pub(super) enum StreamHandle {
  Any(ReaderCancelHandle),
  Jpeg(Weak<Mutex<JpegRefs>>),
}

/// On the JS thread
impl StreamHandle {
  /// Like Chrome, a decoder that closes cancels its stream. Runs the source's cancel(), and does
  /// nothing once the stream ended.
  pub(super) fn cancel(&self, env: &Env) {
    match self {
      Self::Any(reader) => {
        let _ = reader.cancel_on_js_thread(env, None);
      }
      Self::Jpeg(refs) => {
        let cancel = refs
          .upgrade()
          .and_then(|refs| refs.lock().ok()?.cancel.take());
        let cancelled = cancel.map(|cancel| {
          let promise = cancel.borrow_back(env)?.call(())?;
          // Nobody waits for a cancel() that fails.
          promise.catch(|_: CallbackContext<Unknown>| Ok(()))?;
          Ok::<_, Error>(())
        });
        if let Some(Err(_)) = cancelled {
          clear_pending_exception(env);
        }
      }
    }
  }

  /// The collector is done.
  pub(super) fn release(&self) {
    if let Self::Jpeg(refs) = self
      && let Some(refs) = refs.upgrade()
    {
      release_jpeg_refs(&refs);
    }
  }
}

/// The chunks of a stream (JPEG: with the decode tries, see `JpegItem`)
pub(super) enum ChunkReader {
  Any(Reader<Uint8ArrayCopy>),
  Jpeg(JpegChunkReader),
}

impl ChunkReader {
  pub(super) async fn next(&mut self) -> Option<Result<StreamItem>> {
    match self {
      Self::Any(reader) => reader
        .next()
        .await
        .map(|item| item.map(|chunk| StreamItem::Chunk(chunk, None))),
      Self::Jpeg(reader) => match reader.items.recv().await? {
        JpegItem::Chunk(chunk, arrival) => Some(Ok(StreamItem::Chunk(chunk, arrival))),
        JpegItem::Decode(epoch) => Some(Ok(StreamItem::Decode(epoch))),
        JpegItem::Failed => Some(Ok(StreamItem::Failed)),
        JpegItem::End => None,
        JpegItem::Error(error) => Some(Err(error)),
      },
    }
  }
}

#[cfg(test)]
mod tests {
  use super::super::decode::decode_cached_frame;
  use super::super::failure::apply_frame_failure;
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{TWELVE_BIT_JPEG, failed_open_jpeg_stream, reset};
  use super::end_with_frame_failure;
  use std::sync::atomic::Ordering;
  use std::sync::{Arc, Mutex};

  /// `failed_open_jpeg_stream`, once the JS thread has read the end of the stream (the collector
  /// has not taken it yet)
  fn failed_ended_jpeg_stream(data: &[u8]) -> Arc<Mutex<ImageDecoderInner>> {
    let inner = failed_open_jpeg_stream(data);
    inner.lock().unwrap().stream_ended = true;
    inner
  }

  /// What the collector does at the end with a frame failure that waits for a decode() of the
  /// current epoch: the data is all here, and the JS thread decides (`StreamEnd::FrameFailure`)
  fn take_the_end(inner: &Arc<Mutex<ImageDecoderInner>>) {
    let mut guard = inner.lock().unwrap();
    guard.all_data = true;
    guard.end_deferred = true;
  }

  #[test]
  fn the_end_of_a_jpeg_stream_comes_after_a_frame_failure_found_before_it() {
    // The JS step at the end comes first, or the decode() that owns the failure
    for end_first in [true, false] {
      let inner = failed_ended_jpeg_stream(TWELVE_BIT_JPEG);
      // The decode() waits for the end
      assert!(matches!(decode_cached_frame(&inner, 0, 0), Ok(None)));
      take_the_end(&inner);
      let aborted = if end_first {
        // No reset() since the try: Chrome's failed decode comes before its end, so the decoder
        // closes, and `completed` rejects
        let aborted = end_with_frame_failure(&inner);
        assert!(inner.lock().unwrap().closed);
        let error = decode_cached_frame(&inner, 0, 0).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 0, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        aborted
      } else {
        let error = decode_cached_frame(&inner, 0, 0).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 0, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        assert!(inner.lock().unwrap().closed);
        end_with_frame_failure(&inner)
      };
      assert!(aborted, "end first: {end_first}");
      assert!(!inner.lock().unwrap().complete.load(Ordering::Acquire));
    }
  }

  #[test]
  fn a_reset_before_the_end_of_a_jpeg_stream_keeps_the_frame_failure_and_completes_the_data() {
    for end_first in [true, false] {
      let inner = failed_ended_jpeg_stream(TWELVE_BIT_JPEG);
      reset(&inner);
      // A decode() made after the reset() and the end waits for the end
      assert!(matches!(decode_cached_frame(&inner, 0, 1), Ok(None)));
      take_the_end(&inner);
      // The reset() dropped the failure, like Chrome's: the data is complete and `completed`
      // settles as at any end, then the decode() fails and closes the decoder on the JS thread.
      // Whichever comes first on the JS thread.
      let aborted = if end_first {
        let aborted = end_with_frame_failure(&inner);
        assert!(!inner.lock().unwrap().closed);
        let error = decode_cached_frame(&inner, 0, 1).err().unwrap();
        apply_frame_failure(&inner, 1, 0, error);
        aborted
      } else {
        let error = decode_cached_frame(&inner, 0, 1).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 1, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        end_with_frame_failure(&inner)
      };
      assert!(!aborted, "end first: {end_first}");
      let guard = inner.lock().unwrap();
      assert!(guard.closed);
      assert!(guard.complete.load(Ordering::Acquire));
    }
  }
}
