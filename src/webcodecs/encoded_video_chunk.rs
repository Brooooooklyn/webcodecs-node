//! EncodedVideoChunk - WebCodecs API implementation
//!
//! Represents a chunk of encoded video data.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/EncodedVideoChunk

use crate::codec::Packet;
use crate::webcodecs::buffer_source::{self, BufferSource, TransferList};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, check_new, dictionary_arguments, double, enforced_long_long,
  enforced_unsigned_long, enforced_unsigned_long_long, enumeration, string, unsigned_long,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Arc, RwLock};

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
  pub data: Either<Vec<u8>, Packet>,
}

impl FromDictionary<'_> for EncodedVideoChunkInit {
  const NAME: &'static str = "EncodedVideoChunkInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let data = init.require("data", BufferSource::convert)?;
    let duration = init.get("duration", enforced_unsigned_long_long)?;
    let timestamp = init.require("timestamp", enforced_long_long)?;
    let transfer = init.get("transfer", TransferList::convert)?;
    let chunk_type = init.require("type", enumeration)?;
    let data = Either::A(data.copy_chunk()?);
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

pub(crate) trait InternalSlice {
  fn len(&self) -> usize;
  fn as_slice(&self) -> &[u8];
}

impl InternalSlice for Either<Vec<u8>, Packet> {
  fn len(&self) -> usize {
    match self {
      Either::A(data) => data.len(),
      Either::B(packet) => packet.as_slice().len(),
    }
  }

  fn as_slice(&self) -> &[u8] {
    match self {
      Either::A(data) => data.as_slice(),
      Either::B(packet) => packet.as_slice(),
    }
  }
}

/// Internal state for EncodedVideoChunk
pub(crate) struct EncodedVideoChunkInner {
  pub(crate) data: Either<Vec<u8>, Packet>,
  pub(crate) chunk_type: EncodedVideoChunkType,
  pub(crate) timestamp_us: i64,
  pub(crate) duration_us: Option<i64>,
  /// Internal decode timestamp (DTS) for B-frame support.
  /// Not exposed via WebCodecs API, but used internally for correct muxing.
  /// When None, DTS equals PTS (no B-frames or unknown).
  pub(crate) dts_us: Option<i64>,
  /// Original PTS from encoder packet (in encoder time_base units).
  /// Used alongside dts_us for correct B-frame muxing.
  /// When Some, muxer should use this pair instead of timestamp_us.
  pub(crate) original_pts: Option<i64>,
}

// SAFETY: EncodedVideoChunkInner can be safely sent and shared between threads.
//
// The `data` field is Either<Vec<u8>, Packet>:
// - Vec<u8>: Owned bytes, trivially Send + Sync
// - Packet: Wraps AVPacket with exclusive ownership. The underlying data buffer
//   uses FFmpeg's AVBufferRef with atomic reference counting (see Packet's Send impl).
//
// When Packet is accessed concurrently via shallow_clone():
// - Each clone gets its own AVPacket struct pointing to shared buffer
// - Buffer refcount is atomically managed by FFmpeg
// - Only as_slice() reads are performed (no mutation of buffer contents)
//
// The other fields (chunk_type, timestamp_us, duration_us) are plain data types.
unsafe impl Send for EncodedVideoChunkInner {}
unsafe impl Sync for EncodedVideoChunkInner {}

/// EncodedVideoChunk - represents encoded video data
///
/// This is a WebCodecs-compliant EncodedVideoChunk implementation.
#[napi]
pub struct EncodedVideoChunk {
  pub(crate) inner: Arc<RwLock<Option<EncodedVideoChunkInner>>>,
}

#[napi]
impl EncodedVideoChunk {
  /// Create a new EncodedVideoChunk
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: EncodedVideoChunkInit) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    let inner = EncodedVideoChunkInner {
      data: init.data,
      chunk_type: init.chunk_type,
      timestamp_us: init.timestamp,
      duration_us: init.duration,
      dts_us: None,       // No DTS info from JS API
      original_pts: None, // No original PTS from JS API
    };

    Ok(Self {
      inner: Arc::new(RwLock::new(Some(inner))),
    })
  }

  /// Create a chunk from encoder output. All times are in microseconds. The decode timestamp
  /// is for the muxers, which need it for reordered streams.
  pub(crate) fn from_encoder(
    data: Either<Vec<u8>, Packet>,
    chunk_type: EncodedVideoChunkType,
    timestamp_us: i64,
    duration_us: Option<i64>,
    decode_timestamp_us: i64,
  ) -> Self {
    Self {
      inner: Arc::new(RwLock::new(Some(EncodedVideoChunkInner {
        data,
        chunk_type,
        timestamp_us,
        duration_us,
        dts_us: Some(decode_timestamp_us),
        original_pts: Some(timestamp_us),
      }))),
    }
  }

  /// Create a chunk from a demuxed packet while preserving decode timing.
  pub(crate) fn from_demux_packet(
    packet: Packet,
    chunk_type: EncodedVideoChunkType,
    timestamp_us: i64,
    dts_us: Option<i64>,
    duration_us: Option<i64>,
  ) -> Self {
    Self {
      inner: Arc::new(RwLock::new(Some(EncodedVideoChunkInner {
        data: Either::B(packet),
        chunk_type,
        timestamp_us,
        duration_us,
        dts_us,
        original_pts: Some(timestamp_us),
      }))),
    }
  }

  /// Get the chunk type
  #[napi(catch_unwind, getter, js_name = "type")]
  pub fn chunk_type(&self) -> Result<EncodedVideoChunkType> {
    self.with_inner(|inner| Ok(inner.chunk_type))
  }

  /// Get the timestamp in microseconds
  #[napi(catch_unwind, getter)]
  pub fn timestamp(&self) -> Result<i64> {
    self.with_inner(|inner| Ok(inner.timestamp_us))
  }

  /// Get the duration in microseconds
  #[napi(catch_unwind, getter)]
  pub fn duration(&self) -> Result<Option<i64>> {
    self.with_inner(|inner| Ok(inner.duration_us))
  }

  /// Get the internal decode timestamp (DTS) in microseconds.
  /// This is NOT part of the WebCodecs API, but used internally for B-frame support.
  /// Returns None if DTS equals PTS (no B-frames).
  pub(crate) fn dts(&self) -> Result<Option<i64>> {
    self.with_inner(|inner| Ok(inner.dts_us))
  }

  /// Get the original PTS from encoder packet (in encoder time_base units).
  /// This is NOT part of the WebCodecs API, but used internally for B-frame support.
  /// Returns None if no B-frames or chunk was created from JS API.
  pub(crate) fn original_pts(&self) -> Result<Option<i64>> {
    self.with_inner(|inner| Ok(inner.original_pts))
  }

  /// Get the byte length of the encoded data
  #[napi(catch_unwind, getter)]
  pub fn byte_length(&self) -> Result<u32> {
    self.with_inner(|inner| Ok(inner.data.len() as u32))
  }

  /// Copy the encoded data to a BufferSource
  /// W3C spec: throws TypeError if destination is too small
  #[napi(catch_unwind, ts_args_type = "destination: AllowSharedBufferSource")]
  pub fn copy_to(&self, env: Env, destination: Unknown) -> Result<()> {
    let destination = buffer_source::copy_to_destination(env.raw(), &destination)?;
    let shared_data = self.with_inner(|inner| {
      if destination.len() < inner.data.len() {
        env.throw_type_error(
          &format!(
            "destination is too small: need {} bytes, got {}",
            inner.data.len(),
            destination.len()
          ),
          None,
        )?;
        return Ok(None);
      }
      if destination.is_shared() {
        return Ok(Some(inner.data.as_slice().to_vec()));
      }
      destination.write_from_slice(inner.data.as_slice())?;
      Ok(None)
    })?;
    if let Some(data) = shared_data {
      destination.write_from_slice(&data)?;
    }
    Ok(())
  }

  /// Check if this is a key frame
  pub fn is_key(&self) -> bool {
    self
      .with_inner(|inner| Ok(inner.chunk_type == EncodedVideoChunkType::Key))
      .unwrap_or(false)
  }

  /// Get a packet for muxing, using shallow_clone if already a Packet (zero-copy),
  /// or creating a new packet with copy_data_from if Vec<u8>.
  ///
  /// This optimizes the common case where encoder output goes directly to muxer:
  /// - Encoder creates EncodedVideoChunk with Either::B(Packet)
  /// - Muxer calls this to get a packet reference (shallow clone, ~100 bytes copied)
  /// - No megabyte-scale data copy needed
  pub(crate) fn get_packet_for_muxing(&self) -> Result<Packet> {
    self.with_inner(|inner| match &inner.data {
      Either::A(vec) => {
        // Vec<u8> case: must copy data into new packet
        let mut packet = Packet::new().map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to create packet: {}", e),
          )
        })?;
        packet.copy_data_from(vec).map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to copy data to packet: {}", e),
          )
        })?;
        Ok(packet)
      }
      Either::B(packet) => {
        // Already a Packet: shallow clone shares buffer via FFmpeg's refcount
        packet.shallow_clone().map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to reference packet: {}", e),
          )
        })
      }
    })
  }

  fn with_inner<F, R>(&self, f: F) -> Result<R>
  where
    F: FnOnce(&EncodedVideoChunkInner) -> Result<R>,
  {
    let guard = self
      .inner
      .read()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => f(inner),
      None => Err(Error::new(
        Status::GenericFailure,
        "EncodedVideoChunk is closed",
      )),
    }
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
///
/// Note: codec, width, and height are Option to support the W3C spec requirement that
/// isConfigSupported() rejects with TypeError (returns rejected Promise) for missing fields,
/// rather than throwing synchronously.
#[derive(Debug, Clone)]
pub struct VideoEncoderConfig {
  /// Codec string (e.g., "avc1.42001E", "vp8", "vp09.00.10.08", "av01.0.04M.08")
  /// W3C spec: required, but stored as Option for proper error handling
  pub codec: Option<String>,
  /// Coded width in pixels
  /// W3C spec: required, but stored as Option for proper error handling
  pub width: Option<u32>,
  /// Coded height in pixels
  /// W3C spec: required, but stored as Option for proper error handling
  pub height: Option<u32>,
  /// Display width (optional, defaults to width)
  pub display_width: Option<u32>,
  /// Display height (optional, defaults to height)
  pub display_height: Option<u32>,
  /// Target bitrate in bits per second
  pub bitrate: Option<f64>,
  /// Framerate (frames per second)
  pub framerate: Option<f64>,
  /// Hardware acceleration preference (W3C spec enum)
  pub hardware_acceleration: Option<HardwareAcceleration>,
  /// Latency mode (W3C spec enum)
  pub latency_mode: Option<LatencyMode>,
  /// Bitrate mode (W3C spec enum)
  pub bitrate_mode: Option<VideoEncoderBitrateMode>,
  /// Alpha handling (W3C spec enum)
  pub alpha: Option<AlphaOption>,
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
      codec: Some(codec),
      width: Some(width),
      height: Some(height),
      display_width,
      display_height,
      bitrate: bitrate.map(|bitrate| bitrate as f64),
      framerate,
      hardware_acceleration: Some(hardware_acceleration.unwrap_or_default()),
      latency_mode: Some(latency_mode.unwrap_or_default()),
      bitrate_mode: Some(bitrate_mode.unwrap_or_default()),
      alpha: Some(alpha.unwrap_or_default()),
      scalability_mode,
      content_hint,
      avc,
      hevc,
    })
  }
}

/// Video decoder configuration (WebCodecs spec)
///
/// Note: codec is Option to support the W3C spec requirement that isConfigSupported()
/// rejects with TypeError (returns rejected Promise) for missing fields, rather than
/// throwing synchronously.
#[derive(Default)]
pub struct VideoDecoderConfig {
  /// Codec string (e.g., "avc1.42001E", "vp8", "vp09.00.10.08")
  /// W3C spec: required, but stored as Option for proper error handling
  pub codec: Option<String>,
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
  pub hardware_acceleration: Option<HardwareAcceleration>,
  /// Optimize for latency (W3C spec)
  pub optimize_for_latency: Option<bool>,
  /// Codec-specific description data (e.g., avcC for H.264) - BufferSource per spec.
  /// A copy taken when the config was read.
  pub description: Option<Vec<u8>>,
  /// Rotation in degrees clockwise, converted like Chrome 155: its VideoDecoderConfig takes
  /// rotation as `unsigned long` (ToUint32), not the spec's `double`. So -90 is 4294967206,
  /// which the output frame rounds to 180, and NaN is 0.
  pub rotation: Option<u32>,
  /// Horizontal flip per W3C spec
  pub flip: Option<bool>,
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
      codec: Some(codec),
      coded_width,
      coded_height,
      display_aspect_width,
      display_aspect_height,
      color_space,
      hardware_acceleration: Some(hardware_acceleration.unwrap_or_default()),
      optimize_for_latency,
      description: description
        .map(|bytes| bytes.copy_description())
        .transpose()?,
      rotation: Some(rotation.unwrap_or_default()),
      flip: Some(flip.unwrap_or_default()),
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

    if let Some(codec) = val.codec {
      obj.set("codec", codec)?;
    }
    if let Some(width) = val.width {
      obj.set("width", width)?;
    }
    if let Some(height) = val.height {
      obj.set("height", height)?;
    }
    if let Some(display_width) = val.display_width {
      obj.set("displayWidth", display_width)?;
    }
    if let Some(display_height) = val.display_height {
      obj.set("displayHeight", display_height)?;
    }
    if let Some(bitrate) = val.bitrate {
      obj.set("bitrate", bitrate)?;
    }
    if let Some(framerate) = val.framerate {
      obj.set("framerate", framerate)?;
    }
    if let Some(hardware_acceleration) = val.hardware_acceleration {
      obj.set("hardwareAcceleration", hardware_acceleration)?;
    }
    if let Some(latency_mode) = val.latency_mode {
      obj.set("latencyMode", latency_mode)?;
    }
    if let Some(bitrate_mode) = val.bitrate_mode {
      obj.set("bitrateMode", bitrate_mode)?;
    }
    if let Some(alpha) = val.alpha {
      obj.set("alpha", alpha)?;
    }
    if let Some(scalability_mode) = val.scalability_mode {
      obj.set("scalabilityMode", scalability_mode)?;
    }
    if let Some(content_hint) = val.content_hint {
      obj.set("contentHint", content_hint)?;
    }
    if let Some(avc) = val.avc {
      obj.set("avc", avc)?;
    }
    if let Some(hevc) = val.hevc {
      obj.set("hevc", hevc)?;
    }

    unsafe { Object::to_napi_value(env, obj) }
  }
}

impl ToNapiValue for VideoDecoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    if let Some(codec) = val.codec {
      obj.set("codec", codec)?;
    }
    if let Some(coded_width) = val.coded_width {
      obj.set("codedWidth", coded_width)?;
    }
    if let Some(coded_height) = val.coded_height {
      obj.set("codedHeight", coded_height)?;
    }
    if let Some(display_aspect_width) = val.display_aspect_width {
      obj.set("displayAspectWidth", display_aspect_width)?;
    }
    if let Some(display_aspect_height) = val.display_aspect_height {
      obj.set("displayAspectHeight", display_aspect_height)?;
    }
    if let Some(color_space) = val.color_space {
      obj.set("colorSpace", color_space)?;
    }
    if let Some(hardware_acceleration) = val.hardware_acceleration {
      obj.set("hardwareAcceleration", hardware_acceleration)?;
    }
    if let Some(optimize_for_latency) = val.optimize_for_latency {
      obj.set("optimizeForLatency", optimize_for_latency)?;
    }
    if let Some(description) = val.description {
      // A copy, as an ArrayBuffer (like Chrome), never the caller's buffer.
      obj.set(
        "description",
        ArrayBuffer::from_data(&env_wrapper, description)?,
      )?;
    }
    if let Some(rotation) = val.rotation {
      obj.set("rotation", rotation)?;
    }
    if let Some(flip) = val.flip {
      obj.set("flip", flip)?;
    }

    unsafe { Object::to_napi_value(env, obj) }
  }
}
