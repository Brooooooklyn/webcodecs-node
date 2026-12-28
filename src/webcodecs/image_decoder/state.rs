//! The state of an ImageDecoder, shared by the JS thread, the collector of its stream and the decode work

use super::decoder::THIS_DECODER_OPS;
use super::frame_cache::FrameCache;
use super::frames::{Image, Session};
use super::init::ColorSpaceConversion;
use super::js_thread::JsThread;
use super::promises::ABORTED_BY_CLOSE;
use super::stream_reader::{ReaderRefs, StreamItem};
use super::tracks::Tracks;
use super::webp::WebpState;
use crate::ffi::AVCodecID;
use crate::webcodecs::apng::CrcMemo;
use crate::webcodecs::error::{abort_error, invalid_state_error, not_supported_error};
use crate::webcodecs::external_memory::{ExternalMemory, Keeper};
use napi::bindgen_prelude::*;
use napi::tokio::sync::Notify;
use napi::tokio::sync::mpsc::WeakUnboundedSender;
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

pub(super) type OnCloseFn = fn(
  napi::sys::napi_env,
  &Arc<Mutex<ImageDecoderInner>>,
  Option<&Arc<Mutex<ReaderRefs>>>,
  bool,
  u64,
);

/// Operations bound to the module copy that constructed an `ImageDecoder`, so a second copy of the
/// `.node` addon invoking prototype methods on this decoder reaches the owning copy's thread-local
/// `PROMISES`, `DECODE_CALLS`, `TRACK_LISTS`, and `OPEN_STREAMS`.
pub(super) struct DecoderOps {
  pub(super) push_call: fn(napi::sys::napi_env, u64, u64, napi::sys::napi_deferred),
  pub(super) has_call: fn(napi::sys::napi_env, u64, u64) -> bool,
  pub(super) has_calls: fn(u64) -> bool,
  pub(super) settle_listed_call: fn(
    napi::sys::napi_env,
    u64,
    u64,
    std::result::Result<napi::sys::napi_value, napi::sys::napi_value>,
  ),
  pub(super) reject_calls:
    fn(napi::sys::napi_env, &Arc<Mutex<ImageDecoderInner>>, u64, u64, &'static str),
  pub(super) on_close: OnCloseFn,
  pub(super) update: fn(napi::sys::napi_env, &Arc<Mutex<ImageDecoderInner>>),
}

#[derive(Clone, Copy)]
pub(super) struct ModuleOps(pub(super) &'static DecoderOps);

impl Default for ModuleOps {
  fn default() -> Self {
    Self(&THIS_DECODER_OPS)
  }
}

/// Internal decoder state
#[derive(Default)]
pub(super) struct ImageDecoderInner {
  /// `ImageDecoder::id`
  pub(super) id: u64,
  /// Owning JS environment (`napi_env as usize`), or 0 in unit tests
  pub(super) env: usize,
  /// Owning module copy's JS-thread promise, track-list, and stream-cancel ops
  pub(super) ops: ModuleOps,
  /// The decoder itself
  pub(super) this: Weak<Mutex<ImageDecoderInner>>,
  /// What V8 knows of its memory. Weak, because only the JS thread may drop it.
  pub(super) memory: Weak<Mutex<ExternalMemory>>,
  /// None in unit tests, and once the decoder is closed and has nothing left to do: each one is
  /// one more handle for every turn of the event loop (`update_loop`).
  pub(super) js: Option<Arc<JsThread>>,
  /// Whether `js` keeps the event loop alive. Only the JS thread changes it (`update_loop`).
  pub(super) loop_alive: bool,
  /// The metadata of a buffer is being read
  pub(super) probing: bool,
  /// The collector of a stream runs, and how many of the items that the JS thread sent it are not
  /// handled yet. The end of the stream stays one until the collector is done.
  pub(super) collecting: bool,
  pub(super) unhandled: u32,
  /// The JS thread will look whether the stream is idle (see `JsReader::check_idle`)
  pub(super) idle_check: bool,
  /// The decode() calls whose work goes on, and how many of these wait for a change
  /// (`wait_for_change`)
  pub(super) calls: u32,
  pub(super) waiting: u32,
  /// Counts the wakes of `decode_notify`
  pub(super) changes: u64,
  /// The encoded bytes: a copy of the BufferSource, or the stream chunks so far. The work that
  /// reads them holds on to the ones it started with.
  pub(super) data: Arc<Vec<u8>>,
  /// MIME type
  pub(super) mime_type: String,
  /// Codec ID for decoding (None if MIME type is unsupported)
  pub(super) codec_id: Option<AVCodecID>,
  /// Whether data is fully buffered (true for Buffer, becomes true for Stream when finished)
  pub(super) complete: Arc<AtomicBool>,
  /// Whether all the data is here: a buffer, or a stream that ended (`complete` follows once
  /// the data is decoded).
  pub(super) all_data: bool,
  /// Whether a decode of the first frame of a JPEG ran on part of the data and got to output
  /// rows. Like Chrome, the JPEG is then decoded to RGB rows as the data arrives, and never to
  /// YUV planes after that, also not after reset() (image_decoder_core.cc
  /// have_completed_rgb_decode_). Set by `jpeg_frame`.
  pub(super) rgb_decode: bool,
  /// What the JS thread has read of a stream: the bytes, and whether it ended. A decode() of a
  /// JPEG that waits tries the frame again only once more bytes came (`decode_posted_bytes`), like
  /// Chrome (ImageDecoderExternal::MaybeSatisfyPendingDecodes, `bytes_read_index`).
  pub(super) stream_bytes: usize,
  pub(super) stream_ended: bool,
  pub(super) decode_posted_bytes: usize,
  /// How many reads of a stream the JS thread has handled, and, for a JPEG, whether the reader's
  /// `closed` promise has settled there (see `queue_jpeg_post`)
  pub(super) stream_reads: u64,
  pub(super) stream_closed: bool,
  /// The JPEG decode() calls in `jpeg_requests` whose try is not posted yet (see
  /// `queue_jpeg_post`). A chunk that comes to an idle stream is tried at once only for a decode()
  /// made before it: Chrome reads that chunk inside the enqueue(), so a decode() made later in the
  /// same task was not there yet.
  pub(super) jpeg_unposted: u32,
  /// `stream_reads` at each of those decode() calls whose try waits for the reads after a chunk
  /// that came before it (see `post_before_end`)
  pub(super) jpeg_drains: Vec<u64>,
  /// Where the JS thread sends a stream's results and a JPEG's decode tries, in its own order, to
  /// the collector (see `StreamItem`). Weak: the JS side (`JsReader`) holds the only strong
  /// sender, so the collector ends when the JS side is gone, also at env teardown.
  pub(super) items: Option<WeakUnboundedSender<StreamItem>>,
  /// The decode() calls of the first frame of a JPEG that still wait, made since the last
  /// reset(), which aborts them (`abort_if_reset`). While there are any that posted their try
  /// (`jpeg_unposted`), a chunk that comes to an idle stream is decoded at once (see
  /// `FrameCall::Arrival`).
  pub(super) jpeg_requests: u32,
  /// The `cache_epoch` of the JPEG frame decode that a decode() runs with all the data
  /// (`FrameCall::Decode`, see `JpegFill`). Another decode() made in that epoch that finds no frame
  /// waits for it and takes its result, like Chrome's decoder thread, which decodes the frame once
  /// and answers the calls after that from it (ImageDecoderCore::Decode).
  pub(super) jpeg_fill: Option<u64>,
  /// Whether a frame failed to decode where Chrome's decoder fails (JPEG, AVIF, JPEG XL), with the
  /// `cache_epoch` that the work which found it first was made for (see `jpeg_frame`). Only the
  /// JS thread closes the decoder on it, like Chrome, which applies a failed decode in a
  /// main-thread task (OnDecodeReady): a decode() of that epoch, as it settles
  /// (`apply_frame_failure`), or the JS step at the end of the stream (`end_with_frame_failure`).
  /// The decode() calls still pending then reject (see `closed_error`). A failure from an older
  /// epoch (a reset() came) is kept: the next decode() fails and closes the decoder
  /// (`decode_frame`). A close() that comes first clears it.
  pub(super) frame_failed: Option<u64>,
  /// Whether the collector took the end of a JPEG stream while a frame failure waited for a
  /// decode() of the current epoch: the JS thread then decides how `completed` settles
  /// (`StreamEnd::FrameFailure`).
  pub(super) end_deferred: bool,
  /// What the reads of the data found, for each of `tracks`
  pub(super) images: Vec<Arc<Image>>,
  /// What the reads of a PNG (the CRC checks made so far) and of a WebP keep for the next one. A
  /// reset() leaves them, like Chrome's decoder.
  pub(super) crc: CrcMemo,
  pub(super) webp: WebpState,
  pub(super) tracks: Arc<Mutex<Tracks>>,
  /// Whether `tracks.ready` settles (`settle_ready`), with the metadata or without
  pub(super) ready: bool,
  pub(super) ready_settled: bool,
  /// Whether the metadata was rejected: `tracks.ready` then rejects (set before `ready`)
  pub(super) metadata_failed: bool,
  /// Whether close() came before `ready`, which then rejects as well
  pub(super) aborted: bool,
  /// Wakes (`wake`) the decode() calls that wait: for the tracks, for their turn (`DecodeTurn`), for
  /// data or a frame (`signal_tracks_ready`, `JpegFill`), or because a reset() or a close() rejected
  /// them. And the collector, for the close.
  pub(super) decode_notify: Arc<Notify>,
  /// Whether decoder is closed
  pub(super) closed: bool,
  /// Whether close() closed it, not a failure
  pub(super) close_called: bool,
  /// The frames that decode() calls decoded
  pub(super) frames: FrameCache,
  /// Where an AVIF or a JPEG XL goes on with the next frame
  pub(super) session: Option<Session>,
  /// The frames Chrome tried and failed to decode. When they are all the frames, Chrome fails
  /// the decoder. A reset() keeps them, like Chrome's.
  pub(super) failed_frames: HashSet<usize>,
  /// Whether every frame failed to decode: the decoder then closed, and the decode() calls still
  /// pending reject with EncodingError (see `closed_error`). As for `frame_failed`, a failure
  /// found by a decode() that a reset() made stale leaves the decoder open, and the next decode()
  /// closes it on the JS thread (`apply_frame_failure`). A close() that comes first clears it.
  pub(super) frames_failed: bool,
  /// The ticket of the next decode() call. Like Chrome, the calls are handled one at a time, in
  /// call order: each one waits until `decode_turn` is its ticket, also one made on a closed
  /// decoder, so the promises settle in call order.
  pub(super) next_decode: u64,
  /// The ticket of the decode() call being handled
  pub(super) decode_turn: u64,
  /// Incremented when reset/close invalidates in-flight decode work.
  pub(super) cache_epoch: u64,
  /// `cache_epoch` when JS last selected a track
  pub(super) track_epoch: u64,
  /// Cross-env aborts (`(ticket_cutoff, message)`) waiting to settle `owner_env`'s `DECODE_CALLS`
  /// in exact call order before any later owner-side `decode()`, `reset()`, `close()`, or worker
  /// settlement runs.
  pub(super) pending_aborts: VecDeque<(u64, &'static str)>,
  /// See `ImageDecoderInit`, also for the next three
  pub(super) color_space_conversion: ColorSpaceConversion,
  pub(super) desired_width: Option<u32>,
  pub(super) desired_height: Option<u32>,
  pub(super) prefer_animation: Option<bool>,
}

impl ImageDecoderInner {
  /// Whether the decoder has something to do, or to tell JS. All that waits for more of a stream
  /// does not count. Becomes true only on the JS thread, before an `update_loop`.
  fn busy(&self) -> bool {
    self.probing
      || (self.ready && !self.ready_settled)
      || self.calls > self.waiting
      || (self.idle_check && self.jpeg_requests > 0)
      || (self.collecting && (self.closed || self.unhandled > 0))
  }

  /// Record a cross-env abort cutoff for `owner_env` without duplicating an already-covered ticket
  /// cutoff, so repeated aborts preserve the earliest reason and stay bounded by pending decodes.
  pub(super) fn record_pending_abort(&mut self, made: u64, message: &'static str) -> bool {
    if self
      .pending_aborts
      .back()
      .is_none_or(|&(last_made, _)| made > last_made)
    {
      self.pending_aborts.push_back((made, message));
      true
    } else {
      false
    }
  }

  /// Whether a closed decoder is done for good: decode() rejects at once from now on.
  fn finished(&self) -> bool {
    self.closed
      && self.ready_settled
      && self.calls == 0
      && !self.collecting
      && !self.busy()
      && self.pending_aborts.is_empty()
      // Page code that runs while one of them is rejected can call decode() again, which then waits
      // for its turn.
      && !(self.ops.0.has_calls)(self.id)
  }

  /// Something changed that a decode() may wait for: their work goes on, and looks
  pub(super) fn wake(&mut self) {
    self.changes += 1;
    self.waiting = 0;
    self.decode_notify.notify_waiters();
  }

  /// Drop the frames, and what the work in flight decodes
  fn drop_frames(&mut self) {
    self.frames = FrameCache::default();
    self.session = None;
    self.cache_epoch = self.cache_epoch.wrapping_add(1);
  }

  pub(super) fn close(&mut self) {
    self.drop_frames();
    self.images.clear();
    self.data = Arc::default();
    self.closed = true;

    self.announce_ready();
    self.wake();
  }

  /// What reset() does to an open decoder. Like Chrome, whose reset() leaves its decoder as it is,
  /// it keeps the track and what the reads found, and a decoder that failed stays failed
  /// (`frame_failed`, `frames_failed`).
  pub(super) fn reset(&mut self) {
    self.drop_frames();
    // Like Chrome, the decode() calls that wait reject, at once (`ImageDecoder::reset`). A JPEG
    // keeps its choice of RGB (`rgb_decode`).
    self.jpeg_requests = 0;
    self.jpeg_unposted = 0;
    self.jpeg_drains.clear();
    self.decode_posted_bytes = 0;
    // Wake their work, also the work that waits for the tracks: it goes on to its turn and ends
    // there (`abort_if_reset`). `tracks.ready` stays as it is, like Chrome's.
    self.wake();
  }

  /// JS selected another track, or none. Like Chrome, which makes a new decoder for it, the frames
  /// and failures of the one before are forgotten.
  pub(super) fn change_track(&mut self) {
    self.reset();
    self.track_epoch = self.cache_epoch;
    self.rgb_decode = false;
    self.frame_failed = None;
    self.failed_frames.clear();
    self.frames_failed = false;
  }

  /// Whether a read for the metadata also decodes the frame: that of a JPEG that Chrome decodes to
  /// RGB as the data arrives
  pub(super) fn probe_decodes(&mut self) -> bool {
    self.codec_id == Some(AVCodecID::Mjpeg) && self.rgb_decode && self.frames.get(0).is_none()
  }

  pub(super) fn selected_image(&self) -> Option<Arc<Image>> {
    let selected = self.tracks.lock().selected()?;
    self.images.get(selected).cloned()
  }

  /// The constructor takes every type, as the specification says. One that nothing decodes rejects
  /// `tracks.ready` and every decode().
  pub(super) fn unsupported(&self) -> Option<Error> {
    let unsupported = self.codec_id.is_none();
    unsupported.then(|| not_supported_error(&format!("Unsupported image type: {}", self.mime_type)))
  }

  /// The metadata is known, or will never be: `tracks.ready` settles, before the decode() calls that
  /// this wakes
  fn announce_ready(&mut self) {
    if !std::mem::replace(&mut self.ready, true) {
      self.update_js();
    }
  }

  /// On the JS thread: how `tracks.ready` settles, once
  pub(super) fn settle_ready(&mut self) -> Option<Result<()>> {
    if !self.ready || std::mem::replace(&mut self.ready_settled, true) {
      return None;
    }
    Some(if self.aborted {
      Err(abort_error(ABORTED_BY_CLOSE))
    } else if let Some(error) = self.unsupported() {
      Err(error)
    } else if self.metadata_failed || self.tracks.lock().is_empty() {
      Err(invalid_state_error("Failed to retrieve track metadata."))
    } else {
      Ok(())
    })
  }

  /// Whether the metadata was rejected or a JPEG frame failed (`frame_failed`). Every frame of a
  /// GIF or BMP failing (`frames_failed`) does not count here, only in `closed_error`.
  pub(super) fn failed(&self) -> bool {
    self.metadata_failed || self.frame_failed.is_some()
  }

  /// Whether the decoder closed on a metadata or frame failure
  pub(super) fn closed_on_frame_failure(&self) -> bool {
    self.closed && (self.failed() || self.frames_failed)
  }

  /// All the data is decoded, unless close() came first.
  pub(super) fn set_complete(&self) {
    if !self.close_called {
      self.complete.store(true, Ordering::Release);
    }
  }

  /// On the JS thread: send an item to the collector of a stream. Returns whether it is still there.
  pub(super) fn send_item(&mut self, item: StreamItem) -> bool {
    let items = self.items.as_ref().and_then(WeakUnboundedSender::upgrade);
    let sent = items.is_some_and(|items| items.send(item).is_ok());
    self.unhandled += u32::from(sent);
    sent
  }
}

/// What a close() ends
pub(super) struct Closed {
  /// Whether `completed` was still to settle
  pub(super) incomplete: bool,
  /// `next_decode` then
  pub(super) made: u64,
}

/// What close() does to the decoder's state. None when it was closed.
pub(super) fn close_decoder(inner: &Arc<Mutex<ImageDecoderInner>>) -> Option<Closed> {
  let mut inner = inner.lock();
  // A metadata failure counts once `close_if_metadata_failed` has closed the decoder. A close()
  // that comes first wins, also when a worker thread already found the failure
  // (`reject_metadata`).
  let closed = (!inner.closed).then(|| {
    // The same for a frame failure (`jpeg_frame`, every frame of a GIF or BMP), also one that a
    // reset() kept
    inner.frame_failed = None;
    inner.frames_failed = false;
    inner.metadata_failed = false;
    inner.close_called = true;
    inner.aborted = !inner.ready_settled;
    Closed {
      incomplete: !inner.complete.load(Ordering::Acquire),
      made: inner.next_decode,
    }
  });
  inner.close();
  closed
}

/// More of the image was read: `tracks.ready` settles, and the decode() calls that wait look again
pub(super) fn signal_tracks_ready(inner: &Arc<Mutex<ImageDecoderInner>>) {
  let mut guard = inner.lock();
  guard.announce_ready();
  guard.wake();
}

/// On the JS thread, after all that can give the decoder work or end it: a call, a job, a read of
/// its stream. Lets the event loop run while the decoder is busy, and tells V8 how much it keeps.
pub(super) fn update_loop(inner: &Arc<Mutex<ImageDecoderInner>>) {
  let mut guard = inner.lock();
  let busy = guard.busy();
  if std::mem::replace(&mut guard.loop_alive, busy) != busy
    && let Some(js) = &guard.js
  {
    js.keep_loop_alive(busy);
  }
  let memory = guard.memory.upgrade();
  let bytes = guard.data.len() + guard.frames.bytes();
  let unused = guard.finished().then(|| guard.js.take());
  drop(guard);
  // Its jobs can hold the decoder
  drop(unused);
  if let Some(memory) = memory {
    memory.lock().update(Keeper::Open, bytes);
  }
}

/// Once some of the work is done, on any thread: when none is left, the event loop need not run on.
pub(super) fn work_done(inner: &Arc<Mutex<ImageDecoderInner>>) {
  let guard = inner.lock();
  if guard.loop_alive && !guard.busy() {
    guard.update_js();
  }
}

/// The collector is done with an item, and waits for the next one
pub(super) fn item_handled(inner: &Arc<Mutex<ImageDecoderInner>>) {
  inner.lock().unhandled -= 1;
  work_done(inner);
}

/// For the work of a decode(), which found nothing when `changes` was `seen`: wait for a change
pub(super) async fn wait_for_change(inner: &Arc<Mutex<ImageDecoderInner>>, seen: u64) {
  let notify = inner.lock().decode_notify.clone();
  let mut notified = std::pin::pin!(notify.notified());
  {
    let mut guard = inner.lock();
    if guard.changes != seen {
      return;
    }
    notified.as_mut().enable();
    guard.waiting += 1;
  }
  work_done(inner);
  notified.await;
}

/// Wait until `done`, which only a close or a reset() makes true
pub(super) async fn wait_until(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  done: impl Fn(&ImageDecoderInner) -> bool,
) {
  let notify = inner.lock().decode_notify.clone();
  loop {
    // Registered before the check, so a change in between still wakes it
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    if done(&inner.lock()) {
      return;
    }
    notified.await;
  }
}

#[cfg(test)]
mod tests {
  use super::ImageDecoderInner;

  #[test]
  fn pending_aborts_keep_first_reason_and_deduplicate_cutoffs() {
    let mut inner = ImageDecoderInner::default();
    assert!(inner.record_pending_abort(1, "Aborted by track change"));
    // Repeated abort with the same cutoff does not overwrite or duplicate.
    assert!(!inner.record_pending_abort(1, "Aborted by reset."));
    assert!(!inner.record_pending_abort(0, "Aborted by failure."));
    // A later cutoff records in FIFO order.
    assert!(inner.record_pending_abort(2, "Aborted by reset."));
    assert_eq!(
      inner.pending_aborts.pop_front(),
      Some((1, "Aborted by track change"))
    );
    assert_eq!(
      inner.pending_aborts.pop_front(),
      Some((2, "Aborted by reset."))
    );
    assert_eq!(inner.pending_aborts.pop_front(), None);
  }
}
