//! The read of the data so far: the track, and what it takes to decode its frames

use super::avif::read_avif;
use super::bmp::read_bmp;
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
use std::mem;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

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

/// What a read found
pub(super) type Read = (ImageTrackData, Box<dyn ImageFrames>);

/// Why a read found no image
pub(super) enum Unread {
  /// Its header has not all arrived. When that was all the data, what decode() rejects with.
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
  /// Chrome has no such image, or none that this reads. decode() rejects with it.
  Error(Error),
}

/// Whether the stream's collector reads this format after every chunk: like Chrome, which reads
/// each chunk, its header and each frame count once the read of the chunk that brings their bytes
/// is done. The others are read at growing sizes.
pub(super) fn reads_every_chunk(codec_id: Option<AVCodecID>) -> bool {
  matches!(codec_id, Some(AVCodecID::Png | AVCodecID::Webp))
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
    let mut guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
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
    // An unknown MIME type is accepted by the constructor and rejects decode(), as in the
    // specification
    _ => Err(Unread::Error(unsupported(inner))),
  };
  let mut guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if guard.closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  guard.crc = crc;
  guard.webp = webp;
  let (mut track, frames) = match read {
    Ok(read) => read,
    Err(Unread::Unchanged) => return Ok(()),
    Err(Unread::Lost) => {
      guard.image = None;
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
    Err(Unread::Incomplete) => {
      let error = Error::new(Status::GenericFailure, "Incomplete image data");
      guard.unread = Some(error.reason.clone());
      return Err(error);
    }
    Err(Unread::Error(error)) => {
      guard.unread = Some(error.reason.clone());
      return Err(error);
    }
  };
  // Chrome's PNG and WebP decoders do not know the option
  if prefer_animation == Some(false) && !reads_every_chunk(codec_id) {
    track = ImageTrackData::new(track.frame_count.min(1) as usize, None);
  }
  if let Ok(mut tracks) = guard.tracks.inner.lock()
    && let Some(stored) = tracks.tracks.get_mut(0)
  {
    *stored = track.clone();
  }
  guard.image = Some(Arc::new(Image {
    data_len: data.len(),
    frame_count: track.frame_count as usize,
    frames,
  }));
  Ok(())
}

fn unsupported(inner: &Arc<Mutex<ImageDecoderInner>>) -> Error {
  let mime_type = inner
    .lock()
    .map(|guard| guard.mime_type.clone())
    .unwrap_or_default();
  Error::new(
    Status::GenericFailure,
    format!("Unsupported image type: {mime_type}"),
  )
}
