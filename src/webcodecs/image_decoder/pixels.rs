//! BGRA frames

use super::frames::Base;
use crate::codec::Frame;
use crate::ffi::avutil::av_image_check_size;
use crate::ffi::{AVColorRange, AVColorSpace, AVPixelFormat};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::animation::Rows;

/// The rows of a BGRA frame, `stride` bytes apart
pub(super) fn rows(frame: &Frame) -> Option<Rows<'_>> {
  Some(Rows {
    pixels: frame.plane_data(0)?,
    stride: frame.linesize(0) as usize,
  })
}

/// A BGRA frame to draw on: the frame that it is drawn on, or transparent. None without memory
/// for it.
pub(super) fn canvas(width: u32, height: u32, base: Option<&Base>) -> Option<Frame> {
  let mut frame = Frame::new_video(width, height, AVPixelFormat::Bgra).ok()?;
  let (row, stride) = (width as usize * 4, frame.linesize(0) as usize);
  let to = frame.plane_data_mut(0)?;
  let Some(base) = base else {
    to.fill(0);
    return Some(frame);
  };
  let below = base.frame.frame.read();
  let below = rows(&below)?;
  for (to, from) in to.chunks_mut(stride).zip(below.pixels.chunks(below.stride)) {
    to[..row].copy_from_slice(&from[..row]);
  }
  if let Some(rect) = base.cleared {
    for y in rect.y0 as usize..rect.y1 as usize {
      to[y * stride..][rect.x0 as usize * 4..rect.x1 as usize * 4].fill(0);
    }
  }
  Some(frame)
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

/// Whether FFmpeg makes a frame of this size. av_frame_get_buffer fails a frame that
/// av_image_check_size rejects ((8 * width + 1024) * (height + 128) must stay under 2^31 - 1), so
/// the decode of a larger GIF or BMP fails whatever its data holds. Their decoders then only
/// check the data, for the same outcome: decoding it first made up to 2 GiB of canvas from a file
/// of a few bytes.
pub(super) fn frame_fits(width: u32, height: u32) -> bool {
  // SAFETY: av_image_check_size reads only its arguments; a null log context is allowed.
  unsafe { av_image_check_size(width, height, 0, std::ptr::null_mut()) >= 0 }
}

/// A BGRA frame with the rows of `pixels` (see `tag_rgb`). None without memory for it.
pub(super) fn bgra_frame(width: u32, height: u32, pixels: &[u8]) -> Option<Frame> {
  let mut frame = Frame::new_video(width, height, AVPixelFormat::Bgra).ok()?;
  let (row, stride) = (width as usize * 4, frame.linesize(0) as usize);
  let rows = frame.plane_data_mut(0)?.chunks_mut(stride);
  for (to, from) in rows.zip(pixels.chunks_exact(row)) {
    to[..row].copy_from_slice(from);
  }
  frame.set_pts(0);
  tag_rgb(&mut frame);
  Some(frame)
}
