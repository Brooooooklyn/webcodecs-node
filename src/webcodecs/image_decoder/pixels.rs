//! BGRA frames

use super::frames::Base;
use crate::codec::Frame;
use crate::ffi::avutil::av_image_check_size;
use crate::ffi::{
  AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic, AVPixelFormat,
};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::animation::Rows;
use crate::webcodecs::icc::Colors;
use std::sync::Arc;

/// The rows of a BGRA frame, `stride` bytes apart
pub(super) fn rows(frame: &Frame) -> Option<Rows<'_>> {
  Some(Rows {
    pixels: frame.plane_data(0)?,
    stride: frame.linesize(0) as usize,
  })
}

/// A BGRA frame to draw on: the frame that it is drawn on, or a transparent one. None without
/// memory for it.
pub(super) fn canvas(width: u32, height: u32, base: Option<Base>) -> Option<Frame> {
  let Some(Base { frame, cleared }) = base else {
    let mut frame = Frame::new_video(width, height, AVPixelFormat::Bgra).ok()?;
    frame.plane_data_mut(0)?.fill(0);
    return Some(frame);
  };
  let mut canvas = frame.frame.shallow_clone().ok()?;
  // Its pixels are copied only while someone else has them
  drop(frame);
  canvas.make_writable().ok()?;
  if let Some(rect) = cleared {
    let stride = canvas.linesize(0) as usize;
    let pixels = canvas.plane_data_mut(0)?;
    for y in rect.y0 as usize..rect.y1 as usize {
      pixels[y * stride..][rect.x0 as usize * 4..rect.x1 as usize * 4].fill(0);
    }
  }
  Some(canvas)
}

/// Chrome's label for its 4-byte pixels
pub(super) fn bgra_format(has_alpha: bool) -> VideoPixelFormat {
  if has_alpha {
    VideoPixelFormat::BGRA
  } else {
    VideoPixelFormat::BGRX
  }
}

/// Tag a BGRA frame like the images FFmpeg decodes to RGB: RGB matrix, full range
pub(super) fn tag_rgb(frame: &mut Frame) {
  frame.set_colorspace(AVColorSpace::Rgb);
  frame.set_color_range(AVColorRange::Jpeg);
}

/// Tag a frame with the colours of its file, which are sRGB when it says nothing about them
pub(super) fn tag_colors(frame: &mut Frame, (primaries, transfer): Colors) {
  frame.set_color_primaries(primaries);
  frame.set_color_trc(transfer);
}

/// A YUV frame without the colours that its file gives it. Its samples mean nothing without matrix
/// and range. Like in Chrome, the rest is what usually goes with these.
pub(super) fn tagged_by_samples(frame: Arc<Frame>) -> Arc<Frame> {
  let (primaries, transfer) = match (frame.colorspace(), frame.color_range()) {
    (AVColorSpace::Bt709, _) => (
      AVColorPrimaries::Bt709,
      AVColorTransferCharacteristic::Bt709,
    ),
    (AVColorSpace::Bt2020Ncl, _) => (
      AVColorPrimaries::Bt2020,
      AVColorTransferCharacteristic::Bt2020_10,
    ),
    (AVColorSpace::Smpte170m, AVColorRange::Mpeg) => (
      AVColorPrimaries::Smpte170m,
      AVColorTransferCharacteristic::Smpte170m,
    ),
    // As in a JPEG
    (AVColorSpace::Smpte170m | AVColorSpace::Rgb, _) => (
      AVColorPrimaries::Bt709,
      AVColorTransferCharacteristic::Iec61966_2_1,
    ),
    _ => (
      AVColorPrimaries::Unspecified,
      AVColorTransferCharacteristic::Unspecified,
    ),
  };
  // Without memory for another AVFrame, the file's colours stay
  let Ok(mut tagged) = frame.shallow_clone() else {
    return frame;
  };
  tagged.set_color_primaries(primaries);
  tagged.set_color_trc(transfer);
  Arc::new(tagged)
}

/// Whether FFmpeg makes a frame of this size. av_frame_get_buffer fails a frame that
/// av_image_check_size rejects ((8 * width + 1024) * (height + 128) must stay under 2^31 - 1), so
/// the decode of a larger picture fails whatever its data holds. It must fail before the picture is
/// allocated: a file of a few bytes can declare 2 GiB of pixels.
pub(super) fn frame_fits(width: u32, height: u32) -> bool {
  // SAFETY: av_image_check_size reads only its arguments; a null log context is allowed.
  unsafe { av_image_check_size(width, height, 0, std::ptr::null_mut()) >= 0 }
}
