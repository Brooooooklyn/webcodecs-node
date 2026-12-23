//! Safe Rust wrappers for FFmpeg codec operations
//!
//! This module provides RAII wrappers around FFmpeg's C structures,
//! ensuring proper resource cleanup and memory safety.

pub mod audio_buffer;
pub mod avio_context;
pub mod context;
pub mod demuxer;
pub mod encoder;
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
pub use context::{CodecContext, CodecType, DecoderCreationResult};
pub use frame::Frame;
pub use hwdevice::HwDeviceContext;
pub use hwframes::{HwFrameConfig, HwFrameContext, download_hw_frame};
pub use packet::Packet;
pub use resampler::Resampler;
pub use scaler::{ScaleAlgorithm, Scaler};

use crate::ffi::{AVCodecID, AVPixelFormat, AVSampleFormat};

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
}

pub type CodecResult<T> = Result<T, CodecError>;
