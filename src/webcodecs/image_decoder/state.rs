//! The state of an ImageDecoder, shared by the JS thread, the collector of its stream and the decode work

use super::init::{ColorSpaceConversion, ImageDecoderData};
use super::jpeg_stream::JpegItem;
use super::layered::layered_codec;
use super::tracks::{ImageTrackData, ImageTrackList};
use crate::codec::{CodecContext, Frame};
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::apng::CrcMemo;
use napi::bindgen_prelude::*;
use napi::tokio::sync::Notify;
use napi::tokio::sync::mpsc::WeakUnboundedSender;
use parking_lot::RwLock as ParkingLotRwLock;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// How a terminal stream's missing AVIF still item fails decode(), following Chrome's first read
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MissingAvifItem {
  /// The read starts after the data, or the item is progressive: fail and close the decoder
  DecodeError,
  /// A short read: report that no complete frame arrived, and leave the decoder open
  UnexpectedEnd,
}

/// Internal decoder state
pub(super) struct ImageDecoderInner {
  /// Original encoded data
  pub(super) data: ImageDecoderData,
  /// MIME type
  pub(super) mime_type: String,
  /// Codec ID for decoding (None if MIME type is unsupported)
  pub(super) codec_id: Option<AVCodecID>,
  /// Decoder context (created on first decode)
  pub(super) context: Option<CodecContext>,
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
  /// Whether a frame failed to decode where Chrome's decoder fails (JPEG), with the
  /// `cache_epoch` that the work which found it first was made for (see `jpeg_frame`). Only the
  /// JS thread closes the decoder on it, like Chrome, which applies a failed decode in a
  /// main-thread task (OnDecodeReady): a decode() of that epoch, as it settles
  /// (`apply_frame_failure`), or the JS step at the end of the stream (`end_with_frame_failure`).
  /// The decode() calls still pending then reject (see `closed_error`). A failure from an older
  /// epoch (a reset() came) is kept: the next decode() fails and closes the decoder
  /// (`decode_cached_frame`). A close() that comes first clears it.
  pub(super) frame_failed: Option<u64>,
  /// Whether the collector took the end of a JPEG stream while a frame failure waited for a
  /// decode() of the current epoch: the JS thread then decides how `completed` settles
  /// (`StreamEnd::FrameFailure`).
  pub(super) end_deferred: bool,
  /// Whether a stream reached EOF or an error. Set before its final refresh and kept across
  /// reset(), so rebuilding its AVIF cache retains the terminal-stream parsing rules.
  pub(super) terminal_stream: bool,
  /// The declared sample count of an AVIF whose cache holds only a valid prefix: its stream ended
  /// before the remaining samples arrived, or a sample is corrupt. Bounds checks use this count,
  /// not the cached prefix length (see `decode_cached_frame`).
  pub(super) declared_samples: Option<usize>,
  /// The first arrived sample that is corrupt, distinct from a sample that has not arrived yet.
  pub(super) corrupt_sample: Option<usize>,
  /// How a terminal stream's missing AVIF still item fails decode()
  pub(super) missing_item: Option<MissingAvifItem>,
  /// What a PNG or a WebP keeps between two reads of its data (see `layered_frames`)
  pub(super) layered: LayeredState,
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
  /// Cached frames (for animated images, populated on first decode)
  pub(super) cached_frames: Option<Vec<CachedFrame>>,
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
  /// Encoded byte length represented by the current cache. Prevents an older
  /// streamed probe from overwriting a newer, more complete decode.
  pub(super) cached_data_len: usize,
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
  pub(super) fn close(&mut self) {
    self.context = None;
    self.cached_frames = None;
    self.cache_epoch = self.cache_epoch.wrapping_add(1);
    self.cached_data_len = 0;
    self.closed = true;

    // Wake any waiters so they can check closed state
    self.tracks.ready.store(true, Ordering::Release);
    self.tracks.ready_notify.notify_waiters();
    self.tracks.ready_notify.notify_one();
    self.decode_notify.notify_waiters();
  }

  /// What reset() does to an open decoder. Like Chrome, whose decoder stays failed after a
  /// reset(), it keeps `frame_failed` and `frames_failed`.
  pub(super) fn reset(&mut self) {
    self.context = None;
    self.cached_frames = None;
    self.cache_epoch = self.cache_epoch.wrapping_add(1);
    self.cached_data_len = 0;
    // Like Chrome, the decode() calls that wait reject, at once (`ImageDecoder::reset`). A JPEG
    // keeps its choice of RGB (`rgb_decode`).
    self.jpeg_requests = 0;
    self.jpeg_unposted = 0;
    self.jpeg_drains.clear();
    self.decode_posted_bytes = 0;
    // Wake their work, also the work that waits for the tracks (`reset_or_closed`): it goes on
    // to its turn and ends there (`abort_if_reset`). `tracks.ready` stays as it is, like Chrome's.
    self.decode_notify.notify_waiters();

    // Reset frame_count for animated formats (will be re-detected on next decode). Not for PNG
    // and WebP: like Chrome, whose reset() leaves the decoder as it is, their track stays.
    if !layered_codec(self.codec_id)
      && let Ok(mut track_inner) = self.tracks.inner.lock()
      && let Some(track) = track_inner.tracks.get_mut(0)
      && track.animated
    {
      track.frame_count = 0;
    }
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

/// A frame of the cache
#[derive(Clone)]
pub(super) enum CachedFrame {
  /// Shared through an Arc, with the WebCodecs format that describes it and its duration
  Decoded {
    frame: Arc<ParkingLotRwLock<Frame>>,
    format: VideoPixelFormat,
    duration: Option<i64>,
  },
  /// Chrome fails to decode it. `required`: the frame it is drawn on, when that one fails too.
  /// Chrome then tries both, and fails both.
  Failed { required: Option<usize> },
  /// Its header has arrived, and not yet all its data. Chrome counts it, and a decode() of it
  /// waits for the data.
  Pending,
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
  // (`cache_decoded_frames`) does not count. Only GIF: gif_decoder often finishes before the JS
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

/// What a PNG or a WebP keeps between two reads of its data. A reset() keeps it: Chrome's reset()
/// leaves its decoder as it is.
#[derive(Debug, Default)]
pub(super) struct LayeredState {
  /// PNG: the CRC checks made so far
  pub(super) crc: CrcMemo,
  /// WebP: what Blink's decoder keeps
  pub(super) webp: WebpState,
  /// The read whose frames are being drawn, as (`cache_epoch`, its number from `draws`). From a
  /// buffer, its track is stored, and `tracks.ready` set, before the draw (see `layered_frames`).
  /// A decode() that finds no frames in that epoch waits for them (`decode_cached_frame`), rather
  /// than read the data and draw the same frames again.
  pub(super) drawing: Option<(u64, u64)>,
  /// How many reads have drawn frames
  pub(super) draws: u64,
  /// The data length of the read whose track is stored: the track of a read of less data (one
  /// that a reset() made stale, say) does not replace it (`store_track`)
  pub(super) track_len: usize,
}

/// A read of a PNG or a WebP that draws its frames (see `LayeredState::drawing`). Dropped once
/// they are stored or dropped, also on a panic: it then wakes the decode() calls that wait.
pub(super) struct LayeredDrawing<'a> {
  pub(super) inner: &'a Arc<Mutex<ImageDecoderInner>>,
  pub(super) id: u64,
}

impl Drop for LayeredDrawing<'_> {
  fn drop(&mut self) {
    if let Ok(mut guard) = self.inner.lock() {
      if guard.layered.drawing.is_some_and(|(_, id)| id == self.id) {
        guard.layered.drawing = None;
      }
      guard.decode_notify.notify_waiters();
    }
  }
}

/// What Blink's WEBPImageDecoder keeps between two reads of the data (UpdateDemuxer)
#[derive(Debug, Default)]
pub(super) struct WebpState {
  /// Read once the demuxer has a frame (IsDecodedSizeAvailable): then fixed
  pub(super) header: Option<WebpHeader>,
  /// The last read found no demuxer (an error). Blink then reads the data again at its end
  /// (`consolidated_data_` is reset), and fails if it still finds none. Until then its frame
  /// count is 0 for a decode(): after the header, every decode() waits.
  pub(super) lost: bool,
  /// The data length of the last read. A read of the same data only reads it again when the
  /// last one was lost: Blink fails a file cut short only on a read of new data with all the
  /// data (`truncated_file`).
  pub(super) parsed_len: usize,
  /// The last read found the frame of a still image with only its image chunk header, not the
  /// start of its data: libwebp's demuxer has it with frame number 0, so Blink finds no frame 1
  /// (WebPDemuxGetFrame) and fails a decode() made now. The frame itself stays pending: once
  /// more data comes, it decodes.
  pub(super) unnumbered: bool,
}

/// A WebP header as Blink reads it, once
#[derive(Clone, Copy, Debug)]
pub(super) struct WebpHeader {
  /// The demuxer's format flags (WEBP_FF_FORMAT_FLAGS)
  pub(super) flags: u32,
  /// The track's repetition count (Infinity, n, or 0 for kAnimationLoopOnce and
  /// kAnimationNone), or None for a still image
  pub(super) repetition: Option<f64>,
  /// A simple lossy file (first chunk VP8): Chrome decodes it to YUV planes once all the data is
  /// here (IsSimpleLossyWebPImage)
  pub(super) simple_lossy: bool,
}
