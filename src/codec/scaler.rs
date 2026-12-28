//! Safe wrapper around FFmpeg SwsContext
//!
//! Provides pixel format conversion and image scaling functionality.

use crate::ffi::{
  AVColorSpace, AVPixelFormat, SwsContext,
  swscale::{
    SWS_BILINEAR, SWS_CS_BT2020, SWS_CS_FCC, SWS_CS_ITU709, SWS_CS_SMPTE170M, SWS_CS_SMPTE240M,
    sws_freeContext, sws_getCoefficients, sws_getContext, sws_scale, sws_setColorspaceDetails,
  },
};
use std::ptr::NonNull;

use super::{CodecError, CodecResult, Frame};

/// The YUV to RGB step of `copy_rect_to_rgb`, see `YuvMatrixRow`.
unsafe extern "C" fn yuv_matrix_row(
  y16: *const u16,
  u: *const u8,
  v: *const u8,
  a: *const u8,
  dst: *mut u8,
  pixels: i32,
  constants: i32,
  bgr: i32,
) {
  use pixel_simd::avif::{Constants, Matrix, expanded_to_bgra, expanded_to_rgba};
  let matrix = match constants / 2 {
    0 => Matrix::Bt601,
    1 => Matrix::Bt709,
    _ => Matrix::Bt2020,
  };
  let constants = Constants::new(matrix, constants % 2 == 1);
  let pixels = pixels as usize;
  // SAFETY: the caller has this many samples in buffers of its own, and room for the pixels.
  let (y16, [u, v, a], dst) = unsafe {
    (
      std::slice::from_raw_parts(y16, pixels),
      [u, v, a].map(|samples| std::slice::from_raw_parts(samples, pixels)),
      std::slice::from_raw_parts_mut(dst, 4 * pixels),
    )
  };
  if bgr != 0 {
    expanded_to_bgra(y16, u, v, a, &constants, dst);
  } else {
    expanded_to_rgba(y16, u, v, a, &constants, dst);
  }
}

/// How [`Scaler::copy_rect_to_rgb`] makes 8-bit RGB with alpha of a picture
#[derive(Debug, Clone, Copy)]
pub struct ToRgb {
  /// AVCOL_* primaries, trc, matrix and range, -1 for the one that the picture has
  pub tags: [i32; 4],
  /// Display P3 instead of sRGB
  pub to_p3: bool,
  /// BGRA instead of RGBA
  pub to_bgr: bool,
  /// The target is the format of the VideoFrame. With `from_x`, that picks Chrome's alpha handling.
  pub same_format: bool,
  /// The VideoFrame is RGBX or BGRX
  pub from_x: bool,
}

/// Safe wrapper around SwsContext for pixel format conversion and scaling
pub struct Scaler {
  ptr: NonNull<SwsContext>,
  src_width: u32,
  src_height: u32,
  src_format: AVPixelFormat,
  dst_width: u32,
  dst_height: u32,
  dst_format: AVPixelFormat,
}

impl Scaler {
  /// Convert the rect (x, y, w, h) of `src` to rows `stride` bytes apart in `dst`.
  pub fn copy_rect_to_rgb(
    src: &Frame,
    rect: (u32, u32, u32, u32),
    conversion: ToRgb,
    dst: &mut [u8],
    stride: usize,
  ) -> CodecResult<()> {
    let (x, y, w, h) = rect;
    let ToRgb {
      tags: [primaries, transfer, matrix, range],
      to_p3,
      to_bgr,
      same_format,
      from_x,
    } = conversion;
    let end = (h as usize)
      .checked_sub(1)
      .and_then(|rows| rows.checked_mul(stride))
      .and_then(|v| v.checked_add(w as usize * 4));
    if end.is_none_or(|end| end > dst.len()) || stride > isize::MAX as usize {
      return Err(CodecError::InvalidConfig(
        "copy rect does not fit the destination".into(),
      ));
    }
    let result = unsafe {
      crate::ffi::accessors::ffframe_copy_rect_to_rgb(
        src.as_ptr(),
        x as i32,
        y as i32,
        w as i32,
        h as i32,
        primaries,
        transfer,
        matrix,
        range,
        to_p3.into(),
        to_bgr.into(),
        same_format.into(),
        from_x.into(),
        yuv_matrix_row,
        dst.as_mut_ptr(),
        stride as isize,
      )
    };
    crate::ffi::check_error(result)?;
    Ok(())
  }

  /// Create a new scaler for the given conversion
  pub fn new(
    src_width: u32,
    src_height: u32,
    src_format: AVPixelFormat,
    dst_width: u32,
    dst_height: u32,
    dst_format: AVPixelFormat,
  ) -> CodecResult<Self> {
    // swscale asserts (aborting the process) on an invalid format; `None` is what
    // `Frame::format()` returns for a format AVPixelFormat does not list.
    if src_format == AVPixelFormat::None || dst_format == AVPixelFormat::None {
      return Err(CodecError::InvalidConfig(format!(
        "Cannot create scaler: unsupported pixel format ({:?} to {:?})",
        src_format, dst_format
      )));
    }
    let ptr = unsafe {
      sws_getContext(
        src_width as i32,
        src_height as i32,
        src_format.as_raw(),
        dst_width as i32,
        dst_height as i32,
        dst_format.as_raw(),
        SWS_BILINEAR,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null(),
      )
    };

    NonNull::new(ptr)
      .map(|ptr| Self {
        ptr,
        src_width,
        src_height,
        src_format,
        dst_width,
        dst_height,
        dst_format,
      })
      .ok_or(CodecError::InvalidConfig(format!(
        "Cannot create scaler from {:?} {}x{} to {:?} {}x{}",
        src_format, src_width, src_height, dst_format, dst_width, dst_height
      )))
  }

  /// Create a scaler for format conversion only (no scaling)
  #[cfg(test)]
  pub fn new_converter(
    width: u32,
    height: u32,
    src_format: AVPixelFormat,
    dst_format: AVPixelFormat,
  ) -> CodecResult<Self> {
    Self::new(width, height, src_format, width, height, dst_format)
  }

  /// Convert with the YUV coefficients of `matrix` instead of BT.601. `src_full` and
  /// `dst_full` tell which side holds full-range samples.
  pub fn set_color(
    &mut self,
    matrix: AVColorSpace,
    src_full: bool,
    dst_full: bool,
  ) -> CodecResult<()> {
    let coefficients = match matrix {
      AVColorSpace::Bt709 => SWS_CS_ITU709,
      AVColorSpace::Fcc => SWS_CS_FCC,
      AVColorSpace::Smpte240m => SWS_CS_SMPTE240M,
      AVColorSpace::Bt2020Ncl | AVColorSpace::Bt2020Cl => SWS_CS_BT2020,
      AVColorSpace::Rgb
      | AVColorSpace::Unspecified
      | AVColorSpace::Bt470bg
      | AVColorSpace::Smpte170m
      | AVColorSpace::Ycgco => SWS_CS_SMPTE170M,
    };
    let result = unsafe {
      let table = sws_getCoefficients(coefficients);
      sws_setColorspaceDetails(
        self.ptr.as_ptr(),
        table,
        src_full as i32,
        table,
        dst_full as i32,
        0,
        1 << 16,
        1 << 16,
      )
    };
    if result < 0 {
      return Err(CodecError::InvalidConfig(format!(
        "No {:?} conversion from {:?} to {:?}",
        matrix, self.src_format, self.dst_format
      )));
    }
    Ok(())
  }

  /// Scale/convert a frame
  ///
  /// The destination frame must already have buffers allocated with the correct format/dimensions
  pub fn scale(&self, src: &Frame, dst: &mut Frame) -> CodecResult<()> {
    // sws_scale() only gets pointers, so nothing else tells it that a frame is smaller, or has
    // fewer planes, than what this scaler was made for.
    let of = |frame: &Frame| (frame.format(), frame.width(), frame.height());
    if of(src) != (self.src_format, self.src_width, self.src_height)
      || of(dst) != (self.dst_format, self.dst_width, self.dst_height)
    {
      return Err(CodecError::InvalidConfig(format!(
        "scaler from {:?} {}x{} to {:?} {}x{} given {:?} and {:?}",
        self.src_format,
        self.src_width,
        self.src_height,
        self.dst_format,
        self.dst_width,
        self.dst_height,
        of(src),
        of(dst)
      )));
    }

    // Prepare source data pointers and strides
    let src_data: [*const u8; 4] = [src.data(0), src.data(1), src.data(2), src.data(3)];
    let src_linesize: [i32; 4] = [
      src.linesize(0),
      src.linesize(1),
      src.linesize(2),
      src.linesize(3),
    ];

    // Prepare destination data pointers and strides
    let dst_data: [*mut u8; 4] = [
      dst.data_mut(0),
      dst.data_mut(1),
      dst.data_mut(2),
      dst.data_mut(3),
    ];
    let dst_linesize: [i32; 4] = [
      dst.linesize(0),
      dst.linesize(1),
      dst.linesize(2),
      dst.linesize(3),
    ];

    let result = unsafe {
      sws_scale(
        self.ptr.as_ptr(),
        src_data.as_ptr(),
        src_linesize.as_ptr(),
        0,
        self.src_height as i32,
        dst_data.as_ptr(),
        dst_linesize.as_ptr(),
      )
    };

    if result != self.dst_height as i32 {
      return Err(CodecError::InvalidState(format!(
        "Scaling produced {} rows instead of {}",
        result, self.dst_height
      )));
    }

    // Copy metadata from source
    dst.set_pts(src.pts());
    dst.set_duration(src.duration());
    dst.set_color_primaries(src.color_primaries());
    dst.set_color_trc(src.color_trc());
    dst.set_colorspace(src.colorspace());
    dst.set_color_range(src.color_range());

    Ok(())
  }

  /// Scale/convert a frame, allocating a new destination frame
  pub fn scale_alloc(&self, src: &Frame) -> CodecResult<Frame> {
    let mut dst = Frame::new_video(self.dst_width, self.dst_height, self.dst_format)?;
    self.scale(src, &mut dst)?;
    Ok(dst)
  }

  // ========================================================================
  // Accessors
  // ========================================================================

  /// Get source width
  pub fn src_width(&self) -> u32 {
    self.src_width
  }

  /// Get source height
  pub fn src_height(&self) -> u32 {
    self.src_height
  }

  /// Get source format
  pub fn src_format(&self) -> AVPixelFormat {
    self.src_format
  }

  /// Get destination width
  pub fn dst_width(&self) -> u32 {
    self.dst_width
  }

  /// Get destination height
  pub fn dst_height(&self) -> u32 {
    self.dst_height
  }

  /// Get destination format
  pub fn dst_format(&self) -> AVPixelFormat {
    self.dst_format
  }
}

impl Drop for Scaler {
  fn drop(&mut self) {
    unsafe { sws_freeContext(self.ptr.as_ptr()) }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_scaler_creation() {
    let scaler = Scaler::new(
      1920,
      1080,
      AVPixelFormat::Yuv420p,
      1280,
      720,
      AVPixelFormat::Yuv420p,
    );
    assert!(scaler.is_ok());
  }

  #[test]
  fn test_converter_creation() {
    let converter = Scaler::new_converter(1920, 1080, AVPixelFormat::Rgba, AVPixelFormat::Yuv420p);
    assert!(converter.is_ok());
  }

  /// sws_scale() would read the planes that such a frame lacks.
  #[test]
  fn frames_of_another_format_are_refused() {
    let scaler = Scaler::new_converter(64, 64, AVPixelFormat::Yuv420p, AVPixelFormat::Rgba);
    let scaler = scaler.unwrap();
    let nv12 = Frame::new_video(64, 64, AVPixelFormat::Nv12).unwrap();
    assert!(scaler.scale_alloc(&nv12).is_err());
    let i420 = Frame::new_video(64, 64, AVPixelFormat::Yuv420p).unwrap();
    let mut packed = Frame::new_video(64, 64, AVPixelFormat::Rgb24).unwrap();
    assert!(scaler.scale(&i420, &mut packed).is_err());
    assert!(scaler.scale_alloc(&i420).is_ok());
  }

  /// BT.709 limited-range tags [primaries, trc, matrix, range].
  const BT709_LIMITED: [i32; 4] = [
    crate::ffi::AVColorPrimaries::Bt709 as i32,
    crate::ffi::AVColorTransferCharacteristic::Bt709 as i32,
    crate::ffi::AVColorSpace::Bt709 as i32,
    crate::ffi::AVColorRange::Mpeg as i32,
  ];

  /// 4x2 I420 frame: row 0 is Y=235 (white), row 1 is Y=16 (black), U=V=128.
  fn white_black_i420() -> Frame {
    let mut frame = Frame::new_video(4, 2, AVPixelFormat::Yuv420p).unwrap();
    let y_stride = frame.linesize(0) as usize;
    let y = frame.plane_data_mut(0).unwrap();
    y[..4].fill(235);
    y[y_stride..y_stride + 4].fill(16);
    for plane in 1..3 {
      frame.plane_data_mut(plane).unwrap().fill(128);
    }
    frame
  }

  const TO_RGBA: ToRgb = ToRgb {
    tags: BT709_LIMITED,
    to_p3: false,
    to_bgr: false,
    same_format: false,
    from_x: false,
  };

  #[test]
  fn copy_rect_to_rgb_limited_white_black() {
    let frame = white_black_i420();
    for to_bgr in [false, true] {
      let mut dst = [0u8; 4 * 4 * 2];
      Scaler::copy_rect_to_rgb(
        &frame,
        (0, 0, 4, 2),
        ToRgb { to_bgr, ..TO_RGBA },
        &mut dst,
        16,
      )
      .unwrap();
      for px in dst[..16].chunks(4) {
        assert_eq!(px, [255, 255, 255, 255]);
      }
      for px in dst[16..].chunks(4) {
        assert_eq!(px, [0, 0, 0, 255]);
      }
    }
  }

  /// A rect gives the bytes that the whole picture has there: at odd positions, where the first
  /// pixel shares its chroma with one outside, and across the chunks that the rows are read in.
  #[test]
  fn copy_rect_to_rgb_starts_anywhere() {
    const SIZE: (usize, usize) = (620, 5);
    for name in [
      "yuv420p",
      "nv12",
      "yuva422p",
      "yuv444p",
      "yuv411p",
      "yuv420p10le",
      "yuva444p12le",
      "gbrp",
      "gbrp10le",
    ] {
      let mut frame = Frame::new_video_named(SIZE.0 as u32, SIZE.1 as u32, name);
      let mut noise = 1u32;
      for plane in 0..4 {
        for byte in frame.plane_data_mut(plane).unwrap_or_default() {
          noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
          *byte = (noise >> 16) as u8;
        }
      }
      let copy = |rect: (u32, u32, u32, u32)| {
        let stride = 4 * rect.2 as usize;
        let mut dst = vec![0; stride * rect.3 as usize];
        Scaler::copy_rect_to_rgb(&frame, rect, TO_RGBA, &mut dst, stride).unwrap();
        dst
      };
      let whole = copy((0, 0, SIZE.0 as u32, SIZE.1 as u32));
      for x in [1, 2, 3, 255, 256, 257] {
        for width in [1, 2, 3, 255, 256, 257, 300] {
          let rows = copy((x, 1, width, 3));
          for (row, got) in rows.chunks(4 * width as usize).enumerate() {
            let at = 4 * ((row + 1) * SIZE.0 + x as usize);
            let same = got == &whole[at..at + got.len()];
            assert!(same, "{name}, {width} pixels at {x}, row {row}");
          }
        }
      }
    }
  }

  /// Decoded RGB video. The planes are G, B and R.
  #[test]
  fn copy_rect_to_rgb_of_rgb_planes_is_exact() {
    for (name, max) in [("gbrp", 255), ("gbrp10le", 1023), ("gbrp12le", 4095)] {
      let mut frame = Frame::new_video_named(max + 1, 1, name);
      let sample = |plane, x| match plane {
        0 => x,
        1 => max - x,
        _ => x / 2,
      };
      let bytes = if max > 255 { 2 } else { 1 };
      for plane in 0..3 {
        let row = frame.plane_data_mut(plane).unwrap();
        for (x, out) in (0..=max).zip(row.chunks_exact_mut(bytes)) {
          out.copy_from_slice(&sample(plane, x).to_le_bytes()[..bytes]);
        }
      }
      let to_8 = |sample| (f64::from(sample) * 255.0 / f64::from(max)).round() as u8;
      for to_bgr in [false, true] {
        let mut dst = vec![0; 4 * (max as usize + 1)];
        let conversion = ToRgb { to_bgr, ..TO_RGBA };
        let stride = dst.len();
        Scaler::copy_rect_to_rgb(&frame, (0, 0, max + 1, 1), conversion, &mut dst, stride).unwrap();
        for (x, pixel) in (0..=max).zip(dst.chunks(4)) {
          let [g, b, r] = [0, 1, 2].map(|plane| to_8(sample(plane, x)));
          let expected = if to_bgr {
            [b, g, r, 255]
          } else {
            [r, g, b, 255]
          };
          assert_eq!(pixel, expected, "{name}, {x}");
        }
      }
    }
  }

  #[test]
  fn copy_rect_to_rgb_reads_only_the_rect() {
    let time = |frame: &Frame, size: u32| {
      let mut dst = vec![0; 4 * (size * size) as usize];
      let mut copy = || {
        let start = std::time::Instant::now();
        let rect = (0, 0, size, size);
        Scaler::copy_rect_to_rgb(frame, rect, TO_RGBA, &mut dst, 4 * size as usize).unwrap();
        start.elapsed()
      };
      (0..5).map(|_| copy()).min().unwrap()
    };
    for name in ["gbrp", "gbrp10le", "yuv420p"] {
      let frame = Frame::new_video_named(2048, 2048, name);
      let (part, whole) = (time(&frame, 16), time(&frame, 2048));
      assert!(part * 20 < whole, "{name}: {part:?} of {whole:?}");
    }
  }

  #[test]
  fn copy_rect_to_rgb_rejects_out_of_bounds() {
    let frame = white_black_i420();
    let copy = |rect, dst: &mut [u8]| Scaler::copy_rect_to_rgb(&frame, rect, TO_RGBA, dst, 8);
    let mut dst = [0u8; 2 * 4 * 2];
    // x + width runs past the 4-pixel-wide frame
    assert!(copy((3, 0, 2, 2), &mut dst).is_err());
    // the last row needs 8 bytes at offset 8, so 15 bytes is one too few
    assert!(copy((0, 0, 2, 2), &mut dst[..15]).is_err());
    assert!(copy((0, 0, 2, 2), &mut dst).is_ok());
  }
}
