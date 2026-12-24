//! EncodedVideoChunk - WebCodecs API implementation
//!
//! Represents a chunk of encoded video data.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/EncodedVideoChunk

use crate::codec::EncodedData;
use crate::webcodecs::buffer_source::{self, BufferSource, TransferList, new_array_buffer};
use crate::webcodecs::external_memory::{ExternalMemory, KeepsMemory};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, check_new, dictionary_arguments, double, enforced_long_long,
  enforced_unsigned_long, enforced_unsigned_long_long, enumeration, set_member, string,
  unsigned_long,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Arc;

/// Type of encoded video chunk
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodedVideoChunkType {
  /// Keyframe - can be decoded independently
  #[napi(value = "key")]
  Key,
  /// Delta frame - depends on previous frames
  #[napi(value = "delta")]
  Delta,
}

/// Hardware acceleration preference (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HardwareAcceleration {
  /// No preference - may use hardware or software
  #[default]
  #[napi(value = "no-preference")]
  NoPreference,
  /// Prefer hardware acceleration
  #[napi(value = "prefer-hardware")]
  PreferHardware,
  /// Prefer software implementation
  #[napi(value = "prefer-software")]
  PreferSoftware,
}

/// Latency mode for video encoding (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LatencyMode {
  /// Optimize for quality (default)
  #[default]
  #[napi(value = "quality")]
  Quality,
  /// Optimize for low latency
  #[napi(value = "realtime")]
  Realtime,
}

/// Bitrate mode for video encoding (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoEncoderBitrateMode {
  /// Variable bitrate (default)
  #[default]
  #[napi(value = "variable")]
  Variable,
  /// Constant bitrate
  #[napi(value = "constant")]
  Constant,
  /// Use quantizer parameter from codec-specific options
  #[napi(value = "quantizer")]
  Quantizer,
}

/// Alpha channel handling option (W3C WebCodecs spec)
/// Default is "discard" per spec
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaOption {
  /// Keep alpha channel if present
  #[napi(value = "keep")]
  Keep,
  /// Discard alpha channel (default per W3C spec)
  #[default]
  #[napi(value = "discard")]
  Discard,
}

/// Options for creating an EncodedVideoChunk
/// W3C spec: https://w3c.github.io/webcodecs/#dictdef-encodedvideochunkinit
pub struct EncodedVideoChunkInit {
  /// Chunk type (key or delta)
  pub chunk_type: EncodedVideoChunkType,
  /// Timestamp in microseconds
  pub timestamp: i64,
  /// Duration in microseconds (optional)
  pub duration: Option<i64>,
  /// Encoded data (BufferSource per spec)
  pub data: Vec<u8>,
}

impl FromDictionary<'_> for EncodedVideoChunkInit {
  const NAME: &'static str = "EncodedVideoChunkInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let data = init.require("data", BufferSource::convert)?;
    let duration = init.get("duration", enforced_unsigned_long_long)?;
    let timestamp = init.require("timestamp", enforced_long_long)?;
    let transfer = init.get("transfer", TransferList::convert)?;
    let chunk_type = init.require("type", enumeration)?;
    let data = data.copy_chunk()?;
    if let Some(transfer) = transfer {
      transfer.detach(&init.env())?;
    }
    Ok(Self {
      chunk_type,
      timestamp,
      duration,
      data,
    })
  }
}

/// What an EncodedVideoChunk holds, and shares with the decoder
pub(crate) struct EncodedVideoChunkInner {
  pub data: EncodedData,
  pub chunk_type: EncodedVideoChunkType,
  pub timestamp_us: i64,
  pub duration_us: Option<i64>,
  /// When the chunk is decoded, which the muxers need for reordered streams. Not in the WebCodecs
  /// API, so unknown for a chunk that JS made.
  pub dts_us: Option<i64>,
}

/// EncodedVideoChunk - represents encoded video data
///
/// This is a WebCodecs-compliant EncodedVideoChunk implementation.
#[napi]
pub struct EncodedVideoChunk {
  pub(crate) inner: Arc<EncodedVideoChunkInner>,
  memory: ExternalMemory,
}

impl From<EncodedVideoChunkInner> for EncodedVideoChunk {
  fn from(inner: EncodedVideoChunkInner) -> Self {
    Self {
      inner: Arc::new(inner),
      memory: ExternalMemory::default(),
    }
  }
}

impl KeepsMemory for EncodedVideoChunk {
  fn report_memory(&self) {
    self.memory.report(self.inner.data.as_slice().len());
  }
}

#[napi]
impl EncodedVideoChunk {
  /// Create a new EncodedVideoChunk
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: EncodedVideoChunkInit) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    let chunk = Self::from(EncodedVideoChunkInner {
      data: EncodedData::Bytes(init.data),
      chunk_type: init.chunk_type,
      timestamp_us: init.timestamp,
      duration_us: init.duration,
      dts_us: None,
    });
    chunk.report_memory();
    Ok(chunk)
  }

  /// Get the chunk type
  #[napi(catch_unwind, getter, js_name = "type")]
  pub fn chunk_type(&self) -> EncodedVideoChunkType {
    self.inner.chunk_type
  }

  /// Get the timestamp in microseconds
  #[napi(catch_unwind, getter)]
  pub fn timestamp(&self) -> i64 {
    self.inner.timestamp_us
  }

  /// Get the duration in microseconds
  #[napi(catch_unwind, getter)]
  pub fn duration(&self) -> Option<i64> {
    self.inner.duration_us
  }

  /// Get the byte length of the encoded data
  #[napi(catch_unwind, getter)]
  pub fn byte_length(&self) -> u32 {
    self.inner.data.as_slice().len() as u32
  }

  /// Copy the encoded data to a BufferSource
  /// W3C spec: throws TypeError if destination is too small
  #[napi(catch_unwind, ts_args_type = "destination: AllowSharedBufferSource")]
  pub fn copy_to(&self, env: Env, destination: Unknown) -> Result<()> {
    buffer_source::copy_chunk_to(env.raw(), &destination, self.inner.data.as_slice())
  }
}

// ============================================================================
// Codec-Specific Encoder Configurations (W3C WebCodecs Codec Registry)
// ============================================================================

/// AVC (H.264) bitstream format (W3C WebCodecs AVC Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AvcBitstreamFormat {
  /// AVC format with parameter sets in description (ISO 14496-15)
  #[default]
  #[napi(value = "avc")]
  Avc,
  /// Annex B format with parameter sets in bitstream
  #[napi(value = "annexb")]
  Annexb,
}

/// AVC (H.264) encoder configuration (W3C WebCodecs AVC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct AvcEncoderConfig {
  /// Bitstream format (default: "avc")
  pub format: Option<AvcBitstreamFormat>,
}

/// HEVC (H.265) bitstream format (W3C WebCodecs HEVC Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HevcBitstreamFormat {
  /// HEVC format with parameter sets in description (ISO 14496-15)
  #[default]
  #[napi(value = "hevc")]
  Hevc,
  /// Annex B format with parameter sets in bitstream
  #[napi(value = "annexb")]
  Annexb,
}

/// HEVC (H.265) encoder configuration (W3C WebCodecs HEVC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct HevcEncoderConfig {
  /// Bitstream format (default: "hevc")
  pub format: Option<HevcBitstreamFormat>,
}

/// Video encoder configuration (WebCodecs spec)
/// Note: Codec-specific options are encoded in the codec string per W3C spec
/// e.g., "avc1.42001E" encodes profile/level, "vp09.00.10.08" encodes profile/level/depth
#[derive(Debug, Clone)]
pub struct VideoEncoderConfig {
  /// Codec string (e.g., "avc1.42001E", "vp8", "vp09.00.10.08", "av01.0.04M.08")
  pub codec: String,
  /// Coded width in pixels
  pub width: u32,
  /// Coded height in pixels
  pub height: u32,
  /// Display width (optional, defaults to width)
  pub display_width: Option<u32>,
  /// Display height (optional, defaults to height)
  pub display_height: Option<u32>,
  /// Target bitrate in bits per second
  pub bitrate: Option<i64>,
  /// Framerate (frames per second)
  pub framerate: Option<f64>,
  /// Hardware acceleration preference (W3C spec enum)
  pub hardware_acceleration: HardwareAcceleration,
  /// Latency mode (W3C spec enum)
  pub latency_mode: LatencyMode,
  /// Bitrate mode (W3C spec enum)
  pub bitrate_mode: VideoEncoderBitrateMode,
  /// Alpha handling (W3C spec enum)
  pub alpha: AlphaOption,
  /// Scalability mode (SVC) - e.g., "L1T1", "L1T2", "L1T3"
  pub scalability_mode: Option<String>,
  /// Content hint for encoder optimization
  pub content_hint: Option<String>,
  /// AVC (H.264) codec-specific configuration
  pub avc: Option<AvcEncoderConfig>,
  /// HEVC (H.265) codec-specific configuration
  pub hevc: Option<HevcEncoderConfig>,
}

impl FromDictionary<'_> for AvcEncoderConfig {
  const NAME: &'static str = "AvcEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let format = config.get("format", enumeration)?;
    Ok(Self {
      format: Some(format.unwrap_or_default()),
    })
  }
}

impl FromDictionary<'_> for HevcEncoderConfig {
  const NAME: &'static str = "HevcEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let format = config.get("format", enumeration)?;
    Ok(Self {
      format: Some(format.unwrap_or_default()),
    })
  }
}

impl FromDictionary<'_> for VideoEncoderConfig {
  const NAME: &'static str = "VideoEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let alpha = config.get("alpha", enumeration)?;
    let avc = config.get("avc", AvcEncoderConfig::convert)?;
    let bitrate = config.get("bitrate", enforced_unsigned_long_long)?;
    let bitrate_mode = config.get("bitrateMode", enumeration)?;
    let codec = config.require("codec", string)?;
    let content_hint = config.get("contentHint", string)?;
    let display_height = config.get("displayHeight", enforced_unsigned_long)?;
    let display_width = config.get("displayWidth", enforced_unsigned_long)?;
    let framerate = config.get("framerate", double)?;
    let hardware_acceleration = config.get("hardwareAcceleration", enumeration)?;
    let height = config.require("height", enforced_unsigned_long)?;
    let hevc = config.get("hevc", HevcEncoderConfig::convert)?;
    let latency_mode = config.get("latencyMode", enumeration)?;
    let scalability_mode = config.get("scalabilityMode", string)?;
    let width = config.require("width", enforced_unsigned_long)?;
    Ok(Self {
      codec,
      width,
      height,
      display_width,
      display_height,
      bitrate,
      framerate,
      hardware_acceleration: hardware_acceleration.unwrap_or_default(),
      latency_mode: latency_mode.unwrap_or_default(),
      bitrate_mode: bitrate_mode.unwrap_or_default(),
      alpha: alpha.unwrap_or_default(),
      scalability_mode,
      content_hint,
      avc,
      hevc,
    })
  }
}

/// Video decoder configuration (WebCodecs spec)
#[derive(Default)]
pub struct VideoDecoderConfig {
  /// Codec string (e.g., "avc1.42001E", "vp8", "vp09.00.10.08")
  pub codec: String,
  /// Coded width in pixels (optional for some codecs)
  pub coded_width: Option<u32>,
  /// Coded height in pixels (optional for some codecs)
  pub coded_height: Option<u32>,
  /// Display aspect width ([EnforceRange] unsigned long)
  pub display_aspect_width: Option<u32>,
  /// Display aspect height ([EnforceRange] unsigned long)
  pub display_aspect_height: Option<u32>,
  /// Color space parameters (uses init object for compatibility)
  pub color_space: Option<VideoColorSpaceInit>,
  /// Hardware acceleration preference (W3C spec enum)
  pub hardware_acceleration: HardwareAcceleration,
  /// Optimize for latency (W3C spec)
  pub optimize_for_latency: Option<bool>,
  /// Codec-specific description data (e.g., avcC for H.264) - BufferSource per spec.
  /// A copy taken when the config was read.
  pub description: Option<Vec<u8>>,
  /// Rotation in degrees clockwise, converted like Chrome 155: its VideoDecoderConfig takes
  /// rotation as `unsigned long` (ToUint32), not the spec's `double`. So -90 is 4294967206,
  /// which the output frame rounds to 180, and NaN is 0.
  pub rotation: u32,
  /// Horizontal flip per W3C spec
  pub flip: bool,
}

impl FromDictionary<'_> for VideoDecoderConfig {
  const NAME: &'static str = "VideoDecoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let codec = config.require("codec", string)?;
    let coded_height = config.get("codedHeight", enforced_unsigned_long)?;
    let coded_width = config.get("codedWidth", enforced_unsigned_long)?;
    let color_space = config.get("colorSpace", VideoColorSpaceInit::convert)?;
    let description = config.get("description", BufferSource::convert)?;
    let display_aspect_height = config.get("displayAspectHeight", enforced_unsigned_long)?;
    let display_aspect_width = config.get("displayAspectWidth", enforced_unsigned_long)?;
    let flip = config.get("flip", boolean)?;
    let hardware_acceleration = config.get("hardwareAcceleration", enumeration)?;
    let optimize_for_latency = config.get("optimizeForLatency", boolean)?;
    let rotation = config.get("rotation", unsigned_long)?;
    Ok(Self {
      codec,
      coded_width,
      coded_height,
      display_aspect_width,
      display_aspect_height,
      color_space,
      hardware_acceleration: hardware_acceleration.unwrap_or_default(),
      optimize_for_latency,
      description: description
        .map(|bytes| bytes.copy_description())
        .transpose()?,
      rotation: rotation.unwrap_or_default(),
      flip: flip.unwrap_or_default(),
    })
  }
}

dictionary_arguments!(
  EncodedVideoChunkInit,
  VideoDecoderConfig,
  VideoEncoderConfig
);

impl ToNapiValue for VideoEncoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    obj.set("codec", val.codec)?;
    obj.set("width", val.width)?;
    obj.set("height", val.height)?;
    set_member(&mut obj, "displayWidth", val.display_width)?;
    set_member(&mut obj, "displayHeight", val.display_height)?;
    set_member(&mut obj, "bitrate", val.bitrate)?;
    set_member(&mut obj, "framerate", val.framerate)?;
    obj.set("hardwareAcceleration", val.hardware_acceleration)?;
    obj.set("latencyMode", val.latency_mode)?;
    obj.set("bitrateMode", val.bitrate_mode)?;
    obj.set("alpha", val.alpha)?;
    set_member(&mut obj, "scalabilityMode", val.scalability_mode)?;
    set_member(&mut obj, "contentHint", val.content_hint)?;
    set_member(&mut obj, "avc", val.avc)?;
    set_member(&mut obj, "hevc", val.hevc)?;

    unsafe { Object::to_napi_value(env, obj) }
  }
}

impl ToNapiValue for VideoDecoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    obj.set("codec", val.codec)?;
    set_member(&mut obj, "codedWidth", val.coded_width)?;
    set_member(&mut obj, "codedHeight", val.coded_height)?;
    set_member(&mut obj, "displayAspectWidth", val.display_aspect_width)?;
    set_member(&mut obj, "displayAspectHeight", val.display_aspect_height)?;
    set_member(&mut obj, "colorSpace", val.color_space)?;
    obj.set("hardwareAcceleration", val.hardware_acceleration)?;
    set_member(&mut obj, "optimizeForLatency", val.optimize_for_latency)?;
    if let Some(description) = val.description {
      // A copy, as an ArrayBuffer (like Chrome), never the caller's buffer.
      let description = new_array_buffer(env, vec![description])?;
      obj.set("description", unsafe {
        Unknown::from_raw_unchecked(env, description)
      })?;
    }
    obj.set("rotation", val.rotation)?;
    obj.set("flip", val.flip)?;

    unsafe { Object::to_napi_value(env, obj) }
  }
}
