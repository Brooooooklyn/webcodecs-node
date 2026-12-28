//! The pixels of a VideoFrame, shared by its clones.

use std::sync::Arc;

use napi::bindgen_prelude::*;

use crate::codec::Frame;
use crate::webcodecs::error::not_supported_error;
use crate::webcodecs::external_memory::ExternalMemory;

use super::VideoPixelFormat;
use super::layout::{plane_count, row_bytes, row_count};
use super::pixel_format::format_describes_frame;

/// Owned native image data with no eight-bit staging or public pixel-format alias.
#[derive(Clone)]
pub(super) struct VideoFrameResource {
  pixels: Pixels,
  memory: Arc<ExternalMemory>,
}

#[derive(Clone)]
enum Pixels {
  Software {
    frame: Arc<Frame>,
    format: VideoPixelFormat,
  },
  Rgba16Float {
    width: u32,
    height: u32,
    pixels: Arc<[u16]>,
  },
}

impl From<Pixels> for VideoFrameResource {
  fn from(pixels: Pixels) -> Self {
    Self {
      pixels,
      memory: Arc::default(),
    }
  }
}

impl VideoFrameResource {
  pub(super) fn from_frame(frame: Arc<Frame>, format: VideoPixelFormat) -> Self {
    Pixels::Software { frame, format }.into()
  }

  pub(super) fn from_rgba16_float((width, height): (u32, u32), pixels: Arc<[u16]>) -> Self {
    let pixels = Pixels::Rgba16Float {
      width,
      height,
      pixels,
    };
    pixels.into()
  }

  /// Tells V8 of the memory. JS thread
  pub(super) fn report_memory(&self) {
    let bytes = match &self.pixels {
      Pixels::Software { frame, .. } => frame.byte_size(),
      Pixels::Rgba16Float { pixels, .. } => size_of_val(&**pixels),
    };
    self.memory.report_open(bytes);
  }

  pub(super) fn dimensions(&self) -> (u32, u32) {
    match &self.pixels {
      Pixels::Software { frame, .. } => (frame.width(), frame.height()),
      Pixels::Rgba16Float { width, height, .. } => (*width, *height),
    }
  }

  pub(super) fn format(&self) -> Option<VideoPixelFormat> {
    match &self.pixels {
      Pixels::Software { format, .. } => Some(*format),
      Pixels::Rgba16Float { .. } => None,
    }
  }

  pub(super) fn software(&self) -> Result<&Arc<Frame>> {
    match &self.pixels {
      Pixels::Software { frame, .. } => Ok(frame),
      Pixels::Rgba16Float { .. } => Err(not_supported_error(
        "opaque float image cannot be copied to a WebCodecs pixel format",
      )),
    }
  }

  pub(super) fn rgba16_float(&self) -> Result<&Arc<[u16]>> {
    match &self.pixels {
      Pixels::Rgba16Float { pixels, .. } => Ok(pixels),
      Pixels::Software { .. } => Err(not_supported_error(
        "VideoFrame does not contain an rgba16float image",
      )),
    }
  }

  pub(super) fn discard_alpha(&self) -> Result<Self> {
    match &self.pixels {
      Pixels::Software { frame, format } if format.has_alpha() => {
        let target_format = format.without_alpha();
        let converted = copy_without_alpha(frame, *format, target_format)?;
        Ok(Self::from_frame(Arc::new(converted), target_format))
      }
      Pixels::Rgba16Float {
        width,
        height,
        pixels,
      } => {
        let mut pixels = pixels.to_vec();
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
          *alpha = 0x3c00;
        }
        Ok(Self::from_rgba16_float((*width, *height), pixels.into()))
      }
      _ => Ok(self.clone()),
    }
  }
}

/// Sets the 4th byte of every pixel in an owned packed 32-bit RGBA/BGRA frame to 255.
pub(super) fn set_packed_rgb_opaque(frame: &mut Frame) -> Result<()> {
  let row_len = (frame.width() as usize)
    .checked_mul(4)
    .ok_or_else(|| Error::from_reason("Frame row size overflow"))?;
  let stride = frame.linesize(0) as usize;
  let plane = frame
    .plane_data_mut(0)
    .ok_or_else(|| Error::from_reason("Failed to get plane 0"))?;
  for row in plane.chunks_mut(stride) {
    pixel_simd::edit_bgra(&mut row[..row_len], false, pixel_simd::Alpha::Opaque);
  }
  Ok(())
}

/// Copies a frame with an alpha channel to its opaque counterpart without swscale:
/// - Packed RGBA/BGRA: copies plane 0 row by row and sets every alpha byte to 255.
/// - Planar YUVA (8-bit and 10-bit): copies only the 3 Y/U/V planes verbatim.
fn copy_without_alpha(
  frame: &Frame,
  source_format: VideoPixelFormat,
  target_format: VideoPixelFormat,
) -> Result<Frame> {
  if !format_describes_frame(source_format, frame) {
    return Err(Error::from_reason(format!(
      "VideoFrame format {source_format:?} does not match its pixel data (FFmpeg pixel format {})",
      frame.format_raw()
    )));
  }
  let (width, height) = (frame.width(), frame.height());
  let mut dst = Frame::new_video(width, height, target_format.to_av_format())
    .map_err(|e| Error::from_reason(format!("Failed to allocate frame for alpha discard: {e}")))?;
  let planes = plane_count(target_format);
  let opaque_rgb = target_format.is_rgb();
  for plane in 0..planes {
    let idx = plane as usize;
    let row_len = row_bytes(target_format, width, plane) as usize;
    let rows = row_count(target_format, height, plane) as usize;
    let src_data = frame.data(idx);
    let src_stride = frame.linesize(idx) as isize;
    if src_data.is_null() || row_len > src_stride.unsigned_abs() {
      return Err(Error::from_reason(format!(
        "Failed to read plane {idx} for alpha discard"
      )));
    }
    let dst_stride = dst.linesize(idx) as usize;
    let dst_plane = dst
      .plane_data_mut(idx)
      .ok_or_else(|| Error::from_reason(format!("Failed to get plane {idx} for alpha discard")))?;
    for row in 0..rows {
      let dst_row = &mut dst_plane[row * dst_stride..][..row_len];
      // SAFETY: `format_describes_frame` verified `frame` has `planes` planes matching `width`x`height`,
      // `src_data` is non-null, and `row_len <= |src_stride|`.
      unsafe {
        let src_row = src_data.offset(row as isize * src_stride);
        std::ptr::copy_nonoverlapping(src_row, dst_row.as_mut_ptr(), row_len);
      }
      if opaque_rgb {
        pixel_simd::edit_bgra(dst_row, false, pixel_simd::Alpha::Opaque);
      }
    }
  }
  dst.copy_props_from(frame).map_err(|e| {
    Error::from_reason(format!(
      "Failed to copy frame properties for alpha discard: {e}"
    ))
  })?;
  Ok(dst)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::{AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic};

  #[test]
  fn discard_alpha_packed_rgb_sets_opaque_without_mutating_source() {
    for (src_fmt, dst_fmt) in [
      (VideoPixelFormat::RGBA, VideoPixelFormat::RGBX),
      (VideoPixelFormat::BGRA, VideoPixelFormat::BGRX),
    ] {
      let mut frame = Frame::new_video(11, 7, src_fmt.to_av_format()).unwrap();
      frame.set_color_primaries(AVColorPrimaries::Smpte431);
      frame.set_color_trc(AVColorTransferCharacteristic::Gamma22);
      frame.set_colorspace(AVColorSpace::Rgb);
      frame.set_color_range(AVColorRange::Jpeg);
      let stride = frame.linesize(0) as usize;
      let plane = frame.plane_data_mut(0).unwrap();
      for row in 0..7 {
        for x in 0..11 {
          let pixel = &mut plane[row * stride + x * 4..][..4];
          pixel.copy_from_slice(&[(x * 17) as u8, (row * 31) as u8, (x + row) as u8, 42]);
        }
      }
      let resource = VideoFrameResource::from_frame(Arc::new(frame), src_fmt);
      let opaque = resource.discard_alpha().unwrap();
      assert_eq!(opaque.format(), Some(dst_fmt));

      let src_frame = resource.software().unwrap();
      let dst_frame = opaque.software().unwrap();
      assert_eq!(dst_frame.color_primaries(), AVColorPrimaries::Smpte431);
      assert_eq!(
        dst_frame.color_trc(),
        AVColorTransferCharacteristic::Gamma22
      );
      assert_eq!(dst_frame.colorspace(), AVColorSpace::Rgb);
      assert_eq!(dst_frame.color_range(), AVColorRange::Jpeg);

      let src_stride = src_frame.linesize(0) as usize;
      let dst_stride = dst_frame.linesize(0) as usize;
      let src_plane = src_frame.plane_data(0).unwrap();
      let dst_plane = dst_frame.plane_data(0).unwrap();
      for row in 0..7 {
        for x in 0..11 {
          let src_px = &src_plane[row * src_stride + x * 4..][..4];
          let dst_px = &dst_plane[row * dst_stride + x * 4..][..4];
          assert_eq!(src_px[3], 42, "source must not be mutated");
          assert_eq!(&dst_px[..3], &src_px[..3]);
          assert_eq!(dst_px[3], 255);
        }
      }
    }
  }

  #[test]
  fn discard_alpha_planar_yuva_copies_three_planes_for_odd_sizes() {
    for (src_fmt, dst_fmt) in [
      (VideoPixelFormat::I420A, VideoPixelFormat::I420),
      (VideoPixelFormat::I422A, VideoPixelFormat::I422),
      (VideoPixelFormat::I444A, VideoPixelFormat::I444),
      (VideoPixelFormat::I420AP10, VideoPixelFormat::I420P10),
      (VideoPixelFormat::I422AP10, VideoPixelFormat::I422P10),
      (VideoPixelFormat::I444AP10, VideoPixelFormat::I444P10),
    ] {
      let (w, h) = (7, 5);
      let mut frame = Frame::new_video(w, h, src_fmt.to_av_format()).unwrap();
      for p in 0..4 {
        let data = frame.plane_data_mut(p).unwrap();
        for (i, byte) in data.iter_mut().enumerate() {
          *byte = ((p * 53 + i * 7) & 0xff) as u8;
        }
      }
      let resource = VideoFrameResource::from_frame(Arc::new(frame), src_fmt);
      let opaque = resource.discard_alpha().unwrap();
      assert_eq!(opaque.format(), Some(dst_fmt));

      let src_frame = resource.software().unwrap();
      let dst_frame = opaque.software().unwrap();
      assert!(dst_frame.plane_data(3).is_none());
      for p in 0..3 {
        let len = row_bytes(dst_fmt, w, p) as usize;
        let rows = row_count(dst_fmt, h, p) as usize;
        let s_stride = src_frame.linesize(p as usize) as usize;
        let d_stride = dst_frame.linesize(p as usize) as usize;
        let s_plane = src_frame.plane_data(p as usize).unwrap();
        let d_plane = dst_frame.plane_data(p as usize).unwrap();
        for row in 0..rows {
          assert_eq!(
            &d_plane[row * d_stride..][..len],
            &s_plane[row * s_stride..][..len],
            "{src_fmt:?} plane {p} row {row}"
          );
        }
      }
    }
  }
}
