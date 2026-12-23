//! Safe Rust wrappers for FFmpeg codec operations
//!
//! This module provides RAII wrappers around FFmpeg's C structures,
//! ensuring proper resource cleanup and memory safety.

pub mod audio;
pub mod audio_buffer;
pub mod avio_context;
pub mod context;
pub mod decode_order;
pub mod demuxer;
pub mod encoder;
pub mod frame;
pub mod hwdevice;
pub mod hwframes;
pub mod io_buffer;
pub mod jpeg;
pub mod muxer;
pub mod packet;
pub mod resampler;
pub mod scaler;

pub use audio_buffer::AudioSampleBuffer;
pub use context::{CodecContext, CodecType};
pub use frame::Frame;
pub use hwdevice::HwDeviceContext;
pub use hwframes::{HwFrameConfig, HwFrameContext, download_hw_frame};
pub use packet::Packet;
pub use scaler::{ScaleAlgorithm, Scaler};

use crate::ffi::{AVCodecID, AVPixelFormat};

/// Takes what a codec gives, one by one as it comes out
pub trait Sink<T> {
  fn push(&mut self, item: T);
}

impl<T> Sink<T> for Vec<T> {
  fn push(&mut self, item: T) {
    self.push(item);
  }
}

impl<T, F: FnMut(T)> Sink<T> for F {
  fn push(&mut self, item: T) {
    self(item);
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

/// Codec error type
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
  #[error("{0}")]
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

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::{FFmpegError, error::AVERROR_INVALIDDATA};

  #[test]
  fn an_ffmpeg_error_says_so_once() {
    let error = CodecError::from(FFmpegError::from_code(AVERROR_INVALIDDATA));
    assert_eq!(
      error.to_string(),
      "FFmpeg error -1094995529: Invalid data found when processing input"
    );
  }
}
