//! Core FFmpeg type definitions
//!
//! All FFmpeg structs are opaque (zero-sized) to avoid version-specific layout dependencies.
//! Field access is done via the thin C accessor library in accessors.c

use std::marker::PhantomData;
use std::os::raw::c_int;

// ============================================================================
// Rational Number
// ============================================================================

/// Rational number for time bases and frame rates
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AVRational {
  /// Numerator
  pub num: c_int,
  /// Denominator
  pub den: c_int,
}

impl AVRational {
  pub const fn new(num: c_int, den: c_int) -> Self {
    Self { num, den }
  }

  pub fn as_f64(&self) -> f64 {
    if self.den == 0 {
      0.0
    } else {
      self.num as f64 / self.den as f64
    }
  }

  /// Microsecond time base (1/1000000)
  pub const MICROSECONDS: Self = Self {
    num: 1,
    den: 1_000_000,
  };
}

// ============================================================================
// Codec IDs
// ============================================================================

/// Supported codec IDs (video and audio)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AVCodecID {
  None = 0,
  // Video codecs
  Mjpeg = 7, // Motion JPEG
  H264 = 27,
  Png = 61, // PNG image
  Bmp = 78, // BMP image
  Gif = 97, // GIF image
  Vp8 = 139,
  Vp9 = 166,
  Webp = 170, // WebP image
  Hevc = 172, // H.265
  Av1 = 222,
  Jpegxl = 255,
  JpegxlAnim = 269,
  // Audio codecs (starting at 0x10000 = 65536)
  PcmS16le = 65536, // PCM signed 16-bit little-endian
  PcmS16be = 65537, // PCM signed 16-bit big-endian
  PcmU16le = 65538, // PCM unsigned 16-bit little-endian
  PcmU16be = 65539, // PCM unsigned 16-bit big-endian
  PcmS8 = 65540,    // PCM signed 8-bit
  PcmU8 = 65541,    // PCM unsigned 8-bit
  PcmMulaw = 65542, // G.711 mu-law
  PcmAlaw = 65543,  // G.711 A-law
  PcmF32le = 65557, // PCM 32-bit float little-endian
  PcmF32be = 65556, // PCM 32-bit float big-endian
  PcmF64le = 65559, // PCM 64-bit double little-endian
  PcmF64be = 65558, // PCM 64-bit double big-endian
  PcmS32le = 65544, // PCM signed 32-bit little-endian
  PcmS32be = 65545, // PCM signed 32-bit big-endian
  PcmS24le = 65548, // PCM signed 24-bit little-endian
  PcmS24be = 65549, // PCM signed 24-bit big-endian
  Mp2 = 86016,      // MPEG Audio Layer 2
  Mp3 = 86017,      // MPEG Audio Layer 3
  Aac = 86018,      // Advanced Audio Coding
  Ac3 = 86019,      // Dolby AC-3
  Vorbis = 86021,   // Vorbis
  Flac = 86028,     // Free Lossless Audio Codec
  Opus = 86076,     // Opus
  Alac = 86032,     // Apple Lossless
}

impl AVCodecID {
  /// Get the raw FFmpeg codec ID value
  pub fn as_raw(&self) -> c_int {
    *self as c_int
  }

  /// Create from raw FFmpeg codec ID value
  ///
  /// Returns the codec ID if it matches a known value, otherwise None.
  pub fn from_raw(raw: c_int) -> Self {
    match raw {
      0 => Self::None,
      7 => Self::Mjpeg,
      27 => Self::H264,
      61 => Self::Png,
      78 => Self::Bmp,
      97 => Self::Gif,
      139 => Self::Vp8,
      166 => Self::Vp9,
      170 => Self::Webp,
      172 => Self::Hevc,
      222 => Self::Av1,
      255 => Self::Jpegxl,
      269 => Self::JpegxlAnim,
      65536 => Self::PcmS16le,
      65537 => Self::PcmS16be,
      65538 => Self::PcmU16le,
      65539 => Self::PcmU16be,
      65540 => Self::PcmS8,
      65541 => Self::PcmU8,
      65542 => Self::PcmMulaw,
      65543 => Self::PcmAlaw,
      65544 => Self::PcmS32le,
      65545 => Self::PcmS32be,
      65556 => Self::PcmF32be,
      65557 => Self::PcmF32le,
      65558 => Self::PcmF64be,
      65559 => Self::PcmF64le,
      65548 => Self::PcmS24le,
      65549 => Self::PcmS24be,
      86016 => Self::Mp2,
      86017 => Self::Mp3,
      86018 => Self::Aac,
      86019 => Self::Ac3,
      86021 => Self::Vorbis,
      86028 => Self::Flac,
      86032 => Self::Alac,
      86076 => Self::Opus,
      _ => Self::None,
    }
  }
}

// ============================================================================
// Pixel Formats
// ============================================================================

/// Video pixel formats (subset supported by WebCodecs)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AVPixelFormat {
  None = -1,
  // Planar YUV formats (8-bit)
  Yuv420p = 0,   // I420
  Yuv422p = 4,   // I422
  Yuv444p = 5,   // I444
  Yuva420p = 33, // I420A (with alpha)
  Yuva422p = 78, // I422A (with alpha)
  Yuva444p = 79, // I444A (with alpha)
  // Semi-planar formats
  Nv12 = 23,
  Nv21 = 24,
  // RGB formats
  Rgb24 = 2,
  Bgr24 = 3,
  Argb = 25,
  Rgba = 26,
  Abgr = 27,
  Bgra = 28,
  // The same with a padding byte instead of alpha
  Rgb0 = 119,
  Bgr0 = 121,
  // Image decoder formats with no WebCodecs equivalent (PNG 16-bit)
  Gray16be = 29,
  Ya16be = 109,
  Rgb48be = 34,
  Rgba64be = 104,
  // 10-bit YUV formats
  Yuv420p10le = 62, // I420P10
  Yuv422p10le = 64, // I422P10
  Yuv444p10le = 68, // I444P10
  // 12-bit YUV formats
  Yuv420p12le = 123, // I420P12
  Yuv422p12le = 127, // I422P12
  Yuv444p12le = 131, // I444P12
  // 10-bit YUV with alpha formats
  Yuva420p10le = 87, // I420AP10
  Yuva422p10le = 89, // I422AP10
  Yuva444p10le = 91, // I444AP10
  // Full-range ("JPEG") YUV: the same planes as Yuv420p/Yuv422p/Yuv444p
  Yuvj420p = 12,
  Yuvj422p = 13,
  Yuvj444p = 14,
  // Planar RGB (G, B, R planes), as decoded from RGB H.264 / HEVC / VP9 streams
  Gbrp = 71,
  Gbrp10le = 75,
  Gbrp12le = 135,
  // Hardware formats - FFmpeg 9.x (libavutil 61) values
  // Verified against ffmpeg-src/FFmpeg/libavutil/pixfmt.h
  Videotoolbox = 157,
  Cuda = 117,
  Vaapi = 44,
  Qsv = 114,
  D3d11 = 171,
  Dxva2Vld = 51,
  Vulkan = 190,
}

impl AVPixelFormat {
  /// Get the raw FFmpeg pixel format value
  pub fn as_raw(&self) -> c_int {
    *self as c_int
  }

  /// Whether this is a hardware pixel format
  pub fn is_hardware(&self) -> bool {
    matches!(
      self,
      Self::Videotoolbox
        | Self::Cuda
        | Self::Vaapi
        | Self::Qsv
        | Self::D3d11
        | Self::Dxva2Vld
        | Self::Vulkan
    )
  }

  /// Convert from raw FFmpeg pixel format value
  pub fn from_raw(value: c_int) -> Self {
    match value {
      0 => Self::Yuv420p,
      4 => Self::Yuv422p,
      5 => Self::Yuv444p,
      33 => Self::Yuva420p,
      78 => Self::Yuva422p,
      79 => Self::Yuva444p,
      23 => Self::Nv12,
      24 => Self::Nv21,
      2 => Self::Rgb24,
      3 => Self::Bgr24,
      25 => Self::Argb,
      26 => Self::Rgba,
      27 => Self::Abgr,
      28 => Self::Bgra,
      119 => Self::Rgb0,
      121 => Self::Bgr0,
      29 => Self::Gray16be,
      109 => Self::Ya16be,
      34 => Self::Rgb48be,
      104 => Self::Rgba64be,
      62 => Self::Yuv420p10le,
      64 => Self::Yuv422p10le,
      68 => Self::Yuv444p10le,
      123 => Self::Yuv420p12le,
      127 => Self::Yuv422p12le,
      131 => Self::Yuv444p12le,
      87 => Self::Yuva420p10le,
      89 => Self::Yuva422p10le,
      91 => Self::Yuva444p10le,
      12 => Self::Yuvj420p,
      13 => Self::Yuvj422p,
      14 => Self::Yuvj444p,
      71 => Self::Gbrp,
      75 => Self::Gbrp10le,
      135 => Self::Gbrp12le,
      // Hardware formats - FFmpeg 9.x (libavutil 61) values
      // Verified against ffmpeg-src/FFmpeg/libavutil/pixfmt.h
      157 => Self::Videotoolbox,
      117 => Self::Cuda,
      44 => Self::Vaapi,
      114 => Self::Qsv,
      171 => Self::D3d11,
      51 => Self::Dxva2Vld,
      190 => Self::Vulkan,
      _ => Self::None,
    }
  }
}

// ============================================================================
// Audio Sample Formats
// ============================================================================

/// Audio sample formats (matches FFmpeg AVSampleFormat)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AVSampleFormat {
  None = -1,
  /// unsigned 8-bit (interleaved)
  U8 = 0,
  /// signed 16-bit (interleaved)
  S16 = 1,
  /// signed 32-bit (interleaved)
  S32 = 2,
  /// float (interleaved)
  Flt = 3,
  /// double (interleaved)
  Dbl = 4,
  /// unsigned 8-bit (planar)
  U8p = 5,
  /// signed 16-bit (planar)
  S16p = 6,
  /// signed 32-bit (planar)
  S32p = 7,
  /// float (planar) - most common for encoders
  Fltp = 8,
  /// double (planar)
  Dblp = 9,
  /// signed 64-bit (interleaved)
  S64 = 10,
  /// signed 64-bit (planar)
  S64p = 11,
}

impl AVSampleFormat {
  /// Get the raw FFmpeg sample format value
  pub fn as_raw(&self) -> c_int {
    *self as c_int
  }

  /// Check if this format is planar (separate buffers per channel)
  pub fn is_planar(&self) -> bool {
    matches!(
      self,
      Self::U8p | Self::S16p | Self::S32p | Self::Fltp | Self::Dblp | Self::S64p
    )
  }

  /// Get bytes per sample for this format
  pub fn bytes_per_sample(&self) -> usize {
    match self {
      Self::None => 0,
      Self::U8 | Self::U8p => 1,
      Self::S16 | Self::S16p => 2,
      Self::S32 | Self::S32p | Self::Flt | Self::Fltp => 4,
      Self::Dbl | Self::Dblp | Self::S64 | Self::S64p => 8,
    }
  }
}

// ============================================================================
// Hardware Device Types
// ============================================================================

/// Hardware acceleration device types
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AVHWDeviceType {
  Vdpau = 1,
  Cuda = 2,
  Vaapi = 3,
  Dxva2 = 4,
  Qsv = 5,
  Videotoolbox = 6,
  D3d11va = 7,
  Vulkan = 11,
  Amf = 13,
}

impl AVHWDeviceType {
  /// Get the raw FFmpeg hardware device type value
  pub fn as_raw(&self) -> c_int {
    *self as c_int
  }
}

// ============================================================================
// Color Space
// ============================================================================

/// Color space (matrix coefficients)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AVColorSpace {
  Rgb = 0,
  Bt709 = 1,
  #[default]
  Unspecified = 2,
  Fcc = 4,
  Bt470bg = 5,
  Smpte170m = 6,
  Smpte240m = 7,
  Ycgco = 8,
  Bt2020Ncl = 9,
  Bt2020Cl = 10,
}

impl AVColorSpace {
  /// Of an ITU-T H.273 code. One without a name here counts as unspecified.
  pub fn from_code(code: i32) -> Self {
    match code {
      0 => Self::Rgb,
      1 => Self::Bt709,
      4 => Self::Fcc,
      5 => Self::Bt470bg,
      6 => Self::Smpte170m,
      7 => Self::Smpte240m,
      8 => Self::Ycgco,
      9 => Self::Bt2020Ncl,
      10 => Self::Bt2020Cl,
      _ => Self::Unspecified,
    }
  }
}

/// Color primaries
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AVColorPrimaries {
  Bt709 = 1,
  #[default]
  Unspecified = 2,
  Bt470m = 4,
  Bt470bg = 5,
  Smpte170m = 6,
  Smpte240m = 7,
  Film = 8,
  Bt2020 = 9,
  Smpte428 = 10,
  Smpte431 = 11,
  Smpte432 = 12,
  JedecP22 = 22,
}

impl AVColorPrimaries {
  /// Of an ITU-T H.273 code. One without a name here counts as unspecified.
  pub fn from_code(code: i32) -> Self {
    match code {
      1 => Self::Bt709,
      4 => Self::Bt470m,
      5 => Self::Bt470bg,
      6 => Self::Smpte170m,
      7 => Self::Smpte240m,
      8 => Self::Film,
      9 => Self::Bt2020,
      10 => Self::Smpte428,
      11 => Self::Smpte431,
      12 => Self::Smpte432,
      22 => Self::JedecP22,
      _ => Self::Unspecified,
    }
  }
}

/// Color transfer characteristics
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AVColorTransferCharacteristic {
  Bt709 = 1,
  #[default]
  Unspecified = 2,
  Gamma22 = 4,
  Gamma28 = 5,
  Smpte170m = 6,
  Smpte240m = 7,
  Linear = 8,
  Log = 9,
  LogSqrt = 10,
  Iec61966_2_4 = 11,
  Bt1361Ecg = 12,
  Iec61966_2_1 = 13, // sRGB
  Bt2020_10 = 14,
  Bt2020_12 = 15,
  Smpte2084 = 16, // PQ/HDR10
  Smpte428 = 17,
  AribStdB67 = 18, // HLG
}

impl AVColorTransferCharacteristic {
  /// Of an ITU-T H.273 code. One without a name here counts as unspecified.
  pub fn from_code(code: i32) -> Self {
    match code {
      1 => Self::Bt709,
      4 => Self::Gamma22,
      5 => Self::Gamma28,
      6 => Self::Smpte170m,
      7 => Self::Smpte240m,
      8 => Self::Linear,
      9 => Self::Log,
      10 => Self::LogSqrt,
      11 => Self::Iec61966_2_4,
      12 => Self::Bt1361Ecg,
      13 => Self::Iec61966_2_1,
      14 => Self::Bt2020_10,
      15 => Self::Bt2020_12,
      16 => Self::Smpte2084,
      17 => Self::Smpte428,
      18 => Self::AribStdB67,
      _ => Self::Unspecified,
    }
  }
}

/// Color range
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AVColorRange {
  #[default]
  Unspecified = 0,
  Mpeg = 1, // Limited range (16-235 for Y, 16-240 for UV)
  Jpeg = 2, // Full range (0-255)
}

// ============================================================================
// Opaque FFmpeg Types
// ============================================================================

/// Opaque AVCodec structure (codec implementation descriptor)
#[repr(C)]
pub struct AVCodec {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque AVCodecContext structure (encoder/decoder instance)
#[repr(C)]
pub struct AVCodecContext {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque AVFrame structure (uncompressed video/audio data)
#[repr(C)]
pub struct AVFrame {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque AVPacket structure (compressed data)
#[repr(C)]
pub struct AVPacket {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque AVBufferRef structure (reference-counted buffer)
#[repr(C)]
pub struct AVBufferRef {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque SwsContext structure (software scaler context)
#[repr(C)]
pub struct SwsContext {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// Opaque SwrContext structure (software resampler context for audio)
#[repr(C)]
pub struct SwrContext {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

/// AVChannelLayout structure (audio channel layout - FFmpeg 5.1+)
///
/// This is NOT opaque - FFmpeg documents that sizeof(AVChannelLayout) is part
/// of the public ABI and may be allocated on stack. The struct is 24 bytes:
/// - order: 4 bytes (enum AVChannelOrder)
/// - nb_channels: 4 bytes (int)
/// - u: 8 bytes (union of u64 mask or pointer to AVChannelCustom)
/// - opaque: 8 bytes (void*)
#[repr(C, align(8))]
pub struct AVChannelLayout {
  _data: [u8; 24],
}

/// Opaque AVDictionary structure (key-value options)
#[repr(C)]
pub struct AVDictionary {
  _opaque: [u8; 0],
  _marker: PhantomData<(*mut u8, std::marker::PhantomPinned)>,
}

// ============================================================================
// Constants
// ============================================================================

/// No timestamp value
pub const AV_NOPTS_VALUE: i64 = 0x8000000000000000u64 as i64;

/// Packet flags
pub mod pkt_flag {
  use std::os::raw::c_int;

  pub const KEY: c_int = 0x0001;
}

/// Packet side data types
/// These are used for attaching additional data to AVPacket
pub mod pkt_side_data_type {
  use std::os::raw::c_int;

  /// The AV_PKT_DATA_NEW_EXTRADATA is used to notify the codec or the format
  /// that the extradata buffer was changed and the receiving side should
  /// act upon it appropriately. The new extradata is embedded in the side
  /// data buffer and should be immediately used for processing the current
  /// frame or packet.
  pub const AV_PKT_DATA_NEW_EXTRADATA: c_int = 1;

  /// How many samples to drop from the start (u32le) and the end (u32le) of a decoded audio
  /// packet, and why (two bytes)
  pub const AV_PKT_DATA_SKIP_SAMPLES: c_int = 11;

  /// Key/value strings, each NUL-terminated ("key\0value\0")
  pub const AV_PKT_DATA_STRINGS_METADATA: c_int = 13;

  /// This side data contains Matroska BlockAdditional data. It is used to
  /// store additional data needed for proper playback of VP9 alpha encoded
  /// videos. The data is a raw byte buffer.
  ///
  /// For VP9 alpha, this contains the encoded alpha channel data that must
  /// be written to WebM/MKV BlockAdditions element.
  /// Format: 8-byte BlockAddId (big-endian) followed by the actual alpha data.
  pub const AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL: c_int = 15;
}

#[cfg(test)]
mod tests {
  use super::AVPixelFormat;

  #[test]
  fn pixel_format_values_match_the_linked_ffmpeg() {
    use AVPixelFormat as F;
    let formats = [
      (F::Yuv420p, "yuv420p"),
      (F::Yuv422p, "yuv422p"),
      (F::Yuv444p, "yuv444p"),
      (F::Yuva420p, "yuva420p"),
      (F::Yuva422p, "yuva422p"),
      (F::Yuva444p, "yuva444p"),
      (F::Nv12, "nv12"),
      (F::Nv21, "nv21"),
      (F::Rgb24, "rgb24"),
      (F::Bgr24, "bgr24"),
      (F::Argb, "argb"),
      (F::Rgba, "rgba"),
      (F::Abgr, "abgr"),
      (F::Bgra, "bgra"),
      (F::Yuv420p10le, "yuv420p10le"),
      (F::Yuv422p10le, "yuv422p10le"),
      (F::Yuv444p10le, "yuv444p10le"),
      (F::Yuv420p12le, "yuv420p12le"),
      (F::Yuv422p12le, "yuv422p12le"),
      (F::Yuv444p12le, "yuv444p12le"),
      (F::Yuva420p10le, "yuva420p10le"),
      (F::Yuva422p10le, "yuva422p10le"),
      (F::Yuva444p10le, "yuva444p10le"),
      (F::Yuvj420p, "yuvj420p"),
      (F::Yuvj422p, "yuvj422p"),
      (F::Yuvj444p, "yuvj444p"),
      (F::Gbrp, "gbrp"),
      (F::Gbrp10le, "gbrp10le"),
      (F::Gbrp12le, "gbrp12le"),
      (F::Rgb0, "rgb0"),
      (F::Bgr0, "bgr0"),
      (F::Gray16be, "gray16be"),
      (F::Ya16be, "ya16be"),
      (F::Rgb48be, "rgb48be"),
      (F::Rgba64be, "rgba64be"),
      (F::Videotoolbox, "videotoolbox_vld"),
      (F::Cuda, "cuda"),
      (F::Vaapi, "vaapi"),
      (F::Qsv, "qsv"),
      (F::D3d11, "d3d11"),
      (F::Dxva2Vld, "dxva2_vld"),
      (F::Vulkan, "vulkan"),
    ];
    for (format, name) in formats {
      let raw = crate::ffi::avutil::pix_fmt_named(name);
      assert_eq!(raw, format.as_raw(), "{name}");
      assert_eq!(AVPixelFormat::from_raw(raw), format, "{name}");
    }
  }
}
