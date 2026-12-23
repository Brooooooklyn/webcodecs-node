//! Where the planes of a frame are in a buffer.

use std::ops::Range;

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::webcodecs::error::type_error;
use crate::webcodecs::webidl::{Dictionary, FromDictionary, enforced_unsigned_long};

use super::pixel_format::plane_sample;
use super::{VideoFrame, VideoPixelFormat};

/// Layout information for a single plane per WebCodecs spec
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone)]
pub struct PlaneLayout {
  /// Byte offset from the start of the buffer to the start of the plane
  pub offset: u32,
  /// Number of bytes per row (stride)
  pub stride: u32,
}

impl FromDictionary<'_> for PlaneLayout {
  const NAME: &'static str = "PlaneLayout";

  fn read(plane: &Dictionary) -> Result<Self> {
    let offset = plane.require("offset", enforced_unsigned_long)?;
    let stride = plane.require("stride", enforced_unsigned_long)?;
    Ok(Self { offset, stride })
  }
}

impl VideoFrame {
  /// Minimum stride of a plane: its columns times the bytes per element
  pub(super) fn get_min_plane_stride(format: VideoPixelFormat, width: u32, plane_idx: u32) -> u32 {
    let (sample_width, _, bytes) = plane_sample(format, plane_idx);
    width.div_ceil(sample_width) * bytes
  }

  /// Number of rows of a plane
  pub(super) fn get_plane_height(
    format: VideoPixelFormat,
    frame_height: u32,
    plane_idx: u32,
  ) -> u32 {
    let (_, sample_height, _) = plane_sample(format, plane_idx);
    frame_height.div_ceil(sample_height)
  }

  /// The planes of a `width` x `height` buffer and its size in bytes: `custom` once it is
  /// checked, or tightly packed planes. WebCodecs' "Compute Layout and Allocation Size".
  pub(super) fn resolve_layout(
    format: VideoPixelFormat,
    width: u32,
    height: u32,
    custom: Option<Vec<PlaneLayout>>,
  ) -> Result<(Vec<PlaneLayout>, usize)> {
    let packed = Self::get_plane_layouts(format, width, height);
    let layout = custom.unwrap_or_else(|| packed.clone());
    if layout.len() != packed.len() {
      return Err(type_error(&format!(
        "layout must have {} entries for format {format:?}, got {}",
        packed.len(),
        layout.len()
      )));
    }

    let mut planes: Vec<Range<u32>> = Vec::with_capacity(layout.len());
    for (index, (plane, packed)) in layout.iter().zip(&packed).enumerate() {
      if plane.stride < packed.stride {
        return Err(type_error(&format!(
          "stride {} for plane {index} is less than minimum required stride {}",
          plane.stride, packed.stride
        )));
      }
      // Chrome sizes the buffer in 32 bits too.
      let end = plane
        .stride
        .checked_mul(Self::get_plane_height(format, height, index as u32))
        .and_then(|size| size.checked_add(plane.offset))
        .ok_or_else(|| type_error("layout is too large: the planes end past 2^32 - 1 bytes"))?;
      if let Some(other) = planes
        .iter()
        .position(|other| plane.offset < other.end && other.start < end)
      {
        return Err(type_error(&format!(
          "layout planes {other} and {index} overlap"
        )));
      }
      planes.push(plane.offset..end);
    }
    let size = planes.iter().map(|plane| plane.end).max().unwrap_or(0);
    Ok((layout, size as usize))
  }

  /// The bytes that a copy into `layout` writes: the rows of every plane, joined where they touch.
  pub(super) fn layout_ranges(
    format: VideoPixelFormat,
    width: u32,
    height: u32,
    layout: &[PlaneLayout],
  ) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (plane, PlaneLayout { offset, stride }) in (0u32..).zip(layout) {
      let row_bytes = Self::get_min_plane_stride(format, width, plane) as usize;
      for row in 0..Self::get_plane_height(format, height, plane) as usize {
        let start = *offset as usize + row * *stride as usize;
        match ranges.last_mut() {
          Some(last) if last.end == start => last.end += row_bytes,
          _ => ranges.push(start..start + row_bytes),
        }
      }
    }
    ranges
  }

  /// Tightly packed plane layouts for a given format, like Chromium's VideoFrameLayout
  pub(super) fn get_plane_layouts(
    format: VideoPixelFormat,
    width: u32,
    height: u32,
  ) -> Vec<PlaneLayout> {
    let mut offset = 0;
    (0..Self::get_number_of_planes(format))
      .map(|plane| {
        let stride = Self::get_min_plane_stride(format, width, plane);
        let layout = PlaneLayout { offset, stride };
        offset += stride * Self::get_plane_height(format, height, plane);
        layout
      })
      .collect()
  }

  pub(super) fn get_number_of_planes(format: VideoPixelFormat) -> u32 {
    match format {
      // RGBA formats: single packed plane
      VideoPixelFormat::RGBA
      | VideoPixelFormat::RGBX
      | VideoPixelFormat::BGRA
      | VideoPixelFormat::BGRX => 1,
      // Semi-planar: Y plane + interleaved UV
      VideoPixelFormat::NV12 | VideoPixelFormat::NV21 => 2,
      // 3-plane formats: Y, U, V
      VideoPixelFormat::I420
      | VideoPixelFormat::I420P10
      | VideoPixelFormat::I420P12
      | VideoPixelFormat::I422
      | VideoPixelFormat::I422P10
      | VideoPixelFormat::I422P12
      | VideoPixelFormat::I444
      | VideoPixelFormat::I444P10
      | VideoPixelFormat::I444P12 => 3,
      // 4-plane formats: Y, U, V, A
      VideoPixelFormat::I420A
      | VideoPixelFormat::I420AP10
      | VideoPixelFormat::I422A
      | VideoPixelFormat::I422AP10
      | VideoPixelFormat::I444A
      | VideoPixelFormat::I444AP10 => 4,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::Frame;

  #[test]
  fn layout_ranges_join_rows_that_touch_and_skip_padding() {
    let format = VideoPixelFormat::I420;
    let ranges = |layout| VideoFrame::layout_ranges(format, 4, 4, layout);
    let (packed, size) = VideoFrame::resolve_layout(format, 4, 4, None).unwrap();
    assert_eq!(size, 24);
    assert_eq!(ranges(&packed), std::slice::from_ref(&(0..24)));

    let plane = |offset, stride| PlaneLayout { offset, stride };
    let padded = vec![plane(0, 4), plane(20, 2), plane(24, 3)];
    let (padded, size) = VideoFrame::resolve_layout(format, 4, 4, Some(padded)).unwrap();
    assert_eq!(size, 30);
    assert_eq!(ranges(&padded), [0..16, 20..26, 27..29]);
  }

  #[test]
  fn planes_must_not_overlap() {
    let layout = |planes: [(u32, u32); 3]| {
      let layout = planes
        .map(|(offset, stride)| PlaneLayout { offset, stride })
        .to_vec();
      VideoFrame::resolve_layout(VideoPixelFormat::I420, 4, 4, Some(layout))
        .map(|(_, size)| size)
        .map_err(|error| error.reason.to_string())
    };
    // Planes may come in any order and touch.
    assert_eq!(layout([(8, 4), (4, 2), (0, 2)]), Ok(24));
    for (planes, pair) in [
      ([(0, 4), (16, 2), (16, 2)], "1 and 2"),
      ([(0, 4), (15, 2), (20, 2)], "0 and 1"),
      ([(8, 4), (0, 2), (3, 2)], "1 and 2"),
      // Interleaved, but the row of one plane includes the other.
      ([(0, 4), (16, 4), (18, 4)], "1 and 2"),
    ] {
      let error = layout(planes).unwrap_err();
      assert_eq!(error, format!("TypeError: layout planes {pair} overlap"));
    }
  }

  #[test]
  fn a_layout_past_32_bits_is_a_type_error() {
    for plane in [(u32::MAX - 1, 8), (0, u32::MAX), (u32::MAX, u32::MAX)] {
      let layout = vec![PlaneLayout {
        offset: plane.0,
        stride: plane.1,
      }];
      let error = VideoFrame::resolve_layout(VideoPixelFormat::RGBA, 2, 2, Some(layout)).err();
      assert!(error.unwrap().reason.starts_with("TypeError:"));
    }
  }

  #[test]
  fn the_planes_of_every_format_are_those_of_ffmpeg() {
    use VideoPixelFormat as F;
    for format in [
      F::I420,
      F::I420A,
      F::I422,
      F::I422A,
      F::I444,
      F::I444A,
      F::NV12,
      F::NV21,
      F::RGBA,
      F::RGBX,
      F::BGRA,
      F::BGRX,
      F::I420P10,
      F::I420AP10,
      F::I422P10,
      F::I422AP10,
      F::I444P10,
      F::I444AP10,
      F::I420P12,
      F::I422P12,
      F::I444P12,
    ] {
      let av = format.to_av_format();
      let without_x = match format {
        F::RGBX => F::RGBA,
        F::BGRX => F::BGRA,
        format => format,
      };
      assert_eq!(F::from_av_format(av), Some(without_x));
      for (width, height) in [(1, 1), (17, 9), (64, 48)] {
        let frame = Frame::new_video(width, height, av).unwrap();
        let planes = VideoFrame::get_number_of_planes(format);
        assert!(frame.plane_data(planes as usize).is_none(), "{format:?}");
        for plane in 0..planes {
          let row = VideoFrame::get_min_plane_stride(format, width, plane) as usize;
          let rows = VideoFrame::get_plane_height(format, height, plane) as usize;
          let stride = frame.linesize(plane as usize) as usize;
          assert_eq!(
            frame.plane_data(plane as usize).unwrap().len(),
            (rows - 1) * stride + row,
            "{format:?}, plane {plane} of {width}x{height}"
          );
        }
      }
    }
  }
}
