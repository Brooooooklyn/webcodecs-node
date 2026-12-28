//! The read of the data so far: the track, and what it takes to decode its frames

use super::avif::read_avif;
use super::bmp::read_bmp;
use super::cores::Core;
use super::failure::{frame_failure, reject_metadata};
use super::frames::{Image, ImageFrames};
use super::gif::read_gif;
use super::jpeg::read_jpeg;
use super::jxl::read_jxl;
use super::png::read_png;
use super::state::ImageDecoderInner;
use super::tracks::ImageTrackData;
use super::webp::read_webp;
use crate::ffi::AVCodecID;
use crate::webcodecs::error::invalid_state_error;
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::mem;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Who reads the data. Only the JPEG path tells them apart (see `read_jpeg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameCall {
  /// A probe for the metadata as the data arrives
  Probe,
  /// A decode() made when `cache_epoch` was this. It decodes a JPEG only with all the data, and
  /// waits for `complete`: Chrome resolves `completed` before it tries the frame. And not after a
  /// reset(), which aborts it (`abort_if_reset`). The data so far is tried by the collector
  /// (`Arrival`).
  Decode(u64),
  /// The collector, for a JPEG decode() that waits, in the order of the stream's results: Chrome
  /// posts its decodes to its decoder thread in that order. A chunk that came to an idle stream
  /// (Chrome decodes it before it reads the next result, ImageDecoderExternal::OnStateChange),
  /// the stream becoming idle (Chrome tries again once its last try is back, OnDecodeReady), or
  /// a decode() made while it is open (see `queue_jpeg_post`). Chrome decodes a frame in a task
  /// of its own, so results that come in one task (the last chunk and the close, say) reach it
  /// together: such a stream is never idle between them. Made when `cache_epoch` was this (see
  /// `jpeg_try_wanted`); a failure it finds belongs to that epoch.
  Arrival(u64),
}

/// Why there is nothing to decode when an image has no complete header
pub(super) const INCOMPLETE: &str = "Incomplete image data";

/// A track that a read found. Without frames: Chrome does not decode it.
pub(super) type ReadTrack = (ImageTrackData, Option<Box<dyn ImageFrames>>);

/// What a read found: the tracks, and the one that is selected at first
pub(super) type Read = (Vec<ReadTrack>, usize);

/// The only track of an image
pub(super) fn one_track(track: ImageTrackData, frames: impl ImageFrames + 'static) -> Read {
  (vec![(track, Some(Box::new(frames)))], 0)
}

/// Why a read found no image
pub(super) enum Unread {
  /// Its header has not all arrived
  Incomplete,
  /// Chrome fails the metadata (`at_end`: see `reject_metadata`)
  Rejected { at_end: bool },
  /// Chrome fails the decoder after its header, once the data is complete: `completed` resolves,
  /// the decoder closes, and the decode() calls still pending reject with EncodingError
  DecoderFailed,
  /// The image of the read before stays
  Unchanged,
  /// The data of the read before is gone, until a read finds it again: the track stays, and every
  /// decode() waits
  Lost,
}

/// Whether the stream's collector reads this format after every chunk: like Chrome, which reads
/// each chunk, its header and each frame count once the read of the chunk that brings their bytes
/// is done. The others are read at growing sizes.
pub(super) fn reads_every_chunk(codec_id: Option<AVCodecID>) -> bool {
  matches!(codec_id, Some(AVCodecID::Png | AVCodecID::Webp))
}

/// `read_data` for the metadata, on another thread, once there is a core for it
pub(super) async fn read(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  data_complete: bool,
  stream_ended: bool,
) -> Result<()> {
  let core = Core::for_read(inner).await;
  if inner.lock().closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  let inner = inner.clone();
  let read = move || read_data(&inner, FrameCall::Probe, data_complete, stream_ended);
  core.run(read).await?
}

/// Read the data so far (`data_complete`: all of it) for the track, and decode nothing, except a
/// JPEG (see `read_jpeg`). Failures do not resolve `tracks.ready`, which lets streamed images retry
/// as more bytes arrive. A rejected metadata is left to `close_if_metadata_failed`.
/// `stream_ended`: the stream has ended, and this is its last read (an AVIF that still lacks a box
/// then fails, see `Avif::Incomplete`).
///
/// The reads of a decoder come one after the other: those of the collector of its stream, or the
/// one of its buffer.
pub(super) fn read_data(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  call: FrameCall,
  data_complete: bool,
  stream_ended: bool,
) -> Result<()> {
  // The data is read without the lock: close() and reset() must not wait for it.
  let (data, codec_id, prefer_animation, mut crc, mut webp) = {
    let mut guard = inner.lock();
    if guard.closed {
      return Err(invalid_state_error("ImageDecoder is closed"));
    }
    if guard.codec_id == Some(AVCodecID::Mjpeg) {
      drop(guard);
      return read_jpeg(inner, call);
    }
    (
      guard.data.clone(),
      guard.codec_id,
      guard.prefer_animation,
      mem::take(&mut guard.crc),
      mem::take(&mut guard.webp),
    )
  };
  let read = match codec_id {
    Some(AVCodecID::Gif) => read_gif(&data, data_complete),
    Some(AVCodecID::Bmp) => read_bmp(&data, data_complete),
    Some(AVCodecID::Png) => read_png(&data, &mut crc, data_complete, stream_ended),
    Some(AVCodecID::Webp) => read_webp(&data, &mut webp, data_complete),
    Some(AVCodecID::Jpegxl) => read_jxl(&data, data_complete),
    Some(AVCodecID::Av1) => read_avif(&data, prefer_animation, data_complete, stream_ended),
    // Nothing decodes it (`ImageDecoderInner::unsupported`)
    _ => return Ok(()),
  };
  let mut guard = inner.lock();
  if guard.closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  guard.crc = crc;
  guard.webp = webp;
  let (tracks, selected) = match read {
    Ok(read) => read,
    Err(Unread::Unchanged) => return Ok(()),
    Err(Unread::Lost) => {
      guard.images.clear();
      return Ok(());
    }
    Err(Unread::DecoderFailed) => {
      // Chrome resolves `completed` first (OnMetadata), then fails
      guard.complete.store(true, Ordering::Release);
      guard.frames_failed = true;
      guard.close();
      return Err(frame_failure(0));
    }
    Err(Unread::Rejected { at_end }) => {
      drop(guard);
      return Err(reject_metadata(inner, at_end));
    }
    Err(Unread::Incomplete) => return Err(Error::from_reason(INCOMPLETE)),
  };
  let (tracks, images) = tracks
    .into_iter()
    .map(|(track, frames)| {
      let image = Image {
        data_len: data.len(),
        frame_count: track.frame_count as usize,
        frames,
      };
      (track, Arc::new(image))
    })
    .unzip();
  guard.images = images;
  guard.tracks.lock().update(tracks, selected);
  Ok(())
}
