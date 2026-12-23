//! The work of a decode() call: its turn, the read of the data, and the frame

use super::avif::decode_avif;
use super::bmp::bmp_frames;
use super::failure::{
  closed_error, decode_failure, fail_webp_decoder, frame_failure, frame_index_error,
  reject_metadata,
};
use super::ffmpeg::decode_frames;
use super::gif::gif_frames;
use super::hooks::{before_decode_read, before_store_frames};
use super::init::{ColorSpaceConversion, ImageDecodeResult, ImageDecoderData};
use super::jpeg::{JpegFill, JpegState, jpeg_frame};
use super::jxl::jxl_frames;
use super::layered::{drawing_for, layered_codec, layered_frames};
use super::state::{CachedFrame, ImageDecoderInner, MissingAvifItem};
use crate::codec::CodecContext;
use crate::ffi::AVCodecID;
use crate::webcodecs::avif::{self, Avif};
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::error::invalid_state_error;
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::{VideoFrame, VideoPixelFormat};
use napi::bindgen_prelude::*;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Return a requested cached frame, or None while a streamed image may still
/// grow to contain that frame. This implementation only emits complete frames;
/// completeFramesOnly=false therefore retains the allowed complete-frame
/// behavior rather than exposing partial progressive generations.
pub(super) fn decode_cached_frame(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  frame_index: usize,
  epoch: u64,
) -> Result<Option<ImageDecodeResult>> {
  let (needs_cache, data_complete, jpeg) = {
    let guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    // A frame failure that left the decoder open: one that the collector found for this
    // decode(), or one that a reset() kept (`frame_failed`, and the frames that all failed
    // below). Like Chrome's decoder, which stays failed, the decode() fails, whatever the frame
    // index. It closes the decoder on the JS thread, where a reset() made first still keeps the
    // failure (`apply_frame_failure`). Once the JS thread has read the end of a JPEG stream, it
    // waits for the end's result (`complete`), as Chrome answers in the order it was asked,
    // unless the collector left that to the JS thread (`end_deferred`).
    if !guard.closed
      && (guard.frame_failed.is_some() || guard.frames_failed)
      && guard.cache_epoch == epoch
    {
      if guard.stream_ended && !guard.complete.load(Ordering::Acquire) && !guard.end_deferred {
        return Ok(None);
      }
      return Err(frame_failure(frame_index));
    }
    if guard.closed {
      return Err(closed_error(&guard, frame_index));
    }
    // A WebP whose data had an error after its header: like Chrome, whose demuxer is gone until
    // the end of the data, every decode() waits (see `WebpState::lost`).
    if guard.layered.webp.lost
      && guard.layered.webp.header.is_some()
      && !guard.complete.load(Ordering::Acquire)
    {
      return Ok(None);
    }
    // A read of a PNG or a WebP draws the frames of this epoch now (`LayeredState::drawing`): like
    // Chrome's decoder, which decodes a frame once, wait for them rather than draw them again
    if drawing_for(&guard, epoch) {
      return Ok(None);
    }
    (
      guard.cached_frames.is_none(),
      guard.complete.load(Ordering::Acquire),
      guard.codec_id == Some(AVCodecID::Mjpeg),
    )
  };
  let layered = inner
    .lock()
    .is_ok_and(|guard| layered_codec(guard.codec_id));

  // Like Chrome, a JPEG has one frame: another index fails once the data is complete, before
  // any decode.
  if jpeg && frame_index > 0 {
    return if data_complete {
      Err(frame_index_error(frame_index, 1))
    } else {
      Ok(None)
    };
  }

  // One decode() at a time decodes a JPEG frame with all the data: another one made in the same
  // epoch waits for it, and takes its frame or its failure (see `JpegFill`).
  let (needs_cache, _fill) = if jpeg && needs_cache && data_complete {
    let mut guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    if guard.jpeg_fill == Some(epoch) {
      return Ok(None);
    }
    let needs_cache = guard.cached_frames.is_none();
    let fill = (needs_cache && guard.cache_epoch == epoch).then(|| {
      guard.jpeg_fill = Some(epoch);
      JpegFill { inner, epoch }
    });
    (needs_cache, fill)
  } else {
    (needs_cache, None)
  };

  // A reset can clear the cache. For fully buffered input, reconstruct it now;
  // for a live stream, wait for the collector's next successful probe. A JPEG stream's data so
  // far is tried by the collector, in the stream's order (`FrameCall::Arrival`); here only once
  // the data is complete (`FrameCall::Decode`). A PNG or a WebP is read again now, like Chrome,
  // whose decoder has the data so far after a reset().
  if needs_cache && (data_complete || jpeg || layered) {
    before_decode_read();
    cache_decoded_frames(inner, FrameCall::Decode(epoch), data_complete, false)
      .map_err(|error| decode_failure(inner, epoch, frame_index, error))?;
  }

  let mut guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if guard.closed {
    return Err(closed_error(&guard, frame_index));
  }
  // A read that started drawing the frames after the check above: the read made here left them
  // to it (`layered_frames`), and this waits for them
  if drawing_for(&guard, epoch) {
    return Ok(None);
  }

  // A JPEG that was not decoded above because the data was not complete then waits for the
  // signal that comes with `complete` (`FrameCall::Decode`), even when the data is complete now.
  let data_complete = if jpeg {
    data_complete
  } else {
    guard.complete.load(Ordering::Acquire)
  };
  // The declared sample count, not the valid cached prefix, decides whether an index exists.
  // On an open stream an out-of-range decode still waits for the end, as it does without corruption.
  if let Some(frame_count) = guard.declared_samples
    && frame_index >= frame_count
  {
    if !data_complete {
      return Ok(None);
    }
    return Err(frame_index_error(frame_index, frame_count));
  }
  // An arrived corrupt sample fails at its own index, even while the stream is open. Valid
  // earlier frames remain available; this is separate from ordinary truncated samples.
  if let Some(index) = guard.corrupt_sample
    && frame_index >= index
  {
    guard.frame_failed = Some(epoch);
    return Err(frame_failure(frame_index));
  }

  // A simple lossy WebP whose frame a decode() tries while its data is not all here: like
  // Chrome, the frame is RGB from then on, also after a reset() (image_decoder_core.cc
  // have_completed_rgb_decode_). Else it is YUV planes, decoded once all the data is here.
  let webp = guard.codec_id == Some(AVCodecID::Webp);
  let webp_yuv = webp
    && guard
      .layered
      .webp
      .header
      .is_some_and(|header| header.simple_lossy);
  if webp_yuv
    && frame_index == 0
    && !guard.all_data
    && guard
      .cached_frames
      .as_ref()
      .is_some_and(|frames| !frames.is_empty())
  {
    guard.rgb_decode = true;
  }

  let Some(frames) = guard.cached_frames.as_ref() else {
    if !data_complete {
      return Ok(None);
    }
    return Err(Error::new(
      Status::GenericFailure,
      "No frames available - decoding may have failed",
    ));
  };

  if frame_index >= frames.len() {
    if !data_complete {
      return Ok(None);
    }
    if frame_index == 0 {
      match guard.missing_item {
        Some(MissingAvifItem::UnexpectedEnd) => {
          return Err(Error::new(
            Status::InvalidArg,
            "RangeError: Unexpected end of image. Request for frame index 0 can't be satisfied.",
          ));
        }
        Some(MissingAvifItem::DecodeError) => {
          guard.frame_failed = Some(epoch);
          return Err(frame_failure(frame_index));
        }
        None => {}
      }
    }
    // A frame of an AVIF track whose samples did not all arrive before the stream ended: like
    // Chrome, the decode() fails with EncodingError, and the decoder closes on the JS thread
    // (`apply_frame_failure`).
    let frame_count = guard.declared_samples.unwrap_or(frames.len());
    if frame_index < frame_count {
      guard.frame_failed = Some(epoch);
      return Err(frame_failure(frame_index));
    }
    return Err(frame_index_error(frame_index, frame_count));
  }

  // Clone the Arc to share the frame data (no pixel copy needed).
  let (frame_arc, format, duration) = match &frames[frame_index] {
    CachedFrame::Decoded {
      frame,
      format,
      duration,
    } => (frame.clone(), *format, *duration),
    // A still WebP whose frame has only its image chunk header (`WebpState::unnumbered`): like
    // Chrome, a decode() made now fails the decoder (see below)
    CachedFrame::Pending if webp && guard.layered.webp.unnumbered => {
      return Err(fail_webp_decoder(&mut guard, epoch, frame_index));
    }
    CachedFrame::Pending if !data_complete => return Ok(None),
    CachedFrame::Pending => {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "RangeError: Unexpected end of image. Request for frame index {frame_index} can't be satisfied."
        ),
      ));
    }
    // Like Chrome, a WebP frame that fails fails the decoder at once (`fail_webp_decoder`)
    CachedFrame::Failed { .. } if webp => {
      return Err(fail_webp_decoder(&mut guard, epoch, frame_index));
    }
    CachedFrame::Failed { .. } => {
      // Chrome tries the frame, and the failed frames it is drawn on, and remembers them
      let mut failed = vec![frame_index];
      while let CachedFrame::Failed { required: Some(i) } = frames[failed[failed.len() - 1]] {
        failed.push(i);
      }
      let count = frames.len();
      guard.failed_frames.extend(failed);
      // Once every frame failed, Chrome fails the decoder and closes it. While more data can
      // come, it waits for the data before it rejects.
      if guard.failed_frames.len() == count {
        guard.frames_failed = true;
        // Not for a decode() that a reset() made stale (it built these frames after the reset()):
        // like Chrome, whose reset() drops the result of a decode in flight, it rejects with
        // AbortError (`abort_if_reset`), and the decoder stays failed: the next decode() closes it.
        if guard.cache_epoch == epoch {
          guard.close();
        }
        return Err(Error::new(
          Status::GenericFailure,
          format!("Failed to decode frame at index {frame_index}"),
        ));
      }
      if !data_complete {
        return Ok(None);
      }
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "RangeError: Unexpected end of image. Request for frame index {frame_index} can't be satisfied."
        ),
      ));
    }
  };
  // The YUV frame of a simple lossy WebP that Chrome now decodes to RGB (see `webp_yuv`)
  let (frame_arc, format) =
    if webp_yuv && frame_index == 0 && format == VideoPixelFormat::I420 && guard.rgb_decode {
      let source = DecodedSource::Image {
        codec: AVCodecID::Webp,
        alpha: Some(false),
        yuv: Some(false),
        pixels: PixelHint::None,
      };
      let converted = frame_arc
        .read()
        .shallow_clone()
        .and_then(|frame| decoded_frame_format(frame, source))
        .map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to convert decoded image: {e}"),
          )
        })?;
      let frame = converted.0.into_shared();
      if let Some(slot) = guard
        .cached_frames
        .as_mut()
        .and_then(|frames| frames.get_mut(0))
      {
        *slot = CachedFrame::Decoded {
          frame: frame.clone(),
          format: converted.1,
          duration,
        };
      }
      (frame, converted.1)
    } else {
      (frame_arc, format)
    };
  let pts = frame_arc.read().pts();

  // Per Chromium behavior: "default" extracts color space, "none" ignores it.
  let extract_color_space = guard.color_space_conversion == ColorSpaceConversion::Default;
  let video_frame = VideoFrame::from_internal_arc_with_color_space(
    frame_arc,
    format,
    pts,
    duration,
    extract_color_space,
  );

  Ok(Some(ImageDecodeResult {
    image: video_frame,
    complete: true,
  }))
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
    if let Ok(mut guard) = self.0.lock() {
      guard.decode_turn += 1;
      guard.decode_notify.notify_waiters();
    }
  }
}

/// Wait for the turn of the decode() call with this ticket (see `DecodeTurn`)
pub(super) async fn wait_for_turn(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  ticket: u64,
) -> Result<()> {
  let notify = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?
    .decode_notify
    .clone();
  loop {
    // Registered before the check, so a turn given in between still wakes it
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    let turn = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?
      .decode_turn;
    if turn == ticket {
      return Ok(());
    }
    notified.await;
  }
}

/// Who asks for the frames. Only the JPEG path tells them apart (see `jpeg_frame`).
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

/// Attempt to cache every frame currently present in the buffered bytes (`data_complete`: all
/// the bytes are there). Failures do not resolve `tracks.ready`, which lets streamed images retry
/// as more bytes arrive. A rejected metadata is left to `close_if_metadata_failed`, a failed frame
/// to the JS thread (see `ImageDecoderInner::frame_failed`).
/// `stream_ended`: the stream has ended, and this is its last refresh (an AVIF that still
/// lacks a box then fails, see `Avif::Incomplete`).
pub(super) fn cache_decoded_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  call: FrameCall,
  data_complete: bool,
  stream_ended: bool,
) -> Result<()> {
  // A PNG or a WebP reads only what it needs of the data (see `layered_frames`)
  if inner
    .lock()
    .is_ok_and(|guard| layered_codec(guard.codec_id))
  {
    return layered_frames(inner, call, data_complete, stream_ended);
  }
  // Snapshot everything needed for FFmpeg work under the mutex, then release
  // it. Large animated images can take a long time to decode; close() and
  // reset() must remain responsive while that work is in flight.
  let (
    data_bytes,
    codec_id,
    mime_type,
    prefer_animation,
    desired_width,
    desired_height,
    jpeg_state,
    cache_epoch,
    complete,
    terminal_stream,
  ) = {
    let guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    if guard.closed {
      return Err(invalid_state_error("ImageDecoder is closed"));
    }

    let data_bytes = match &guard.data {
      ImageDecoderData::Vec(vec) => vec.clone(),
      ImageDecoderData::Empty => {
        return Err(Error::new(Status::GenericFailure, "No data available"));
      }
    };

    (
      data_bytes,
      guard.codec_id,
      guard.mime_type.clone(),
      guard.prefer_animation,
      guard.desired_width,
      guard.desired_height,
      JpegState {
        all_data: guard.all_data,
        complete: guard.complete.load(Ordering::Acquire),
        rgb_decode: guard.rgb_decode,
        cache_epoch: guard.cache_epoch,
      },
      guard.cache_epoch,
      guard.complete.load(Ordering::Acquire),
      guard.terminal_stream,
    )
  };

  // Invalid MIME types are intentionally accepted by the constructor and
  // reject decode(), as required by the WebCodecs ImageDecoder algorithm.
  let codec_id = codec_id.ok_or_else(|| {
    Error::new(
      Status::GenericFailure,
      format!("Unsupported image type: {}", mime_type),
    )
  })?;

  if codec_id == AVCodecID::Mjpeg {
    let desired = desired_width.zip(desired_height);
    return match jpeg_frame(inner, &data_bytes, desired, jpeg_state, call)? {
      Some((frame, format)) => store_frames(
        inner,
        cache_epoch,
        &data_bytes,
        vec![CachedFrame::Decoded {
          frame: frame.into_shared(),
          format,
          duration: None,
        }],
        1,
        None,
        None,
        None,
        None,
        None,
      ),
      // the metadata, but no frame yet
      None => Ok(()),
    };
  }

  // Chrome decodes GIF with Wuffs and BMP with the image crate: gif_decoder and bmp_decoder
  // follow them. FFmpeg decodes the other formats.
  let gif_or_bmp = match codec_id {
    AVCodecID::Gif => {
      let (frames, repetition_count) =
        gif_frames(inner, &data_bytes, data_complete, prefer_animation)?;
      Some((frames, Some((true, repetition_count))))
    }
    AVCodecID::Bmp => Some((bmp_frames(inner, &data_bytes, data_complete)?, None)),
    _ => None,
  };
  if let Some((frames, animation)) = gif_or_bmp {
    let frame_count = frames.len();
    return store_frames(
      inner,
      cache_epoch,
      &data_bytes,
      frames,
      frame_count,
      None,
      animation,
      None,
      None,
      None,
    );
  }

  if codec_id == AVCodecID::Jpegxl {
    let mut image = jxl_frames(inner, &data_bytes, data_complete)?;
    if prefer_animation == Some(false) {
      image.durations.truncate(1);
      image.frames.truncate(1);
    }
    let count = image.durations.len();
    let decoded = image.frames.len();
    return store_frames(
      inner,
      cache_epoch,
      &data_bytes,
      image.frames,
      count,
      None,
      Some((image.repetition.is_some(), image.repetition.unwrap_or(0.0))),
      (decoded < count).then_some(count),
      None,
      (decoded < count).then_some(decoded),
    );
  }

  // Chrome reads an AVIF with CrabbyAvif, and so does `avif`. FFmpeg's mov demuxer decodes
  // what it declines (a grid, ...) as before.
  // A reset clears the cache but not terminal-stream provenance. Rebuild with the final probe's
  // size hint and missing-sample rules, even when that probe's commit became stale.
  let complete = complete && !terminal_stream;
  let stream_ended = stream_ended || terminal_stream;
  let size_hint = if complete {
    data_bytes.len() as u64
  } else {
    avif::STREAM_SIZE_HINT
  };
  let avif = match codec_id {
    AVCodecID::Av1 => avif::parse(&data_bytes, prefer_animation, size_hint),
    _ => Avif::Decline,
  };
  // An AVIF's durations come from its track (see `decode_avif`)
  let track_timing = matches!(avif, Avif::Image(_));
  let (context, frames, frame_count, declared_samples, missing_item, corrupt_sample) = match avif {
    Avif::Image(image) => {
      let len = data_bytes.len();
      if std::iter::once(&image.color)
        .chain(&image.alpha)
        .any(|samples| samples.past_size_hint(size_hint))
      {
        return Err(reject_metadata(inner, false));
      }
      let (context, frames, corrupt_sample) =
        decode_avif(&data_bytes, &image).inspect_err(|_| {
          // The samples that have arrived do not decode: the frames cached from fewer bytes
          // are stale, and decode() then fails like Chrome's.
          if let Ok(mut guard) = inner.lock()
            && guard.cache_epoch == cache_epoch
            && len >= guard.cached_data_len
          {
            guard.cached_frames = None;
          }
        })?;
      // A complete in-memory input whose samples do not decode fails here. A terminated stream
      // instead preserves its valid prefix and records the missing samples or item below.
      if complete && corrupt_sample.is_none() && frames.len() < image.color.len() {
        return Err(Error::new(
          Status::GenericFailure,
          "Failed to decode frame at index 0",
        ));
      }
      // A stream that ended before the samples of a track's last frames: Chrome counts them, and
      // A stream that ended before the samples of a track's last frames or of a still item:
      // Chrome counts those frames. A still item follows its first missing read: a read past the
      // end or a progressive item fails the decode, while a short read only reports no frame.
      let missing_item =
        if stream_ended && !image.color.is_track() && frames.len() < image.color.len() {
          std::iter::once(&image.color)
            .chain(&image.alpha)
            .find(|samples| !samples.arrived(len, 0))
            .map(|samples| {
              if samples.is_progressive() || samples.decode_error_on_truncation(len, 0) {
                MissingAvifItem::DecodeError
              } else {
                MissingAvifItem::UnexpectedEnd
              }
            })
        } else {
          None
        };
      let declared_samples = ((corrupt_sample.is_some() || stream_ended)
        && frames.len() < image.color.len())
      .then_some(image.color.len());
      (
        context,
        frames,
        image.color.len(),
        declared_samples,
        missing_item,
        corrupt_sample,
      )
    }
    // a track sample past the size hint (see `Avif::PastSizeHint`)
    Avif::PastSizeHint => return Err(reject_metadata(inner, false)),
    // Chrome waits for the boxes the brands need, and fails the metadata when the data ends
    // before them. At the end of a stream it marks the data complete first: `completed`
    // resolves.
    Avif::Incomplete if complete || stream_ended => {
      return Err(reject_metadata(inner, true));
    }
    Avif::Incomplete => {
      return Err(Error::new(
        Status::GenericFailure,
        "The AVIF data is incomplete",
      ));
    }
    _ => {
      let (context, frames) = decode_frames(codec_id, &data_bytes, prefer_animation)?;
      let frame_count = frames.len();
      (context, frames, frame_count, None, None, None)
    }
  };

  // Chrome gives every frame of an animation its duration. FFmpeg's 0 is no duration; a
  // track's 0 is one.
  let frames = frames
    .into_iter()
    .map(|(f, format)| {
      let duration = (frame_count > 1 && (f.duration() > 0 || track_timing)).then(|| f.duration());
      CachedFrame::Decoded {
        frame: f.into_shared(),
        format,
        duration,
      }
    })
    .collect();
  store_frames(
    inner,
    cache_epoch,
    &data_bytes,
    frames,
    frame_count,
    Some(context),
    None,
    declared_samples,
    missing_item,
    corrupt_sample,
  )
}

/// Cache the frames of `data` (see `CachedFrame`), unless reset()/close() or a newer probe came
/// first. `frame_count` is the track's frame count: an AVIF track also counts the frames whose
/// samples have not arrived yet. `animation`: whether the track is one, and its repetition
/// count, None to leave them as they are. `declared_samples` and `missing_item`: see `ImageDecoderInner`.
#[allow(clippy::too_many_arguments)]
pub(super) fn store_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  cache_epoch: u64,
  data: &[u8],
  frames: Vec<CachedFrame>,
  frame_count: usize,
  context: Option<CodecContext>,
  animation: Option<(bool, f64)>,
  declared_samples: Option<usize>,
  missing_item: Option<MissingAvifItem>,
  corrupt_sample: Option<usize>,
) -> Result<()> {
  before_store_frames();
  let mut guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if guard.closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  // reset()/close() invalidated the work, or a newer streamed probe already
  // committed more input. Never overwrite either state with this snapshot.
  if guard.cache_epoch != cache_epoch || data.len() < guard.cached_data_len {
    return Ok(());
  }
  let prefer_animation = guard.prefer_animation;

  if let Ok(mut track_inner) = guard.tracks.inner.lock()
    && let Some(track) = track_inner.tracks.get_mut(0)
  {
    if frame_count > 0 {
      track.frame_count = frame_count as u32;
    }
    if prefer_animation == Some(false) {
      track.animated = false;
      track.repetition_count = 0.0;
    } else if let Some((animated, repetition_count)) = animation {
      track.animated = animated;
      track.repetition_count = repetition_count;
    }
  }

  guard.cached_frames = Some(frames);
  guard.context = context;
  guard.cached_data_len = data.len();
  guard.declared_samples = declared_samples;
  guard.missing_item = missing_item;
  guard.corrupt_sample = corrupt_sample;

  Ok(())
}

#[cfg(test)]
mod tests {
  use super::super::state::{ImageDecoderInner, reset_or_closed};
  use super::super::testing::{JPEG_420, close, jpeg_decoder, reset};
  use super::super::tracks::signal_tracks_ready;
  use super::DecodeTurn;
  use napi::tokio::sync::Notify;
  use std::sync::atomic::Ordering;
  use std::sync::{Arc, Mutex};

  /// `jpeg_decoder` before its tracks are ready, with a waiter enabled on `tracks.ready_notify`
  /// (what `tracks.ready` waits on) and one on `decode_notify` (what decode() calls wait on)
  fn waiters_before_the_tracks() -> (Arc<Mutex<ImageDecoderInner>>, Arc<Notify>, Arc<Notify>) {
    let inner = jpeg_decoder(JPEG_420);
    let (ready_notify, decode_notify) = {
      let guard = inner.lock().unwrap();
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
    assert_eq!(inner.lock().unwrap().decode_turn, 1);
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
    assert!(!inner.lock().unwrap().tracks.ready.load(Ordering::Acquire));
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
