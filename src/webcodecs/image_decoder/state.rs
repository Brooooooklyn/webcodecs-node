//! The state of an ImageDecoder, shared by the JS thread, the collector of its stream and the decode work

use super::frame_cache::FrameCache;
use super::frames::{Image, Session};
use super::init::ColorSpaceConversion;
use super::jpeg_stream::JpegItem;
use super::tracks::{ImageTrackData, ImageTrackList};
use super::webp::WebpState;
use crate::ffi::AVCodecID;
use crate::webcodecs::apng::CrcMemo;
use napi::bindgen_prelude::*;
use napi::tokio::sync::Notify;
use napi::tokio::sync::mpsc::WeakUnboundedSender;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Internal decoder state
pub(super) struct ImageDecoderInner {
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
  /// What the JS thread has read of a JPEG stream: the bytes, and whether it ended. A decode()
  /// that waits tries the frame again only once more bytes came (`decode_posted_bytes`), like
  /// Chrome (ImageDecoderExternal::MaybeSatisfyPendingDecodes, `bytes_read_index`).
  pub(super) stream_bytes: usize,
  pub(super) stream_ended: bool,
  pub(super) decode_posted_bytes: usize,
  /// How many reads of a JPEG stream the JS thread has handled, and whether the reader's `closed`
  /// promise has settled there (see `queue_jpeg_post`)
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
  /// Where the JS thread sends a JPEG stream's results and decode tries, in its own order, to
  /// the collector (see `JpegItem`). Weak: the JS side (`JpegStream`) holds the only strong
  /// sender, so the collector ends when the JS side is gone, also at env teardown.
  pub(super) jpeg_items: Option<WeakUnboundedSender<JpegItem>>,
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
  /// What the reads of the data found, and the reason when the last one found nothing to decode
  pub(super) image: Option<Arc<Image>>,
  pub(super) unread: Option<String>,
  /// What the reads of a PNG (the CRC checks made so far) and of a WebP keep for the next one. A
  /// reset() leaves them, like Chrome's decoder.
  pub(super) crc: CrcMemo,
  pub(super) webp: WebpState,
  /// Track list
  pub(super) tracks: ImageTrackList,
  /// Wakes the decode() calls that wait: for their turn (`DecodeTurn`), for data or a frame
  /// (`signal_tracks_ready`, `JpegFill`), or because a reset() or a close() rejected them
  /// (`reset_or_closed`). `tracks.ready_notify` is only for the waits for the tracks, so none of
  /// these can resolve `tracks.ready`.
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
  /// Color space conversion mode (W3C spec)
  pub(super) color_space_conversion: ColorSpaceConversion,
  /// Desired width (a JPEG decodes at M/8 of its size, see `jpeg_scale_numerator`)
  pub(super) desired_width: Option<u32>,
  /// Desired height (a JPEG decodes at M/8 of its size, see `jpeg_scale_numerator`)
  pub(super) desired_height: Option<u32>,
  /// Whether to prefer animation for animated formats (W3C spec)
  pub(super) prefer_animation: Option<bool>,
}

impl ImageDecoderInner {
  /// Drop the frames, and what the work in flight decodes
  fn drop_frames(&mut self) {
    self.frames = FrameCache::default();
    self.session = None;
    self.cache_epoch = self.cache_epoch.wrapping_add(1);
  }

  pub(super) fn close(&mut self) {
    self.drop_frames();
    self.image = None;
    self.data = Arc::default();
    self.closed = true;

    // Wake any waiters so they can check closed state
    self.tracks.ready.store(true, Ordering::Release);
    self.tracks.ready_notify.notify_waiters();
    self.tracks.ready_notify.notify_one();
    self.decode_notify.notify_waiters();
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
    // Wake their work, also the work that waits for the tracks (`reset_or_closed`): it goes on
    // to its turn and ends there (`abort_if_reset`). `tracks.ready` stays as it is, like Chrome's.
    self.decode_notify.notify_waiters();
  }

  /// Whether the metadata was rejected or a JPEG frame failed (`frame_failed`). Every frame of a
  /// GIF or BMP failing (`frames_failed`) does not count here, only in `closed_error`.
  pub(super) fn failed(&self) -> bool {
    self.tracks.failed.load(Ordering::Acquire) || self.frame_failed.is_some()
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

  /// Send an item to the collector of a JPEG stream. Returns whether it is still there.
  pub(super) fn send_jpeg_item(&self, item: JpegItem) -> bool {
    self
      .jpeg_items
      .as_ref()
      .and_then(WeakUnboundedSender::upgrade)
      .is_some_and(|items| items.send(item).is_ok())
  }
}

/// What close() does to the decoder's state. Returns whether it was open.
pub(super) fn close_decoder(inner: &Arc<Mutex<ImageDecoderInner>>) -> Result<bool> {
  let mut inner = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  // A metadata failure counts once `close_if_metadata_failed` has closed the decoder. A close()
  // that comes first wins, also when a worker thread already found the failure
  // (`reject_metadata`). A GIF track goes back to how it was built the same way: until
  // `tracks.ready` is signalled, what a worker thread may have filled in
  // (`read_data`) does not count. Only GIF: gif_decoder often finishes before the JS
  // task that made the decoder reaches close(), so without this the track after an early
  // close() changes from run to run. The other formats keep what the worker found, as before.
  let open = !inner.closed;
  if open {
    // The same for a frame failure (`jpeg_frame`, every frame of a GIF or BMP), also one that a
    // reset() kept
    inner.frame_failed = None;
    inner.frames_failed = false;
    inner.tracks.failed.store(false, Ordering::Release);
    inner.close_called = true;
    if !inner.tracks.ready.load(Ordering::Acquire) {
      inner.tracks.aborted.store(true, Ordering::Release);
    }
    if inner.codec_id == Some(AVCodecID::Gif)
      && !inner.tracks.ready.load(Ordering::Acquire)
      && let Ok(mut tracks) = inner.tracks.inner.lock()
      && let Some(track) = tracks.tracks.get_mut(0)
    {
      *track = ImageTrackData::initial(inner.codec_id);
    }
  }
  inner.close();
  Ok(open)
}

/// Ends once a reset() or a close() came after the decode() call made when `cache_epoch` was
/// `epoch`. A reset() or a close() rejects the call at once; a close on a failure leaves it to
/// its turn (`closed_error`). Either way its work stops waiting for the tracks.
pub(super) async fn reset_or_closed(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) {
  wait_until(inner, |guard| guard.closed || guard.cache_epoch != epoch).await;
}

/// Wait until `done`, which only a reset() or a close makes true
pub(super) async fn wait_until(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  done: impl Fn(&ImageDecoderInner) -> bool,
) {
  let Ok(notify) = inner.lock().map(|guard| guard.decode_notify.clone()) else {
    return;
  };
  loop {
    // Registered before the check, so a change in between still wakes it
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    if !inner.lock().is_ok_and(|guard| !done(&guard)) {
      return;
    }
    notified.await;
  }
}
