//! What reads a ReadableStream into the decoder, and how it ends

use super::cores::Core;
use super::failure::frame_failure_pending;
use super::failure::{
  close_if_metadata_failed, closed_on_failure, closed_on_frame_failure, frame_failed,
  take_frame_failure,
};
use super::jpeg_tries::{JpegRetries, jpeg_try_wanted};
use super::read::{FrameCall, read, read_data, reads_every_chunk};
use super::state::ImageDecoderInner;
use super::state::{item_handled, signal_tracks_ready, wait_until};
use super::stream_reader::{StreamItem, StreamReader};
use crate::ffi::AVCodecID;
use futures::future::{Either, select};
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Read a stream until its end, an error or the close of the decoder. Ends with whether the decoder
/// failed before the data was complete: Chrome then closes it and stops reading, and `completed`
/// rejects (see `StreamEnd`).
pub(super) async fn collect(
  reader: StreamReader,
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

/// What the JS thread has sent, in its order
struct Items {
  reader: StreamReader,
  /// Those that are here already (see `up_to_last_try`)
  early: VecDeque<StreamItem>,
}

impl Items {
  async fn next(&mut self) -> Option<StreamItem> {
    match self.early.pop_front() {
      Some(item) => Some(item),
      None => self.reader.items.recv().await,
    }
  }

  /// Takes what is here already up to the last try of a JPEG for the decode() calls of this epoch.
  /// Not what comes after it: whether the frame is RGB depends on which data was tried.
  fn up_to_last_try(&mut self, epoch: u64) -> impl Iterator<Item = StreamItem> {
    while let Ok(item) = self.reader.items.try_recv() {
      self.early.push_back(item);
    }
    let mut count = 0;
    for (i, item) in self.early.iter().enumerate() {
      match item {
        StreamItem::Chunk(_, None) => {}
        StreamItem::Chunk(_, Some(tried)) | StreamItem::Decode(tried) if *tried == epoch => {
          count = i + 1;
        }
        _ => break,
      }
    }
    self.early.drain(..count)
  }
}

/// Adds a chunk to the data
fn append(inner: &Arc<Mutex<ImageDecoderInner>>, chunk: &[u8]) {
  Arc::make_mut(&mut inner.lock().data).extend_from_slice(chunk);
}

/// Decodes the data so far of a JPEG for a decode() made when `cache_epoch` was `epoch`
/// (`FrameCall::Arrival`). A reset() while it waits for a core drops the try, so with many decoders at
/// work the frame can later be YUV planes where it is else BGRX. Chrome does the same.
async fn try_frame(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  epoch: u64,
  items: &mut Items,
  retries: &mut JpegRetries,
) -> Result<()> {
  if !inner.lock().ready {
    // The tracks do not wait for the frames of other decoders
    read(inner, false, false).await?;
    signal_tracks_ready(inner);
  }
  let core = Core::for_frame(inner, epoch).await;
  // The tries that came meanwhile need no decode of their own, and no other wait for a core: this
  // one finds what they would. A decoder that failed answers each of them (`take_frame_failure`).
  if !frame_failed(inner) {
    for item in items.up_to_last_try(epoch) {
      if let StreamItem::Chunk(chunk, _) = item {
        retries.chunk(&chunk);
        append(inner, &chunk);
      }
      item_handled(inner);
    }
  }
  retries.run(inner, epoch);
  let inner = inner.clone();
  // Decodes nothing after a reset()
  let decode = move || read_data(&inner, FrameCall::Arrival(epoch), false, false);
  core.run(decode).await?
}

async fn read_all(
  reader: StreamReader,
  inner: Arc<Mutex<ImageDecoderInner>>,
  codec_id: Option<AVCodecID>,
) -> Result<StreamEnd> {
  let data_complete = inner.lock().complete.clone();
  let mut next_probe_size = 1usize;
  let jpeg = codec_id == Some(AVCodecID::Mjpeg);
  let mut retries = JpegRetries::default();
  let mut items = Items {
    reader,
    early: VecDeque::new(),
  };
  let every_chunk = reads_every_chunk(codec_id);
  let mut first = true;

  loop {
    if !std::mem::take(&mut first) {
      item_handled(&inner);
    }
    // Like Chrome's close, a decoder that a failure closed (a decode() of a frame that fails it)
    // stops reading at once, and `completed` rejects while the data is not complete. For a JPEG,
    // that comes in the order of the stream's results (`StreamItem::Failed`).
    let item = if !jpeg {
      match select(
        std::pin::pin!(items.next()),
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
      items.next().await
    };
    let (chunk, arrival) = match item {
      None | Some(StreamItem::End) => break,
      Some(StreamItem::Chunk(chunk, arrival)) => {
        if jpeg {
          retries.chunk(&chunk);
        }
        let arrival =
          arrival.filter(|&epoch| jpeg_try_wanted(&inner, epoch) && retries.run(&inner, epoch));
        (chunk, arrival)
      }
      // A JPEG decode() that waits tries the data so far, here, in the order of the
      // stream's results, as Chrome's decoder thread does (`FrameCall::Arrival`).
      Some(StreamItem::Decode(epoch)) => {
        // Like Chrome's decoder thread, a decoder that failed fails the try at once
        // (ImageDecoderCore::Decode): the decode() that posted it applies the failure, and
        // its answer comes before what the stream sends later (the end, say).
        if take_frame_failure(&inner, epoch) {
          signal_tracks_ready(&inner);
          continue;
        }
        if jpeg_try_wanted(&inner, epoch) && retries.run(&inner, epoch) {
          let tried = try_frame(&inner, epoch, &mut items, &mut retries).await;
          // A rejected metadata closes the decoder here, as for a probe.
          if close_if_metadata_failed(&inner) {
            return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
          }
          // A frame failure does not: Chrome applies a failed decode on the main thread,
          // in a task of its own, and a reset() made before that drops it
          // (ImageDecoderExternal::OnDecodeReady). The decode() that waits applies it on
          // the JS thread (`apply_frame_failure`). Either way the header is fine: the
          // tracks are ready, and the decode() wakes.
          if tried.is_ok() || frame_failed(&inner) {
            signal_tracks_ready(&inner);
          }
        }
        continue;
      }
      // A decode() closed the decoder on a frame failure (`apply_frame_failure`): like
      // Chrome's close, the stream is no longer read, and `completed` rejects.
      Some(StreamItem::Failed) => {
        if closed_on_failure(&inner) {
          return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
        }
        continue;
      }
      Some(StreamItem::Error(error)) => {
        // The decoder closed on a failure before the error (a rejected metadata, or a
        // frame failure that a decode() applied): like Chrome, that close rejects
        // `completed`, and the stream is no longer read.
        if close_if_metadata_failed(&inner)
          || closed_on_failure(&inner)
          || (every_chunk && closed_on_frame_failure(&inner))
        {
          return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
        }
        // A stream error is terminal. Like Chrome, decode the data that came, as at EOF,
        // and mark the input complete before waking decode waiters so they reject instead
        // of waiting for an update that can never arrive. A JPEG frame failure found
        // before the error that a decode() has not applied yet comes first: the JS thread
        // decides (`end_with_frame_failure`).
        let pending = begin_terminal_refresh(&inner);
        let _ = read(&inner, true, true).await;
        // A metadata that this refresh rejects closes the decoder, and `completed` rejects
        // with the error. So does a close on a failure that a decode() made meanwhile,
        // unless the failure was pending: the JS thread decides. A frame failure that the
        // refresh finds is only recorded (see `ImageDecoderInner::frame_failed`).
        if close_if_metadata_failed(&inner)
          || (!pending && closed_on_failure(&inner))
          || (every_chunk && closed_on_frame_failure(&inner))
        {
          return Err(error);
        }
        if pending {
          inner.lock().end_deferred = true;
        } else {
          inner.lock().set_complete();
        }
        signal_tracks_ready(&inner);
        if pending {
          return Ok(StreamEnd::FrameFailure(Some(error)));
        }
        return Err(error);
      }
    };
    append(&inner, &chunk);

    // A chunk that came to an idle JPEG stream while a decode() waits is decoded now,
    // before the reader sees what came with it (the close, say), as Chrome does, unless
    // the try can only give what the last one gave (`JpegRetries`).
    let probe = inner.lock().data.len() >= next_probe_size || every_chunk;
    if probe || arrival.is_some() {
      let tried = match arrival {
        Some(epoch) => try_frame(&inner, epoch, &mut items, &mut retries).await,
        None => read(&inner, false, false).await,
      };
      // A rejected metadata closes the decoder at once. A frame failure does not (see
      // `StreamItem::Decode`): a decode() that waits wakes and applies it.
      if close_if_metadata_failed(&inner) || (every_chunk && closed_on_frame_failure(&inner)) {
        return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
      }
      if tried.is_ok() || frame_failed(&inner) {
        signal_tracks_ready(&inner);
      }
      if probe {
        next_probe_size = inner.lock().data.len().saturating_mul(2);
      }
    }
  }

  // Refresh once at EOF so animated images include frames that arrived
  // after an early successful probe. Like Chrome, the data is complete only
  // once it is decoded: a metadata rejected here still rejects `completed`
  // (not for an AVIF that lacks a box, see `read_data`).
  // A JPEG frame failure found before the end that a decode() has not applied yet comes
  // first, as Chrome's failed decode does: the JS thread decides (`end_with_frame_failure`).
  let pending = begin_terminal_refresh(&inner);
  let _ = read(&inner, true, true).await;
  if close_if_metadata_failed(&inner)
    || closed_on_failure(&inner)
    || (every_chunk && closed_on_frame_failure(&inner))
  {
    return Ok(StreamEnd::Aborted(!data_complete.load(Ordering::Acquire)));
  }
  if pending {
    inner.lock().end_deferred = true;
  } else {
    inner.lock().set_complete();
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
  let mut guard = inner.lock();
  guard.all_data = true;
  frame_failure_pending(&guard)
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
  let mut guard = inner.lock();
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

/// On the JS thread, for a collector that ended with an error. After an error of the stream, the
/// data is complete or the decoder closed. Else the collector panicked, and nobody reads on: the
/// decoder fails, so that the decode() calls that wait for data reject. Returns whether it did.
pub(super) fn end_with_panic(inner: &Arc<Mutex<ImageDecoderInner>>) -> bool {
  let mut guard = inner.lock();
  if guard.closed || guard.complete.load(Ordering::Acquire) {
    return false;
  }
  guard.metadata_failed = true;
  guard.close();
  true
}

#[cfg(test)]
mod tests {
  use super::super::decode::{DecodeWork, decode_frame};
  use super::super::failure::apply_frame_failure;
  use super::super::state::ImageDecoderInner;
  use super::super::stream_reader::StreamItem;
  use super::super::testing::{
    JPEG_420, TWELVE_BIT_JPEG, all_frames, failed_open_jpeg_stream, poll, poll_until, reason,
    reset, stream_of, unread_decoder,
  };
  use super::{StreamEnd, collect, end_with_frame_failure, end_with_panic};
  use crate::ffi::AVCodecID;
  use crate::webcodecs::VideoPixelFormat;
  use napi::tokio::runtime::Builder;
  use parking_lot::Mutex;
  use std::sync::Arc;
  use std::sync::atomic::Ordering;
  use std::task::Poll;

  const PNG: &[u8] = include_bytes!("../../../__test__/fixtures/test.png");

  #[test]
  fn a_png_in_many_chunks_is_read_after_each_of_them() {
    let inner = unread_decoder(b"", AVCodecID::Png, true);
    let chunks = PNG.chunks(PNG.len().div_ceil(100));
    assert!(chunks.len() > usize::BITS as usize);
    let items = chunks.map(|chunk| StreamItem::Chunk(chunk.to_vec().into(), None));
    let reader = stream_of(&inner, items.chain([StreamItem::End]));
    let runtime = Builder::new_current_thread().build().unwrap();
    let end = runtime.block_on(collect(reader, inner.clone(), Some(AVCodecID::Png)));
    assert!(matches!(end, Ok(StreamEnd::Aborted(false))));
    let decode = DecodeWork::first(&inner).run();
    assert_eq!(reason(runtime.block_on(decode)), "ok");
  }

  #[test]
  fn the_tries_of_a_jpeg_that_wait_for_a_core_need_one_decode() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let _context = runtime.enter();
    let all = runtime.block_on(all_frames());
    let inner = unread_decoder(b"", AVCodecID::Mjpeg, true);
    inner.lock().jpeg_requests = 1;
    let [start, middle, end] =
      [0..650, 650..800, 800..JPEG_420.len()].map(|part| JPEG_420[part].to_vec());
    let items = [
      StreamItem::Chunk(start.into(), Some(0)),
      StreamItem::Decode(0),
      StreamItem::Chunk(middle.into(), None),
      StreamItem::Chunk(end.into(), Some(0)),
      StreamItem::End,
    ];
    let reader = stream_of(&inner, items);
    let mut collected = std::pin::pin!(collect(reader, inner.clone(), Some(AVCodecID::Mjpeg)));
    // The tracks need no core, the try does
    let _ = poll_until(&mut collected, |_| inner.lock().ready);
    assert!(poll(&mut collected).is_pending());
    assert_eq!(inner.lock().data.len(), 650);
    // The try gets one core, and another one would never come
    let mut later = std::pin::pin!(all_frames());
    assert!(poll(&mut later).is_pending());
    drop(all);
    // The decode can be over at once
    let mut end = poll_until(&mut collected, |_| inner.lock().data.len() > 650);
    let _all = poll_until(&mut later, Poll::is_ready);
    if end.is_pending() {
      end = poll_until(&mut collected, Poll::is_ready);
    }
    assert!(matches!(end, Poll::Ready(Ok(StreamEnd::Aborted(false)))));
    // The frame of a try that did not know of the end
    let frame = inner.lock().frames.get(0).unwrap();
    assert_eq!(frame.format, VideoPixelFormat::BGRX);
  }

  #[test]
  fn a_decode_does_not_wait_for_a_collector_that_panicked() {
    let runtime = Builder::new_current_thread().build().unwrap();
    for ready in [false, true] {
      let inner = unread_decoder(b"", AVCodecID::Png, true);
      inner.lock().ready = ready;
      let mut decode = std::pin::pin!(DecodeWork::first(&inner).run());
      if !ready {
        assert!(poll(&mut decode).is_pending());
      }
      assert!(end_with_panic(&inner));
      assert_eq!(
        reason(runtime.block_on(decode)),
        "Failed to decode frame at index 0"
      );
      assert_eq!(
        reason(inner.lock().settle_ready().unwrap()),
        "InvalidStateError: Failed to retrieve track metadata."
      );
    }
    // After an error of the stream, there is nothing to do
    let inner = unread_decoder(PNG, AVCodecID::Png, true);
    inner.lock().set_complete();
    assert!(!end_with_panic(&inner));
    assert!(!inner.lock().closed);
  }

  /// `failed_open_jpeg_stream`, once the JS thread has read the end of the stream (the collector
  /// has not taken it yet)
  fn failed_ended_jpeg_stream(data: &[u8]) -> Arc<Mutex<ImageDecoderInner>> {
    let inner = failed_open_jpeg_stream(data);
    inner.lock().stream_ended = true;
    inner
  }

  /// What the collector does at the end with a frame failure that waits for a decode() of the
  /// current epoch: the data is all here, and the JS thread decides (`StreamEnd::FrameFailure`)
  fn take_the_end(inner: &Arc<Mutex<ImageDecoderInner>>) {
    let mut guard = inner.lock();
    guard.all_data = true;
    guard.end_deferred = true;
  }

  #[test]
  fn the_end_of_a_jpeg_stream_comes_after_a_frame_failure_found_before_it() {
    // The JS step at the end comes first, or the decode() that owns the failure
    for end_first in [true, false] {
      let inner = failed_ended_jpeg_stream(TWELVE_BIT_JPEG);
      // The decode() waits for the end
      assert!(matches!(decode_frame(&inner, 0, 0), Ok(None)));
      take_the_end(&inner);
      let aborted = if end_first {
        // No reset() since the try: Chrome's failed decode comes before its end, so the decoder
        // closes, and `completed` rejects
        let aborted = end_with_frame_failure(&inner);
        assert!(inner.lock().closed);
        let error = decode_frame(&inner, 0, 0).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 0, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        aborted
      } else {
        let error = decode_frame(&inner, 0, 0).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 0, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        assert!(inner.lock().closed);
        end_with_frame_failure(&inner)
      };
      assert!(aborted, "end first: {end_first}");
      assert!(!inner.lock().complete.load(Ordering::Acquire));
    }
  }

  #[test]
  fn a_reset_before_the_end_of_a_jpeg_stream_keeps_the_frame_failure_and_completes_the_data() {
    for end_first in [true, false] {
      let inner = failed_ended_jpeg_stream(TWELVE_BIT_JPEG);
      reset(&inner);
      // A decode() made after the reset() and the end waits for the end
      assert!(matches!(decode_frame(&inner, 0, 1), Ok(None)));
      take_the_end(&inner);
      // The reset() dropped the failure, like Chrome's: the data is complete and `completed`
      // settles as at any end, then the decode() fails and closes the decoder on the JS thread.
      // Whichever comes first on the JS thread.
      let aborted = if end_first {
        let aborted = end_with_frame_failure(&inner);
        assert!(!inner.lock().closed);
        let error = decode_frame(&inner, 0, 1).err().unwrap();
        apply_frame_failure(&inner, 1, 0, error);
        aborted
      } else {
        let error = decode_frame(&inner, 0, 1).err().unwrap();
        assert_eq!(
          apply_frame_failure(&inner, 1, 0, error).reason,
          "Failed to decode frame at index 0"
        );
        end_with_frame_failure(&inner)
      };
      assert!(!aborted, "end first: {end_first}");
      let guard = inner.lock();
      assert!(guard.closed);
      assert!(guard.complete.load(Ordering::Acquire));
    }
  }
}
