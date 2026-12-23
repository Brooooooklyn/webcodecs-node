//! copyTo() and allocationSize().

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::codec::{Frame, Scaler};
use crate::webcodecs::buffer_source;
use crate::webcodecs::error::{
  invalid_state_error, not_supported_error, throw_invalid_state_error, throw_not_supported_error,
  type_error,
};
use crate::webcodecs::webidl::{Dictionary, FromDictionary, enumeration, sequence, string};

use super::buffer_flags::is_resizable;
use super::color_space::rgb_copy_tags;
use super::geometry::parse_visible_rect;
use super::pixel_format::{format_describes_frame, get_subsampling_factors, plane_sample};
use super::{DOMRectInit, PlaneLayout, VideoFrame, VideoPixelFormat};

/// predefined RGB target color spaces.
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredefinedColorSpace {
  #[napi(value = "srgb")]
  Srgb,
  #[napi(value = "display-p3")]
  DisplayP3,
}

/// options for copyTo operation.
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone)]
pub struct VideoFrameCopyToOptions {
  /// target RGB color space.
  pub color_space: Option<PredefinedColorSpace>,
  /// Target pixel format (for format conversion)
  pub format: Option<VideoPixelFormat>,
  /// Region to copy (not yet implemented)
  pub rect: Option<DOMRectInit>,
  /// Layout for output planes
  pub layout: Option<Vec<PlaneLayout>>,
}

/// PredefinedColorSpace values that Chrome knows but cannot copy to: NotSupportedError, not
/// TypeError.
const UNSUPPORTED_COPY_COLOR_SPACES: [&str; 6] = [
  "rec2020",
  "srgb-linear",
  "display-p3-linear",
  "rec2100-hlg",
  "rec2100-pq",
  "rec2100-linear",
];
const UNSUPPORTED_COLOR_SPACE_MESSAGE: &str =
  "This pixel conversion to this color space is not supported.";

/// copyTo / allocationSize options after WebIDL conversion.
struct CopyToOptions {
  options: VideoFrameCopyToOptions,
  /// colorSpace is one of `UNSUPPORTED_COPY_COLOR_SPACES`. Like Chrome, this NotSupportedError
  /// comes after the closed check.
  unsupported_color_space: bool,
}

impl FromDictionary<'_> for CopyToOptions {
  const NAME: &'static str = "VideoFrameCopyToOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let color_space = options.get("colorSpace", |value| {
      let name = value.coerce_to_string()?.to_unknown();
      let supported = !UNSUPPORTED_COPY_COLOR_SPACES.contains(&string(name)?.as_str());
      supported.then(|| enumeration(name)).transpose()
    })?;
    let format = options.get("format", enumeration)?;
    let layout = options.get("layout", |layout| sequence(layout, PlaneLayout::convert))?;
    let rect = options.get("rect", DOMRectInit::convert)?;
    Ok(Self {
      unsupported_color_space: matches!(color_space, Some(None)),
      options: VideoFrameCopyToOptions {
        color_space: color_space.flatten(),
        format,
        rect,
        layout,
      },
    })
  }
}

/// How many row bands an RGB copy of `width` x `height` is split into: one per 256K pixels, at
/// most 4, and at most the number of cores.
fn rgb_copy_bands(width: u32, height: u32) -> u32 {
  const PIXELS_PER_BAND: u64 = 256 * 1024;
  const MAX_BANDS: u64 = 4;
  static CORES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
  let cores =
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u64));
  let by_size = width as u64 * height as u64 / PIXELS_PER_BAND;
  by_size.min(MAX_BANDS).min(cores).min(height as u64).max(1) as u32
}

/// `Scaler::copy_rect_to_rgb`, with a large rect split into row bands that run on scoped threads.
/// Each output row depends only on its own source row, so the bytes are the same either way.
/// Every band is written before this returns, and the calling (JS) thread waits meanwhile.
#[allow(clippy::too_many_arguments)]
fn copy_rect_to_rgb_in_bands(
  src: &Frame,
  rect: (u32, u32, u32, u32),
  tags: [i32; 4],
  target_p3: bool,
  bgr: bool,
  same_format: bool,
  src_x: bool,
  dst: &mut [u8],
  stride: usize,
) -> Result<()> {
  let (x, y, width, height) = rect;
  let copy = |top: u32, rows: u32, band: &mut [u8]| {
    Scaler::copy_rect_to_rgb(
      src,
      (x, y + top, width, rows),
      tags,
      target_p3,
      bgr,
      same_format,
      src_x,
      band,
      stride,
    )
    .map_err(|e| not_supported_error(&e.to_string()))
  };
  let bands = rgb_copy_bands(width, height);
  if bands <= 1 {
    return copy(0, height, dst);
  }

  // Disjoint parts of `dst`, one per band. The last band takes the rest.
  let rows_per_band = height.div_ceil(bands);
  let mut parts = Vec::with_capacity(bands as usize);
  let mut rest = dst;
  let mut top = 0;
  while top < height {
    let rows = rows_per_band.min(height - top);
    let take = if top + rows == height {
      rest.len()
    } else {
      (rows as usize * stride).min(rest.len())
    };
    let (band, tail) = std::mem::take(&mut rest).split_at_mut(take);
    parts.push(parking_lot::Mutex::new(Some((top, rows, band))));
    rest = tail;
    top += rows;
  }

  // Whoever takes a band from its slot first copies it. This thread then takes every band left,
  // which also covers a thread that failed to spawn or has not started yet.
  let run = |part: &parking_lot::Mutex<Option<(u32, u32, &mut [u8])>>| {
    let taken = part.lock().take();
    match taken {
      Some((top, rows, band)) => copy(top, rows, band),
      None => Ok(()),
    }
  };
  std::thread::scope(|scope| {
    let handles: Vec<_> = parts[1..]
      .iter()
      .filter_map(|part| {
        std::thread::Builder::new()
          .spawn_scoped(scope, || run(part))
          .ok()
      })
      .collect();
    let mut result = parts.iter().try_for_each(run);
    for handle in handles {
      let band = handle
        .join()
        .unwrap_or_else(|_| Err(Error::new(Status::GenericFailure, "copy thread panicked")));
      if result.is_ok() {
        result = band;
      }
    }
    result
  })
}

impl VideoFrame {
  pub(super) fn allocation_size_of(&self, env: &Env, options: Unknown) -> Result<u32> {
    // Like Chrome, the options convert (and their getters run) before the closed check.
    let CopyToOptions {
      options,
      unsupported_color_space,
    } = CopyToOptions::convert(options)?;
    let options = Some(options);
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    let inner = match guard.as_ref() {
      Some(inner) => inner,
      _ => return throw_invalid_state_error(env, "VideoFrame is closed"),
    };

    if inner.resource.format().is_none() {
      return throw_not_supported_error(
        env,
        "Failed to execute 'allocationSize' on 'VideoFrame': Operation is not supported when format is null.",
      );
    }
    if unsupported_color_space {
      return Err(not_supported_error(UNSUPPORTED_COLOR_SPACE_MESSAGE));
    }

    let (frame, original_format) = inner.resource.software()?;
    let format = options
      .as_ref()
      .and_then(|o| o.format)
      .unwrap_or(original_format);

    // Check if format conversion is supported
    // Per WPT: YUV→RGB and RGB→RGB work; RGB→YUV throws NotSupportedError
    if format != original_format && !original_format.can_convert_to(format) {
      return throw_not_supported_error(
        env,
        &format!(
          "Format conversion from {:?} to {:?} is not supported",
          original_format, format
        ),
      );
    }

    // Use rect from options or default to visible rect
    let (width, height) = if let Some(ref opts) = options {
      if let Some(ref rect) = opts.rect {
        // Parse and validate rect
        let default_rect = (
          inner.visible_left as f64,
          inner.visible_top as f64,
          inner.visible_width as f64,
          inner.visible_height as f64,
        );
        // Conversion precedes cropping, so offsets follow the output format.
        let frame_guard = frame.read();
        let (_, _, w, h) = parse_visible_rect(
          default_rect,
          Some(rect),
          frame_guard.width(),
          frame_guard.height(),
          format,
        )?;
        (w, h)
      } else {
        (inner.visible_width, inner.visible_height)
      }
    } else {
      (inner.visible_width, inner.visible_height)
    };

    let layout = options.and_then(|options| options.layout);
    let (_, size) = Self::resolve_layout(format, width, height, layout)?;
    Ok(size as u32)
  }

  /// The synchronous body of copyTo. The destination bytes are looked up after every options
  /// getter has run and written before any JS runs again.
  pub(super) fn copy_into(
    &self,
    env: &Env,
    destination: Unknown,
    options: Unknown,
  ) -> Result<Vec<PlaneLayout>> {
    // WebIDL order: the destination converts before the options, so a bad destination rejects
    // without running the options getters. The bytes it views can change once they run, so they
    // are looked up again below. Chrome rejects a resizable or growable buffer here.
    let converted = buffer_source::copy_to_destination(env.raw(), &destination)?;
    if is_resizable(env, &converted)? {
      return Err(type_error(
        "The provided ArrayBufferView value must not be resizable.",
      ));
    }
    let CopyToOptions {
      options,
      unsupported_color_space,
    } = CopyToOptions::convert(options)?;

    // Get format, rect info and validate the options (brief lock)
    let (
      frame,
      color_tags,
      format,
      rect_x,
      rect_y,
      rect_width,
      rect_height,
      layout,
      size,
      original_format,
      needs_conversion,
    ) = {
      let guard = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

      let inner = match guard.as_ref() {
        Some(inner) => inner,
        _ => return Err(invalid_state_error("VideoFrame is closed")),
      };

      if inner.resource.format().is_none() {
        return Err(not_supported_error(
          "Failed to execute 'copyTo' on 'VideoFrame': Operation is not supported when format is null.",
        ));
      }
      if unsupported_color_space {
        return Err(not_supported_error(UNSUPPORTED_COLOR_SPACE_MESSAGE));
      }
      let (frame, original_format) = inner.resource.software()?;
      let format = options.format.unwrap_or(original_format);

      // Check if format conversion is supported
      // Per WPT: YUV→RGB and RGB→RGB work; RGB→YUV throws NotSupportedError
      let needs_conversion = format != original_format;
      if needs_conversion && !original_format.can_convert_to(format) {
        return Err(not_supported_error(&format!(
          "Format conversion from {:?} to {:?} is not supported",
          original_format, format
        )));
      }

      // Parse rect (default to visible rect)
      // Conversion precedes cropping, so offsets follow the output format.
      let default_rect = (
        inner.visible_left as f64,
        inner.visible_top as f64,
        inner.visible_width as f64,
        inner.visible_height as f64,
      );
      let frame_guard = frame.read();
      let (rect_x, rect_y, rect_width, rect_height) = parse_visible_rect(
        default_rect,
        options.rect.as_ref(),
        frame_guard.width(),
        frame_guard.height(),
        format,
      )?;
      drop(frame_guard);
      // Chromium's YUV view starts at the common chroma-aligned origin.
      let (h_factor, v_factor) = get_subsampling_factors(original_format);
      let rect_x = rect_x / h_factor * h_factor;
      let rect_y = rect_y / v_factor * v_factor;

      let (layout, size) = Self::resolve_layout(format, rect_width, rect_height, options.layout)?;

      (
        frame.clone(),
        // color metadata belongs to the VideoFrame, not necessarily its AVFrame.
        rgb_copy_tags(&inner.color_space),
        format,
        rect_x,
        rect_y,
        rect_width,
        rect_height,
        layout,
        size,
        original_format,
        needs_conversion,
      )
    };

    // No JS runs from here until the copy ends, so the destination cannot change under it.
    let destination = buffer_source::copy_to_destination(env.raw(), &destination)?;
    if destination.is_detached()? {
      return Err(type_error("destination is detached"));
    }
    if destination.len() < size {
      return Err(type_error(&format!(
        "destination buffer too small: need {} bytes, got {}",
        size,
        destination.len()
      )));
    }
    // Like Chrome, an explicit format must be an RGB one, even when it is the frame's own
    // format. Chrome checks this after the destination.
    if options.format.is_some() && !format.is_rgb() {
      return Err(not_supported_error(
        "copyTo() doesn't support explicit copy to non-RGB formats. Remove the format option to copy in the frame's pixel format.",
      ));
    }
    let target_color = options
      .format
      .map(|_| options.color_space.unwrap_or(PredefinedColorSpace::Srgb));

    let ranges = || Self::layout_ranges(format, rect_width, rect_height, &layout);
    destination.write_ranges(size, ranges, |dest| {
      // Hold the frame's read lock for the duration of the copy
      let frame = frame.read();
      let rect = (rect_x, rect_y, rect_width, rect_height);
      if let Some(target) = target_color {
        return copy_rect_to_rgb_in_bands(
          &frame,
          rect,
          color_tags,
          target == PredefinedColorSpace::DisplayP3,
          matches!(format, VideoPixelFormat::BGRA | VideoPixelFormat::BGRX),
          !needs_conversion,
          matches!(
            original_format,
            VideoPixelFormat::RGBX | VideoPixelFormat::BGRX
          ),
          dest
            .get_mut(layout[0].offset as usize..)
            .unwrap_or_default(),
          layout[0].stride as usize,
        );
      }
      Self::copy_cropped_data(&frame, format, rect, dest, &layout)
    })?;
    Ok(layout)
  }

  /// Copy cropped region from frame to buffer (row-by-row per plane)
  fn copy_cropped_data(
    frame: &Frame,
    format: VideoPixelFormat,
    (rect_x, rect_y, rect_width, rect_height): (u32, u32, u32, u32),
    dest: &mut [u8],
    layout: &[PlaneLayout],
  ) -> Result<()> {
    // The planes are read with `format`'s geometry, so it must be the frame's real layout.
    if !format_describes_frame(format, frame) {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "VideoFrame format {:?} does not match its pixel data (FFmpeg pixel format {})",
          format,
          frame.format_raw()
        ),
      ));
    }
    for (plane_idx, plane) in (0u32..).zip(layout) {
      let (plane_h_factor, plane_v_factor, plane_sample_bytes) = plane_sample(format, plane_idx);

      // Calculate plane dimensions
      let plane_src_x = rect_x / plane_h_factor;
      let plane_src_y = rect_y / plane_v_factor;
      let plane_width = rect_width.div_ceil(plane_h_factor);
      let plane_height = rect_height.div_ceil(plane_v_factor);
      let row_bytes = (plane_width * plane_sample_bytes) as usize;
      let (dest_plane_offset, dest_stride) = (plane.offset as usize, plane.stride as usize);

      // Get source plane data and stride (FFmpeg allows a negative stride)
      let src_data = frame.data(plane_idx as usize);
      let src_stride = frame.linesize(plane_idx as usize) as isize;

      if src_data.is_null() {
        return Err(Error::new(
          Status::GenericFailure,
          format!("Plane {} data is null", plane_idx),
        ));
      }

      // Every row read must stay inside the plane: FFmpeg allocates `height` rows
      // (subsampled sizes rounded up) of `|linesize|` bytes each.
      let plane_rows = frame.height().div_ceil(plane_v_factor) as u64;
      let src_row_start = (plane_src_x as usize) * (plane_sample_bytes as usize);
      if plane_src_y as u64 + plane_height as u64 > plane_rows
        || src_row_start + row_bytes > src_stride.unsigned_abs()
      {
        return Err(Error::new(
          Status::GenericFailure,
          format!("Copy region is outside plane {} of the frame", plane_idx),
        ));
      }
      // Callers size `dest` from the same layout. Check anyway: `dest` can be JS memory.
      if plane_height > 0
        && (plane_height as usize - 1)
          .checked_mul(dest_stride)
          .and_then(|v| v.checked_add(dest_plane_offset))
          .and_then(|v| v.checked_add(row_bytes))
          .is_none_or(|end| end > dest.len())
      {
        return Err(Error::new(
          Status::GenericFailure,
          format!(
            "Copy region does not fit the destination for plane {}",
            plane_idx
          ),
        ));
      }

      // Copy row by row
      for row in 0..plane_height {
        let dest_row_offset = dest_plane_offset + (row as usize) * dest_stride;

        unsafe {
          let src_row = src_data
            .offset((plane_src_y + row) as isize * src_stride)
            .add(src_row_start);
          std::ptr::copy_nonoverlapping(
            src_row,
            dest.as_mut_ptr().add(dest_row_offset),
            row_bytes, // Always copy the actual data width, not the padded stride
          );
        }
      }
    }

    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::AVPixelFormat;

  fn copy(
    frame: &Frame,
    format: VideoPixelFormat,
    rect: (u32, u32, u32, u32),
    dest: &mut [u8],
  ) -> Result<()> {
    let layout = VideoFrame::get_plane_layouts(format, rect.2, rect.3);
    VideoFrame::copy_cropped_data(frame, format, rect, dest, &layout)
  }

  #[test]
  fn copy_needs_a_format_that_describes_the_frame() {
    let mut dest = vec![0u8; 64 * 64 * 4];
    // rgb24 labelled RGBX read 4 bytes per pixel from 3-byte pixels (#127)
    let rgb24 = Frame::new_video(64, 64, AVPixelFormat::Rgb24).unwrap();
    assert!(copy(&rgb24, VideoPixelFormat::RGBX, (0, 0, 64, 64), &mut dest).is_err());
    let yuv = Frame::new_video(64, 64, AVPixelFormat::Yuv420p).unwrap();
    assert!(copy(&yuv, VideoPixelFormat::I444, (0, 0, 64, 64), &mut dest).is_err());
    assert!(copy(&yuv, VideoPixelFormat::I420, (0, 0, 64, 64), &mut dest).is_ok());
    // Decoded RGB video is I444 over the G, B, R planes
    let gbrp = Frame::new_video(64, 64, AVPixelFormat::Gbrp).unwrap();
    assert!(copy(&gbrp, VideoPixelFormat::I444, (0, 0, 64, 64), &mut dest).is_ok());
    let bgra = Frame::new_video(64, 64, AVPixelFormat::Bgra).unwrap();
    assert!(copy(&bgra, VideoPixelFormat::BGRX, (0, 0, 64, 64), &mut dest).is_ok());
    assert!(copy(&bgra, VideoPixelFormat::RGBX, (0, 0, 64, 64), &mut dest).is_err());
  }

  #[test]
  fn copy_reads_and_writes_only_inside_the_planes() {
    let mut frame = Frame::new_video(16, 16, AVPixelFormat::Yuv420p).unwrap();
    for plane in 0..3 {
      frame.plane_data_mut(plane).unwrap().fill(plane as u8 + 1);
    }
    let mut dest = vec![0u8; 16 * 16 * 3 / 2];
    assert!(copy(&frame, VideoPixelFormat::I420, (0, 0, 16, 16), &mut dest).is_ok());
    assert_eq!(&dest[..256], &[1u8; 256][..]);
    assert_eq!(&dest[256..320], &[2u8; 64][..]);
    assert_eq!(&dest[320..], &[3u8; 64][..]);
    // rows below the frame
    assert!(copy(&frame, VideoPixelFormat::I420, (0, 2, 16, 16), &mut dest).is_err());
    // columns past the row stride
    let stride = frame.linesize(0) as u32;
    assert!(
      copy(
        &frame,
        VideoPixelFormat::I420,
        (stride, 0, 16, 2),
        &mut dest
      )
      .is_err()
    );
    // destination too small
    assert!(
      copy(
        &frame,
        VideoPixelFormat::I420,
        (0, 0, 16, 16),
        &mut dest[..100]
      )
      .is_err()
    );
  }
}
