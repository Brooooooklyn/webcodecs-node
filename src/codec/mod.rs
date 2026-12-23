//! Safe Rust wrappers for FFmpeg codec operations
//!
//! This module provides RAII wrappers around FFmpeg's C structures,
//! ensuring proper resource cleanup and memory safety.

pub mod audio_buffer;
pub mod avio_context;
pub mod context;
pub mod demuxer;
pub mod frame;
pub mod hwdevice;
pub mod hwframes;
pub mod io_buffer;
pub mod jpeg;
pub mod mp4_faststart;
pub mod muxer;
pub mod packet;
pub mod resampler;
pub mod scaler;

pub use audio_buffer::AudioSampleBuffer;
pub use context::{CodecContext, CodecType, DecoderCreationResult, EncoderCreationResult};
pub use frame::Frame;
pub use hwdevice::HwDeviceContext;
pub use hwframes::{HwFrameConfig, HwFrameContext, download_hw_frame};
pub use packet::Packet;
pub use resampler::Resampler;
pub use scaler::{ScaleAlgorithm, Scaler};

use crate::ffi::{AVCodecID, AVPixelFormat, AVSampleFormat};

/// Bitrate mode for video encoding
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitrateMode {
  /// Constant Bitrate - maintains target bitrate
  #[default]
  Constant,
  /// Variable Bitrate - allows bitrate to fluctuate for better quality
  Variable,
  /// Quantizer mode - uses CRF/CQ for quality-based encoding
  Quantizer,
}

/// Encoder configuration
#[derive(Debug, Clone)]
pub struct EncoderConfig {
  /// Video width in pixels
  pub width: u32,
  /// Video height in pixels
  pub height: u32,
  /// Pixel format
  pub pixel_format: AVPixelFormat,
  /// Target bitrate in bits per second (0 for CRF mode)
  pub bitrate: u64,
  /// Frames per second (numerator)
  pub framerate_num: u32,
  /// Frames per second (denominator)
  pub framerate_den: u32,
  /// Group of pictures size (keyframe interval).
  /// - Some(value): Use the specified GOP size
  /// - None: Let the encoder use its own default (passes -1 to FFmpeg)
  ///
  /// Note: FFmpeg's default is 12, but when None is passed, we use -1 which
  /// allows encoders like libx264 (default 250) and libx265 (default 250)
  /// to use their optimized defaults.
  pub gop_size: Option<u32>,
  /// Maximum B-frames between non-B frames.
  /// - Some(value): Use the specified max B-frames
  /// - None: Let the encoder use its own default (passes -1 to FFmpeg)
  ///
  /// Note: FFmpeg's default is 0, but when None is passed, we use -1 which
  /// allows encoders like libx264 (default 3) and libx265 (default 4)
  /// to use their optimized defaults.
  pub max_b_frames: Option<u32>,
  /// Number of threads (0 for auto)
  pub thread_count: u32,
  /// Codec profile (codec-specific)
  pub profile: Option<i32>,
  /// Codec level (codec-specific)
  pub level: Option<i32>,
  /// Bitrate mode (constant, variable, or quantizer)
  pub bitrate_mode: BitrateMode,
  /// Maximum bitrate for VBR mode (bits per second)
  pub rc_max_rate: Option<u64>,
  /// Rate control buffer size in bits
  pub rc_buffer_size: Option<u32>,
  /// CRF/CQ value for quantizer mode (0-51 for x264/x265, 0-255 for VP9/AV1)
  pub crf: Option<u32>,
}

impl Default for EncoderConfig {
  fn default() -> Self {
    Self {
      width: 1920,
      height: 1080,
      pixel_format: AVPixelFormat::Yuv420p,
      bitrate: 5_000_000, // 5 Mbps
      framerate_num: 30,
      framerate_den: 1,
      gop_size: None,     // Use encoder's default (e.g., 250 for x264/x265)
      max_b_frames: None, // Use encoder's default (e.g., 3 for x264, 4 for x265)
      thread_count: 0,    // Auto
      profile: None,
      level: None,
      bitrate_mode: BitrateMode::default(),
      rc_max_rate: None,
      rc_buffer_size: None,
      crf: None,
    }
  }
}

/// Decoder configuration
#[derive(Debug, Clone)]
pub struct DecoderConfig {
  /// Codec ID
  pub codec_id: AVCodecID,
  /// Number of threads (0 for auto)
  pub thread_count: u32,
  /// Extra data (codec-specific, e.g., SPS/PPS for H.264)
  pub extradata: Option<Vec<u8>>,
  /// Enable low-latency mode (for optimizeForLatency in WebCodecs)
  /// When true, decoder outputs frames immediately without buffering
  pub low_latency: bool,
  /// Video coded width (for hardware decoding - may be required for some platforms)
  pub width: Option<u32>,
  /// Video coded height (for hardware decoding - may be required for some platforms)
  pub height: Option<u32>,
}

impl Default for DecoderConfig {
  fn default() -> Self {
    Self {
      codec_id: AVCodecID::H264,
      thread_count: 0,
      extradata: None,
      low_latency: false,
      width: None,
      height: None,
    }
  }
}

/// Audio encoder configuration
#[derive(Debug, Clone)]
pub struct AudioEncoderConfig {
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of channels
  pub channels: u32,
  /// Sample format
  pub sample_format: AVSampleFormat,
  /// Target bitrate in bits per second (0 for default)
  pub bitrate: u64,
  /// Number of threads (0 for auto)
  pub thread_count: u32,
}

impl Default for AudioEncoderConfig {
  fn default() -> Self {
    Self {
      sample_rate: 48000,
      channels: 2,
      sample_format: AVSampleFormat::Fltp,
      bitrate: 128_000, // 128 kbps
      thread_count: 0,
    }
  }
}

/// Audio decoder configuration
#[derive(Debug, Clone)]
pub struct AudioDecoderConfig {
  /// Codec ID
  pub codec_id: AVCodecID,
  /// Sample rate (may be 0 if unknown)
  pub sample_rate: u32,
  /// Number of channels (may be 0 if unknown)
  pub channels: u32,
  /// Number of threads (0 for auto)
  pub thread_count: u32,
  /// Extra data (codec-specific)
  pub extradata: Option<Vec<u8>>,
}

impl Default for AudioDecoderConfig {
  fn default() -> Self {
    Self {
      codec_id: AVCodecID::Aac,
      sample_rate: 0,
      channels: 0,
      thread_count: 0,
      extradata: None,
    }
  }
}

/// Codec error type
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
  #[error("FFmpeg error: {0}")]
  Ffmpeg(#[from] crate::ffi::FFmpegError),

  #[error("Codec not found: {0}")]
  CodecNotFound(String),

  #[error("Encoder not found for codec: {0:?}")]
  EncoderNotFound(AVCodecID),

  #[error("Decoder not found for codec: {0:?}")]
  DecoderNotFound(AVCodecID),

  #[error("Failed to allocate {0}")]
  AllocationFailed(&'static str),

  #[error("Invalid configuration: {0}")]
  InvalidConfig(String),

  #[error("Codec not configured")]
  NotConfigured,

  #[error("Invalid state: {0}")]
  InvalidState(String),

  #[error("Unsupported pixel format: {0:?}")]
  UnsupportedPixelFormat(AVPixelFormat),

  #[error("Hardware acceleration error: {0}")]
  HardwareError(String),

  /// A container that cannot be read or written, in words for the user
  #[error("{0}")]
  Container(String),
}

pub type CodecResult<T> = Result<T, CodecError>;
