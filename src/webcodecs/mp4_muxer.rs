//! Mp4Muxer - WebCodecs-style muxer for MP4 containers

use crate::codec::muxer::ContainerFormat;
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunk;
use crate::webcodecs::encoded_video_chunk::EncodedVideoChunk;
use crate::webcodecs::error::type_error;
use crate::webcodecs::hevc_sample_entry::HevcSampleEntry;
use crate::webcodecs::muxer_base::{
  MuxerInner, SharedMuxer, lock_muxer, muxer_members, with_muxer,
};
use crate::webcodecs::muxer_config::{
  AudioTrackConfig, EncodedAudioChunkMetadataJs, EncodedVideoChunkMetadataJs, MuxerOptions,
  StreamingMuxerOptions, VideoTrackConfig, description, muxer_dictionary,
};
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, Instance, boolean, dictionary_arguments, double,
  enforced_unsigned_long, string,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Mutex;

/// MP4 muxer options
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct Mp4MuxerOptions {
  /// Move moov atom to beginning for better streaming (default: false)
  /// Note: Not compatible with streaming output mode
  pub fast_start: Option<bool>,
  /// Write the media data in fragments. One ends before each key frame, and
  /// in streaming output mode also after about a second.
  /// Required for streaming output mode
  pub fragmented: Option<bool>,
  /// Enable streaming output mode
  pub streaming: Option<StreamingMuxerOptions>,
}

/// HEVC sample-entry override for the MP4 muxer
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HevcSampleEntryJs {
  /// Force the 'hvc1' sample entry; requires a qualifying hvcC description
  #[napi(value = "hvc1")]
  Hvc1,
  /// Force the 'hev1' sample entry; permits in-band parameter sets
  #[napi(value = "hev1")]
  Hev1,
}

/// Video track configuration for MP4 muxer
#[napi(object, object_from_js = false)]
pub struct Mp4VideoTrackConfig {
  /// Codec string (e.g., "avc1.42001E", "hev1.1.6.L93.B0", "av01.0.04M.08")
  pub codec: String,
  /// Video width in pixels
  pub width: u32,
  /// Video height in pixels
  pub height: u32,
  /// Frame rate (frames per second). All frames of a constant rate are then
  /// equally long. Without it, timestamps come out 6 microseconds off at most,
  /// and the longest time between two frames is 6 hours. With 0 they are exact
  /// to the microsecond, and it is 35 minutes.
  pub framerate: Option<f64>,
  /// Codec-specific description data (avcC/hvcC/av1C from encoder metadata)
  /// Default: that of the decoderConfig that comes with the first chunk
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<Vec<u8>>,
  /// HEVC sample-entry override. Default picks "hvc1" when the hvcC
  /// description is well-formed, single-layer, and complete; "hev1" permits
  /// in-band parameter sets (e.g. remuxing hev1 streams with parameter-set
  /// updates); "hvc1" forces the tag and requires a qualifying description.
  pub sample_entry: Option<HevcSampleEntryJs>,
}

/// Audio track configuration for MP4 muxer
#[napi(object, object_from_js = false)]
pub struct Mp4AudioTrackConfig {
  /// Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus")
  pub codec: String,
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of audio channels
  pub number_of_channels: u32,
  /// Codec-specific description data (esds for AAC, etc.)
  /// Default: that of the decoderConfig that comes with the first chunk
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<Vec<u8>>,
}

muxer_dictionary!(Mp4MuxerOptions as "Mp4MuxerOptions" {
  "fastStart" => fast_start: optional boolean,
  "fragmented" => fragmented: optional boolean,
  "streaming" => streaming: optional StreamingMuxerOptions::convert,
});

muxer_dictionary!(Mp4VideoTrackConfig as "Mp4VideoTrackConfig" {
  "codec" => codec: required string,
  "description" => description: optional description,
  "framerate" => framerate: optional double,
  "height" => height: required enforced_unsigned_long,
  "sampleEntry" => sample_entry: optional sample_entry,
  "width" => width: required enforced_unsigned_long,
});

fn sample_entry(value: Unknown) -> Result<HevcSampleEntryJs> {
  match string(value)?.as_str() {
    "hev1" => Ok(HevcSampleEntryJs::Hev1),
    "hvc1" => Ok(HevcSampleEntryJs::Hvc1),
    other => Err(type_error(&format!(
      "The provided value '{other}' is neither 'hev1' nor 'hvc1'."
    ))),
  }
}

muxer_dictionary!(Mp4AudioTrackConfig as "Mp4AudioTrackConfig" {
  "codec" => codec: required string,
  "description" => description: optional description,
  "numberOfChannels" => number_of_channels: required enforced_unsigned_long,
  "sampleRate" => sample_rate: required enforced_unsigned_long,
});

impl From<Mp4MuxerOptions> for MuxerOptions {
  fn from(options: Mp4MuxerOptions) -> Self {
    Self {
      fast_start: options.fast_start.unwrap_or(false),
      fragmented: options.fragmented.unwrap_or(false),
      live: false,
      streaming: options.streaming,
    }
  }
}

impl From<Mp4VideoTrackConfig> for VideoTrackConfig {
  fn from(config: Mp4VideoTrackConfig) -> Self {
    Self {
      codec: config.codec,
      width: config.width,
      height: config.height,
      framerate: config.framerate,
      description: config.description,
      alpha: false,
      hevc_sample_entry: match config.sample_entry {
        None => HevcSampleEntry::Auto,
        Some(HevcSampleEntryJs::Hev1) => HevcSampleEntry::Hev1,
        Some(HevcSampleEntryJs::Hvc1) => HevcSampleEntry::Hvc1,
      },
    }
  }
}

impl From<Mp4AudioTrackConfig> for AudioTrackConfig {
  fn from(config: Mp4AudioTrackConfig) -> Self {
    Self {
      codec: config.codec,
      sample_rate: config.sample_rate,
      number_of_channels: config.number_of_channels,
      description: config.description,
    }
  }
}

/// MP4 Muxer for combining encoded video and audio into MP4 container
///
/// Usage:
/// ```javascript
/// const muxer = new Mp4Muxer({ fastStart: true });
/// muxer.addVideoTrack({ codec: 'avc1.420028', width: 1920, height: 1080 });
/// muxer.addAudioTrack({ codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2 });
///
/// // Add the chunks of a VideoEncoder and an AudioEncoder as they are, with their metadata
/// const encoder = new VideoEncoder({
///   output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
///   error: console.error,
/// });
/// // configure() and encode() with both, then flush() them
///
/// // Finalize and get MP4 data
/// const mp4Data = muxer.finalize();
/// ```
#[napi]
pub struct Mp4Muxer {
  inner: SharedMuxer,
}

muxer_members!(
  Mp4Muxer,
  ContainerFormat::Mp4,
  Mp4MuxerOptions,
  Mp4VideoTrackConfig,
  Mp4AudioTrackConfig
);
