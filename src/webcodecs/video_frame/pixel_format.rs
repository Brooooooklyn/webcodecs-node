//! VideoPixelFormat, and how its planes are made.

use napi_derive::napi;

use crate::codec::Frame;
use crate::ffi::AVPixelFormat;

/// Video pixel format (WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::upper_case_acronyms, reason = "the names of the specification")]
pub enum VideoPixelFormat {
  // 8-bit YUV formats
  /// Planar YUV 4:2:0, 12bpp, (1 Cr & Cb sample per 2x2 Y samples)
  I420,
  /// Planar YUV 4:2:0, 12bpp, with alpha plane
  I420A,
  /// Planar YUV 4:2:2, 16bpp
  I422,
  /// Planar YUV 4:2:2, 16bpp, with alpha plane
  I422A,
  /// Planar YUV 4:4:4, 24bpp
  I444,
  /// Planar YUV 4:4:4, 24bpp, with alpha plane
  I444A,

  // 10-bit YUV formats
  /// Planar YUV 4:2:0, 10-bit
  I420P10,
  /// Planar YUV 4:2:0, 10-bit, with alpha plane
  I420AP10,
  /// Planar YUV 4:2:2, 10-bit
  I422P10,
  /// Planar YUV 4:2:2, 10-bit, with alpha plane
  I422AP10,
  /// Planar YUV 4:4:4, 10-bit
  I444P10,
  /// Planar YUV 4:4:4, 10-bit, with alpha plane
  I444AP10,

  // 12-bit YUV formats
  /// Planar YUV 4:2:0, 12-bit
  I420P12,
  /// Planar YUV 4:2:2, 12-bit
  I422P12,
  /// Planar YUV 4:4:4, 12-bit
  I444P12,

  // Semi-planar formats
  /// Semi-planar YUV 4:2:0, 12bpp (Y plane + interleaved UV)
  NV12,
  /// Semi-planar YUV 4:2:0, 12bpp (Y plane + interleaved VU) - per W3C WebCodecs spec
  NV21,

  // RGB formats
  /// RGBA 32bpp
  RGBA,
  /// RGBX 32bpp (alpha ignored)
  RGBX,
  /// BGRA 32bpp
  BGRA,
  /// BGRX 32bpp (alpha ignored)
  BGRX,
}

impl VideoPixelFormat {
  /// The WebCodecs format with exactly the memory layout of an FFmpeg pixel format.
  /// Formats without one (rgb24, argb, pal8, gray, ...) return None; decoders convert
  /// those frames (see `decoded_frame`).
  pub(crate) fn from_av_format(format: AVPixelFormat) -> Option<Self> {
    match format {
      // 8-bit formats
      AVPixelFormat::Yuv420p => Some(VideoPixelFormat::I420),
      AVPixelFormat::Yuva420p => Some(VideoPixelFormat::I420A),
      AVPixelFormat::Yuv422p => Some(VideoPixelFormat::I422),
      AVPixelFormat::Yuva422p => Some(VideoPixelFormat::I422A),
      AVPixelFormat::Yuv444p => Some(VideoPixelFormat::I444),
      AVPixelFormat::Yuva444p => Some(VideoPixelFormat::I444A),
      AVPixelFormat::Nv12 => Some(VideoPixelFormat::NV12),
      AVPixelFormat::Nv21 => Some(VideoPixelFormat::NV21),
      AVPixelFormat::Rgba => Some(VideoPixelFormat::RGBA),
      AVPixelFormat::Bgra => Some(VideoPixelFormat::BGRA),
      // 10-bit formats
      AVPixelFormat::Yuv420p10le => Some(VideoPixelFormat::I420P10),
      AVPixelFormat::Yuv422p10le => Some(VideoPixelFormat::I422P10),
      AVPixelFormat::Yuv444p10le => Some(VideoPixelFormat::I444P10),
      AVPixelFormat::Yuva420p10le => Some(VideoPixelFormat::I420AP10),
      AVPixelFormat::Yuva422p10le => Some(VideoPixelFormat::I422AP10),
      AVPixelFormat::Yuva444p10le => Some(VideoPixelFormat::I444AP10),
      // 12-bit formats
      AVPixelFormat::Yuv420p12le => Some(VideoPixelFormat::I420P12),
      AVPixelFormat::Yuv422p12le => Some(VideoPixelFormat::I422P12),
      AVPixelFormat::Yuv444p12le => Some(VideoPixelFormat::I444P12),
      _ => None,
    }
  }

  /// Convert to FFmpeg pixel format
  pub(crate) fn to_av_format(self) -> AVPixelFormat {
    match self {
      // 8-bit formats
      VideoPixelFormat::I420 => AVPixelFormat::Yuv420p,
      VideoPixelFormat::I420A => AVPixelFormat::Yuva420p,
      VideoPixelFormat::I422 => AVPixelFormat::Yuv422p,
      VideoPixelFormat::I422A => AVPixelFormat::Yuva422p,
      VideoPixelFormat::I444 => AVPixelFormat::Yuv444p,
      VideoPixelFormat::I444A => AVPixelFormat::Yuva444p,
      VideoPixelFormat::NV12 => AVPixelFormat::Nv12,
      VideoPixelFormat::NV21 => AVPixelFormat::Nv21,
      VideoPixelFormat::RGBA => AVPixelFormat::Rgba,
      VideoPixelFormat::RGBX => AVPixelFormat::Rgba, // Treat as RGBA
      VideoPixelFormat::BGRA => AVPixelFormat::Bgra,
      VideoPixelFormat::BGRX => AVPixelFormat::Bgra, // Treat as BGRA
      // 10-bit formats
      VideoPixelFormat::I420P10 => AVPixelFormat::Yuv420p10le,
      VideoPixelFormat::I420AP10 => AVPixelFormat::Yuva420p10le,
      VideoPixelFormat::I422P10 => AVPixelFormat::Yuv422p10le,
      VideoPixelFormat::I422AP10 => AVPixelFormat::Yuva422p10le,
      VideoPixelFormat::I444P10 => AVPixelFormat::Yuv444p10le,
      VideoPixelFormat::I444AP10 => AVPixelFormat::Yuva444p10le,
      // 12-bit formats
      VideoPixelFormat::I420P12 => AVPixelFormat::Yuv420p12le,
      VideoPixelFormat::I422P12 => AVPixelFormat::Yuv422p12le,
      VideoPixelFormat::I444P12 => AVPixelFormat::Yuv444p12le,
    }
  }

  /// Get bytes per sample for this format (1 for 8-bit, 2 for 10/12-bit)
  pub(crate) fn bytes_per_sample(&self) -> usize {
    match self {
      // 8-bit formats
      VideoPixelFormat::I420
      | VideoPixelFormat::I420A
      | VideoPixelFormat::I422
      | VideoPixelFormat::I422A
      | VideoPixelFormat::I444
      | VideoPixelFormat::I444A
      | VideoPixelFormat::NV12
      | VideoPixelFormat::NV21 => 1,
      // 10/12-bit formats use 2 bytes per sample
      VideoPixelFormat::I420P10
      | VideoPixelFormat::I420AP10
      | VideoPixelFormat::I422P10
      | VideoPixelFormat::I422AP10
      | VideoPixelFormat::I444P10
      | VideoPixelFormat::I444AP10
      | VideoPixelFormat::I420P12
      | VideoPixelFormat::I422P12
      | VideoPixelFormat::I444P12 => 2,
      // RGBA formats: 4 bytes per pixel
      VideoPixelFormat::RGBA
      | VideoPixelFormat::RGBX
      | VideoPixelFormat::BGRA
      | VideoPixelFormat::BGRX => 4,
    }
  }

  /// Returns true if this format has an alpha channel
  pub(crate) fn has_alpha(&self) -> bool {
    matches!(
      self,
      VideoPixelFormat::I420A
        | VideoPixelFormat::I422A
        | VideoPixelFormat::I444A
        | VideoPixelFormat::I420AP10
        | VideoPixelFormat::I422AP10
        | VideoPixelFormat::I444AP10
        | VideoPixelFormat::RGBA
        | VideoPixelFormat::BGRA
    )
  }

  /// Returns the equivalent format without alpha, or self if no alpha
  pub(crate) fn without_alpha(&self) -> Self {
    match self {
      VideoPixelFormat::I420A => VideoPixelFormat::I420,
      VideoPixelFormat::I422A => VideoPixelFormat::I422,
      VideoPixelFormat::I444A => VideoPixelFormat::I444,
      VideoPixelFormat::I420AP10 => VideoPixelFormat::I420P10,
      VideoPixelFormat::I422AP10 => VideoPixelFormat::I422P10,
      VideoPixelFormat::I444AP10 => VideoPixelFormat::I444P10,
      VideoPixelFormat::RGBA => VideoPixelFormat::RGBX,
      VideoPixelFormat::BGRA => VideoPixelFormat::BGRX,
      other => *other,
    }
  }

  /// Returns true for the packed RGB formats (RGBA, RGBX, BGRA, BGRX)
  pub(crate) fn is_rgb(&self) -> bool {
    matches!(
      self,
      VideoPixelFormat::RGBA
        | VideoPixelFormat::RGBX
        | VideoPixelFormat::BGRA
        | VideoPixelFormat::BGRX
    )
  }

  /// Check if conversion from self to target format is supported
  ///
  /// Per WPT videoFrame-copyTo-rgb.any.js:
  /// - YUV → RGB: supported (I420, I422, I444, NV12 → RGBA, RGBX, BGRA, BGRX)
  /// - RGB → RGB: supported (between RGBA, RGBX, BGRA, BGRX)
  /// - RGB → YUV: NOT supported (throws NotSupportedError)
  ///
  /// The same format passes here (allocationSize takes it), but copyTo rejects an explicit
  /// non-RGB format, as Chrome does.
  pub(crate) fn can_convert_to(&self, target: VideoPixelFormat) -> bool {
    *self == target || target.is_rgb()
  }
}

/// Get (horizontal_factor, vertical_factor) sub-sampling for chroma planes
/// Per W3C spec - used for Verify Rect Offset Alignment algorithm
pub(super) fn get_subsampling_factors(format: VideoPixelFormat) -> (u32, u32) {
  match format {
    // 4:2:0 formats - 2x2 subsampling
    VideoPixelFormat::I420
    | VideoPixelFormat::I420A
    | VideoPixelFormat::I420P10
    | VideoPixelFormat::I420AP10
    | VideoPixelFormat::I420P12
    | VideoPixelFormat::NV12
    | VideoPixelFormat::NV21 => (2, 2),

    // 4:2:2 formats - 2x1 subsampling (horizontal only)
    VideoPixelFormat::I422
    | VideoPixelFormat::I422A
    | VideoPixelFormat::I422P10
    | VideoPixelFormat::I422AP10
    | VideoPixelFormat::I422P12 => (2, 1),

    // 4:4:4 formats and RGB - no subsampling
    VideoPixelFormat::I444
    | VideoPixelFormat::I444A
    | VideoPixelFormat::I444P10
    | VideoPixelFormat::I444AP10
    | VideoPixelFormat::I444P12
    | VideoPixelFormat::RGBA
    | VideoPixelFormat::RGBX
    | VideoPixelFormat::BGRA
    | VideoPixelFormat::BGRX => (1, 1),
  }
}

/// (sample width, sample height, bytes per element) of one plane, like Chromium's
/// VideoFrame::SampleSize and BytesPerElement. A plane of a w x h frame has
/// ceil(w / sample width) columns and ceil(h / sample height) rows.
pub(super) fn plane_sample(format: VideoPixelFormat, plane: u32) -> (u32, u32, u32) {
  let bps = format.bytes_per_sample() as u32;
  match (format, plane) {
    // Y, alpha and packed RGB planes are not subsampled
    (_, 0 | 3) => (1, 1, bps),
    // NV12/NV21 interleaved chroma: one element is a U/V pair
    (VideoPixelFormat::NV12 | VideoPixelFormat::NV21, _) => (2, 2, 2),
    _ => {
      let (h_factor, v_factor) = get_subsampling_factors(format);
      (h_factor, v_factor, bps)
    }
  }
}

/// Whether `format` describes the memory of `frame`. Decoded RGB video is I444 over
/// FFmpeg's G, B, R planes, which have the same geometry as Y, U, V.
pub(super) fn format_describes_frame(format: VideoPixelFormat, frame: &Frame) -> bool {
  let av = frame.format();
  av == format.to_av_format()
    || matches!(
      (format, av),
      (VideoPixelFormat::I444, AVPixelFormat::Gbrp)
        | (VideoPixelFormat::I444P10, AVPixelFormat::Gbrp10le)
        | (VideoPixelFormat::I444P12, AVPixelFormat::Gbrp12le)
    )
}
