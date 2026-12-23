//! Images that FFmpeg decodes

use super::pixels::frame_fits;
use crate::codec::{CodecContext, DecoderConfig, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::ffi::avutil::av_opt_set_int;
use crate::webcodecs::bitstream::av1::max_frame_sizes;
use napi::bindgen_prelude::*;
use std::ffi::CStr;
use std::fmt::Display;

/// FFmpeg makes no larger frames (see `frame_fits`)
const MAX_PIXELS: i64 = 1 << 28;

fn decode_failed(error: impl Display) -> Error {
  Error::new(Status::GenericFailure, format!("Decode failed: {error}"))
}

/// Decode a still image (a PNG or a WebP of one frame) with FFmpeg, on this thread. Any error,
/// or anything but one frame, fails. A PNG whose image data ends early fails too, like the png
/// crate (FFmpeg keeps an image with up to 95% of its rows missing by default).
pub(super) fn decode_still(codec_id: AVCodecID, data: &[u8]) -> Result<Frame> {
  let mut context = CodecContext::new_decoder(codec_id).map_err(decode_failed)?;
  context
    .configure_decoder(&DecoderConfig {
      codec_id,
      thread_count: 1,
      extradata: None,
      low_latency: false,
      width: None,
      height: None,
    })
    .map_err(decode_failed)?;
  if codec_id == AVCodecID::Png {
    set_option(&mut context, c"discard_damaged_percentage", 0)?;
  }
  context.open().map_err(decode_failed)?;
  let mut packet = Packet::new().map_err(decode_failed)?;
  packet.copy_data_from(data).map_err(decode_failed)?;
  let mut frames = context.decode(Some(&packet)).map_err(decode_failed)?;
  frames.extend(context.flush_decoder().map_err(decode_failed)?);
  match <[Frame; 1]>::try_from(frames) {
    Ok([frame]) => Ok(frame),
    Err(_) => Err(decode_failed("not one frame")),
  }
}

/// Set an integer option of a context that is not opened yet
fn set_option(context: &mut CodecContext, name: &CStr, value: i64) -> Result<()> {
  // SAFETY: the context is a valid AVCodecContext, and the name a C string
  let set = unsafe { av_opt_set_int(context.as_mut_ptr().cast(), name.as_ptr(), value, 0) };
  if set < 0 {
    return Err(Error::new(
      Status::GenericFailure,
      "Failed to configure decoder",
    ));
  }
  Ok(())
}

/// A decoder that gives each frame as soon as it has its packet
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
      low_latency: true,
      width: None,
      height: None,
    })
    .map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to configure decoder: {}", e),
      )
    })?;
  // dav1d takes the size of a frame header, which can be larger than the sequence header allows
  set_option(&mut context, c"max_pixels", MAX_PIXELS)?;
  context.open().map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to open decoder: {}", e),
    )
  })?;
  Ok(context)
}

/// Decode a temporal unit. FFmpeg looks at the size of a frame once it is decoded, and a few hundred
/// bytes can hold one of 65536x65536 pixels: a sequence header that allows frames too large for
/// FFmpeg fails here, before the decoder allocates them.
pub(super) fn decode_av1(decoder: &mut CodecContext, packet: &Packet) -> Result<Vec<Frame>> {
  let fits =
    |size: Option<(u32, u32)>| size.is_some_and(|(width, height)| frame_fits(width, height));
  if !max_frame_sizes(packet.as_slice()).all(fits) {
    return Err(decode_failed("the picture is too large"));
  }
  decoder.decode(Some(packet)).map_err(decode_failed)
}
