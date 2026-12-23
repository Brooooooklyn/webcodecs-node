//! BGRA frames

use crate::codec::Frame;
use crate::ffi::avutil::{av_frame_copy_props, av_image_check_size};
use crate::ffi::{AVColorRange, AVColorSpace, AVPixelFormat};

/// The rows of a BGRA frame, packed
pub(super) fn canvas_bytes(frame: &Frame) -> Vec<u8> {
  let (row, stride) = (frame.width() as usize * 4, frame.linesize(0) as usize);
  let mut out = Vec::with_capacity(row * frame.height() as usize);
  if let Some(data) = frame.plane_data(0) {
    for line in data.chunks(stride).take(frame.height() as usize) {
      out.extend_from_slice(&line[..row]);
    }
  }
  out
}

/// A BGRA frame of `width` x `height` with the packed rows of `canvas`, the properties of the
/// decoded frame `props` (colour tags, side data), and `pts`. None without memory for it.
pub(super) fn canvas_frame(
  width: u32,
  height: u32,
  canvas: &[u8],
  props: &Frame,
  pts: i64,
) -> Option<Frame> {
  let mut frame = Frame::new_video(width, height, AVPixelFormat::Bgra).ok()?;
  // SAFETY: both frames are valid
  if unsafe { av_frame_copy_props(frame.as_mut_ptr(), props.as_ptr()) } < 0 {
    return None;
  }
  let (row, stride) = (width as usize * 4, frame.linesize(0) as usize);
  let rows = frame.plane_data_mut(0)?.chunks_mut(stride);
  for (to, from) in rows.zip(canvas.chunks_exact(row)) {
    to[..row].copy_from_slice(from);
  }
  frame.set_pts(pts);
  frame.set_duration(0);
  frame.set_colorspace(AVColorSpace::Rgb);
  frame.set_color_range(AVColorRange::Jpeg);
  Some(frame)
}

/// Whether `bgra_frame` can make a frame of this size. av_frame_get_buffer fails a frame that
/// av_image_check_size rejects ((8 * width + 1024) * (height + 128) must stay under 2^31 - 1), so
/// the decode of a larger GIF or BMP fails whatever its data holds. Their decoders then only
/// check the data, for the same outcome: decoding it first made up to 2 GiB of canvas from a file
/// of a few bytes.
pub(super) fn frame_fits(width: u32, height: u32) -> bool {
  // SAFETY: av_image_check_size reads only its arguments; a null log context is allowed.
  unsafe { av_image_check_size(width, height, 0, std::ptr::null_mut()) >= 0 }
}

/// A BGRA frame with the rows of `pixels`, tagged RGB matrix and full range like the images
/// FFmpeg decodes to RGB. None without memory for it.
pub(super) fn bgra_frame(width: u32, height: u32, pixels: &[u8], pts: i64) -> Option<Frame> {
  let mut frame = Frame::new_video(width, height, AVPixelFormat::Bgra).ok()?;
  let (row, stride) = (width as usize * 4, frame.linesize(0) as usize);
  let rows = frame.plane_data_mut(0)?.chunks_mut(stride);
  for (to, from) in rows.zip(pixels.chunks_exact(row)) {
    to[..row].copy_from_slice(from);
  }
  frame.set_pts(pts);
  frame.set_colorspace(AVColorSpace::Rgb);
  frame.set_color_range(AVColorRange::Jpeg);
  Some(frame)
}
