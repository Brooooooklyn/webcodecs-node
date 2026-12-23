//! WebMMuxer - WebCodecs-style muxer for WebM containers

use crate::codec::muxer::ContainerFormat;
use crate::webcodecs::buffer_source::BufferSourceCopy;
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunk;
use crate::webcodecs::encoded_video_chunk::EncodedVideoChunk;
use crate::webcodecs::hevc_sample_entry::HevcSampleEntry;
use crate::webcodecs::muxer_base::{
  AudioTrackConfig, EncodedAudioChunkMetadataJs, EncodedVideoChunkMetadataJs, MuxerInner,
  MuxerOptions, SharedMuxer, StreamingMuxerOptions, VideoTrackConfig, lock_muxer, muxer_members,
  with_muxer,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Mutex;

/// WebM muxer options
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct WebMMuxerOptions {
  /// Write from start to end, without duration and index (Cues), as for a
  /// live stream
  pub live: Option<bool>,
  /// Enable streaming output mode
  pub streaming: Option<StreamingMuxerOptions>,
}

/// Video track configuration for WebM muxer
#[napi(object)]
pub struct WebMVideoTrackConfig {
  /// Codec string (e.g., "vp8", "vp09.00.10.08", "av01.0.04M.08")
  pub codec: String,
  /// Video width in pixels
  pub width: u32,
  /// Video height in pixels
  pub height: u32,
  /// Frame rate (frames per second)
  pub framerate: Option<f64>,
  /// Codec-specific description data
  /// Default: that of the decoderConfig that comes with the first chunk
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<BufferSourceCopy>,
  /// Whether the video has alpha channel (VP8 and VP9)
  pub alpha: Option<bool>,
}

/// Audio track configuration for WebM muxer
#[napi(object)]
pub struct WebMAudioTrackConfig {
  /// Codec string (e.g., "opus", "vorbis")
  pub codec: String,
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of audio channels
  pub number_of_channels: u32,
  /// Codec-specific description data
  /// Default: that of the decoderConfig that comes with the first chunk
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<BufferSourceCopy>,
}

impl From<WebMMuxerOptions> for MuxerOptions {
  fn from(options: WebMMuxerOptions) -> Self {
    Self {
      live: options.live.unwrap_or(false),
      streaming: options.streaming,
      ..Self::default()
    }
  }
}

impl From<WebMVideoTrackConfig> for VideoTrackConfig {
  fn from(config: WebMVideoTrackConfig) -> Self {
    Self {
      codec: config.codec,
      width: config.width,
      height: config.height,
      framerate: config.framerate,
      description: config.description,
      alpha: config.alpha.unwrap_or(false),
      hevc_sample_entry: HevcSampleEntry::Auto,
    }
  }
}

impl From<WebMAudioTrackConfig> for AudioTrackConfig {
  fn from(config: WebMAudioTrackConfig) -> Self {
    Self {
      codec: config.codec,
      sample_rate: config.sample_rate,
      number_of_channels: config.number_of_channels,
      description: config.description,
    }
  }
}

/// WebM Muxer for combining encoded video and audio into WebM container
///
/// WebM supports VP8, VP9, AV1 video codecs and Opus, Vorbis audio codecs.
///
/// Usage:
/// ```javascript
/// const muxer = new WebMMuxer();
/// muxer.addVideoTrack({ codec: 'vp09.00.10.08', width: 1920, height: 1080 });
/// muxer.addAudioTrack({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 });
///
/// // Add encoded chunks from VideoEncoder/AudioEncoder
/// encoder.configure({
///   output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata)
/// });
///
/// // Finalize and get WebM data
/// const webmData = muxer.finalize();
/// ```
#[napi]
pub struct WebMMuxer {
  inner: SharedMuxer,
}

muxer_members!(
  WebMMuxer,
  ContainerFormat::WebM,
  WebMMuxerOptions,
  WebMVideoTrackConfig,
  WebMAudioTrackConfig
);
