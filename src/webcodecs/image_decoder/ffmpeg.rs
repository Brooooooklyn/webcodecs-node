//! Images that FFmpeg decodes

use crate::codec::demuxer::{DemuxerContext, InputContainer, MediaType};
use crate::codec::{CodecContext, CodecError, DecoderConfig, Frame, Packet};
use crate::ffi::avutil::{av_opt_set_int, av_rescale_q};
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVRational};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::image_hints::PixelHint;
use napi::bindgen_prelude::*;

/// Decode an image with FFmpeg and give every frame a WebCodecs format, from what the file
/// header says.
pub(super) fn decode_frames(
  codec_id: AVCodecID,
  data_bytes: &[u8],
  prefer_animation: Option<bool>,
) -> Result<(CodecContext, Vec<(Frame, VideoPixelFormat)>)> {
  // Demux and decode all frames.
  let (context, mut frames) = decode_image_data(codec_id, data_bytes)?;
  let still = frames.len() == 1;

  // Apply preferAnimation: if false and format supports animation, only keep first frame
  if prefer_animation == Some(false) && !frames.is_empty() {
    frames.truncate(1);
  }

  // Give every frame a WebCodecs format that describes its bytes, converting the
  // FFmpeg formats WebCodecs has no name for (rgb24, pal8, gray, argb, ...). PNG and WebP do
  // not come here (see `layered_frames`).
  let yuv = match codec_id {
    // an AVIF that `avif::parse` declines: a single frame is a still image
    AVCodecID::Av1 => Some(still),
    _ => None,
  };
  let source = DecodedSource::Image {
    codec: codec_id,
    alpha: None,
    yuv,
    pixels: PixelHint::None,
  };
  let frames = frames
    .into_iter()
    .map(|frame| decoded_frame_format(frame, source))
    .collect::<std::result::Result<Vec<_>, _>>()
    .map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to convert decoded image: {}", e),
      )
    })?;
  Ok((context, frames))
}

/// Decode a still image (a PNG or a WebP of one frame) with FFmpeg, on this thread. Any error,
/// or anything but one frame, fails. A PNG whose image data ends early fails too, like the png
/// crate (FFmpeg keeps an image with up to 95% of its rows missing by default).
pub(super) fn decode_still(codec_id: AVCodecID, data: &[u8]) -> Result<Frame> {
  let failed = |e: CodecError| Error::new(Status::GenericFailure, format!("Decode failed: {e}"));
  let mut context = CodecContext::new_decoder(codec_id).map_err(failed)?;
  context
    .configure_decoder(&DecoderConfig {
      codec_id,
      thread_count: 1,
      extradata: None,
      low_latency: false,
      width: None,
      height: None,
    })
    .map_err(failed)?;
  if codec_id == AVCodecID::Png {
    // SAFETY: the context is a valid AVCodecContext that is not opened yet
    let set = unsafe {
      av_opt_set_int(
        context.as_mut_ptr().cast(),
        c"discard_damaged_percentage".as_ptr(),
        0,
        0,
      )
    };
    if set < 0 {
      return Err(Error::new(
        Status::GenericFailure,
        "Failed to configure the PNG decoder",
      ));
    }
  }
  context.open().map_err(failed)?;
  let mut packet = Packet::new().map_err(failed)?;
  packet.copy_data_from(data).map_err(failed)?;
  let mut frames = context.decode(Some(&packet)).map_err(failed)?;
  frames.extend(context.flush_decoder().map_err(failed)?);
  match <[Frame; 1]>::try_from(frames) {
    Ok([frame]) => Ok(frame),
    Err(_) => Err(Error::new(
      Status::GenericFailure,
      "Decode failed: not one frame",
    )),
  }
}

pub(super) fn create_image_decoder(
  codec_id: AVCodecID,
  extradata: Option<Vec<u8>>,
) -> Result<CodecContext> {
  let mut context = CodecContext::new_decoder(codec_id).map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to create decoder: {}", e),
    )
  })?;

  context
    .configure_decoder(&DecoderConfig {
      codec_id,
      thread_count: 0,
      extradata,
      low_latency: false,
      width: None,
      height: None,
    })
    .map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to configure decoder: {}", e),
      )
    })?;
  context.open().map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to open decoder: {}", e),
    )
  })?;
  Ok(context)
}

/// Decode image data using FFmpeg. Image formats are containers too: an AVIF
/// or animated JPEG XL must be demuxed into per-frame packets before decoding.
pub(super) fn decode_image_data(
  codec_id: AVCodecID,
  data: &[u8],
) -> Result<(CodecContext, Vec<crate::codec::Frame>)> {
  let container = match codec_id {
    AVCodecID::Av1 => Some(InputContainer::IsoBmff),
    AVCodecID::Jpegxl | AVCodecID::JpegxlAnim => Some(InputContainer::JpegXl),
    _ => None,
  };
  if let Some(container) = container
    && let Ok(mut demuxer) = DemuxerContext::open_buffer(data.to_vec(), container)
    && let Some(stream) = demuxer.find_best_stream(MediaType::Video).cloned()
  {
    let codec_matches = stream.codec_id == codec_id
      || matches!(
        (codec_id, stream.codec_id),
        (AVCodecID::Jpegxl, AVCodecID::JpegxlAnim) | (AVCodecID::JpegxlAnim, AVCodecID::Jpegxl)
      );
    if !codec_matches {
      return Err(Error::new(
        Status::InvalidArg,
        format!(
          "Image data codec {:?} does not match the declared MIME type codec {:?}",
          stream.codec_id, codec_id
        ),
      ));
    }
    let mut context = create_image_decoder(stream.codec_id, stream.extradata)?;
    let mut frames = Vec::new();

    while let Some((packet, stream_index)) = demuxer.read_packet().map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to demux image: {}", e),
      )
    })? {
      if stream_index == stream.index {
        frames.extend(
          context
            .decode(Some(&packet))
            .map_err(|e| Error::new(Status::GenericFailure, format!("Decode failed: {}", e)))?,
        );
      }
    }

    frames.extend(context.flush_decoder().map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to flush image decoder: {}", e),
      )
    })?);

    if !frames.is_empty() {
      normalize_frame_timing(&mut frames, stream.time_base);
      return Ok((context, frames));
    }
  }

  // Fallback for raw elementary image bitstreams that libavformat cannot
  // probe. Static formats still decode from a single packet as before.
  let mut context = create_image_decoder(codec_id, None)?;
  // Create a packet with the image data
  let mut packet = Packet::new().map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to create packet: {}", e),
    )
  })?;

  // Allocate and copy data to packet using safe wrapper
  packet.copy_data_from(data).map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to copy packet data: {}", e),
    )
  })?;

  // Decode
  let frames = context
    .decode(Some(&packet))
    .map_err(|e| Error::new(Status::GenericFailure, format!("Decode failed: {}", e)))?;

  // Flush to get any remaining frames
  let mut all_frames = frames;
  if let Ok(flushed) = context.flush_decoder() {
    all_frames.extend(flushed);
  }
  // Raw elementary image packets have no container timestamp. FFmpeg commonly
  // leaves AVFrame.pts at AV_NOPTS_VALUE; WebCodecs timestamps must never
  // expose that sentinel to JavaScript.
  for frame in &mut all_frames {
    if frame.pts() == AV_NOPTS_VALUE {
      frame.set_pts(0);
    }
  }

  Ok((context, all_frames))
}

/// Convert container time-base ticks into the microseconds required by
/// WebCodecs before frames enter the shared cache.
pub(super) fn normalize_frame_timing(frames: &mut [Frame], time_base: (i32, i32)) {
  let source = (time_base.0 > 0 && time_base.1 > 0).then_some(AVRational {
    num: time_base.0,
    den: time_base.1,
  });
  for frame in frames {
    let pts = frame.pts();
    if pts == AV_NOPTS_VALUE {
      frame.set_pts(0);
    } else if let Some(source) = source {
      frame.set_pts(unsafe { av_rescale_q(pts, source, AVRational::MICROSECONDS) });
    }
    let duration = frame.duration();
    if duration > 0
      && let Some(source) = source
    {
      frame.set_duration(unsafe { av_rescale_q(duration, source, AVRational::MICROSECONDS) });
    }
  }
}

#[cfg(test)]
mod tests {
  use super::normalize_frame_timing;
  use crate::codec::Frame;
  use crate::ffi::AV_NOPTS_VALUE;

  #[test]
  fn container_frame_without_pts_is_normalized_to_zero() {
    let mut frame = Frame::new().expect("allocate frame");
    frame.set_pts(AV_NOPTS_VALUE);
    let mut frames = [frame];

    normalize_frame_timing(&mut frames, (1, 1000));

    assert_eq!(frames[0].pts(), 0);
  }

  #[test]
  fn missing_pts_is_normalized_even_with_invalid_container_time_base() {
    let mut frame = Frame::new().expect("allocate frame");
    frame.set_pts(AV_NOPTS_VALUE);
    let mut frames = [frame];

    normalize_frame_timing(&mut frames, (0, 0));

    assert_eq!(frames[0].pts(), 0);
  }
}
