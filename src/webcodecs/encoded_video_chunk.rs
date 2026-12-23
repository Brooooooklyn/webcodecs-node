//! EncodedVideoChunk - WebCodecs API implementation
//!
//! Represents a chunk of encoded video data.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/EncodedVideoChunk

use crate::codec::Packet;
use crate::webcodecs::buffer_source::{self, BufferSourceMember};
use crate::webcodecs::error::{
  enforce_range_long_long, enforce_range_unsigned_long_long_optional,
  enforce_range_unsigned_long_value, get_number_member, to_unsigned_long,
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

impl FromNapiValue for EncodedVideoChunkInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // Validate type - required field, must throw TypeError if missing
    let chunk_type_value: Option<String> = obj.get("type")?;
    let chunk_type = match chunk_type_value {
      Some(ref s) if s == "key" => EncodedVideoChunkType::Key,
      Some(ref s) if s == "delta" => EncodedVideoChunkType::Delta,
      Some(s) => {
        env_wrapper.throw_type_error(&format!("Invalid chunk type: {}", s), None)?;
        return Err(Error::new(Status::InvalidArg, "Invalid chunk type"));
      }
      None => {
        env_wrapper.throw_type_error("type is required", None)?;
        return Err(Error::new(Status::InvalidArg, "type is required"));
      }
    };

    // Validate timestamp - required field per WebIDL [EnforceRange] long long
    // Accept f64 and manually convert per WebIDL spec to handle floating-point values
    let timestamp_f64: Option<f64> = obj.get("timestamp")?;
    let timestamp = match timestamp_f64 {
      Some(ts) => enforce_range_long_long(&env_wrapper, ts, "timestamp")?,
      None => {
        env_wrapper.throw_type_error("timestamp is required", None)?;
        return Err(Error::new(Status::InvalidArg, "timestamp is required"));
      }
    };

    // Duration is optional per WebIDL [EnforceRange] unsigned long long
    let duration_f64: Option<f64> = obj.get("duration")?;
    let duration =
      enforce_range_unsigned_long_long_optional(&env_wrapper, duration_f64, "duration")?
        .map(|v| v.min(i64::MAX as u64) as i64);

    // Validate data - required field, any BufferSource. Per W3C spec the chunk
    // owns a copy of the bytes. The view is located with engine calls, not its
    // (overridable) buffer/byteOffset/byteLength properties.
    let data = buffer_source::copy_required_data(env, &obj)?;

    Ok(EncodedVideoChunkInit {
      chunk_type,
      timestamp,
      duration,
      data: Either::A(data),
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
  #[napi(constructor)]
  pub fn new(init: EncodedVideoChunkInit) -> Result<Self> {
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
  #[napi(getter, js_name = "type")]
  pub fn chunk_type(&self) -> Result<EncodedVideoChunkType> {
    self.with_inner(|inner| Ok(inner.chunk_type))
  }

  /// Get the timestamp in microseconds
  #[napi(getter)]
  pub fn timestamp(&self) -> Result<i64> {
    self.with_inner(|inner| Ok(inner.timestamp_us))
  }

  /// Get the duration in microseconds
  #[napi(getter)]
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
  #[napi(getter)]
  pub fn byte_length(&self) -> Result<u32> {
    self.with_inner(|inner| Ok(inner.data.len() as u32))
  }

  /// Copy the encoded data to a BufferSource
  /// W3C spec: throws TypeError if destination is too small
  #[napi(ts_args_type = "destination: BufferSource")]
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

/// Convert AVCC/HVCC format (length-prefixed NALUs) to Annex B format
///
/// AVCC uses 4-byte big-endian length prefixes to delimit NAL units.
/// Annex B uses start codes (0x00000001) instead.
///
/// This function parses length-prefixed NALUs and converts to start code format.
pub fn convert_avcc_to_annexb(data: &[u8]) -> Vec<u8> {
  if data.len() < 4 {
    return data.to_vec();
  }

  // Check if this looks like AVCC format by trying to parse it
  // AVCC format has 4-byte BE length prefixes
  let mut result = Vec::with_capacity(data.len() + 16); // Some extra for start codes
  let mut i = 0;

  while i + 4 <= data.len() {
    // Read 4-byte big-endian length
    let nal_len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;

    // Sanity check: length should be reasonable
    if nal_len == 0 || nal_len > data.len() - i - 4 {
      // Not valid AVCC format, might already be Annex B - return as-is
      return data.to_vec();
    }

    i += 4; // Skip length prefix

    // Write 4-byte start code
    result.extend_from_slice(&[0, 0, 0, 1]);
    // Write NAL unit data
    result.extend_from_slice(&data[i..i + nal_len]);

    i += nal_len;
  }

  // If we didn't consume all data or didn't produce any output, return original
  if result.is_empty() || (i != data.len() && i < 4) {
    return data.to_vec();
  }

  result
}

/// Check if data looks like AVCC format (length-prefixed NALUs)
/// Returns true if the data appears to be in AVCC format
pub fn is_avcc_format(data: &[u8]) -> bool {
  if data.len() < 5 {
    return false;
  }

  // Check for definite Annex B 4-byte start code (0x00000001)
  // This is unambiguous - AVCC would never have a length of exactly 1
  if data[0] == 0 && data[1] == 0 && data[2] == 0 && data[3] == 1 {
    return false; // Definitely Annex B
  }

  // Check if first 4 bytes look like a reasonable NALU length
  let nal_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;

  // NALU length should be > 0 and fit within remaining data
  if nal_len == 0 || nal_len > data.len() - 4 {
    return false;
  }

  // For ambiguous case (could be 3-byte start code 00 00 01):
  // Check if data[3] is part of length or a NAL header
  // If 00 00 01 XX where XX is a valid NAL header AND length doesn't make sense, it's Annex B
  if data[0] == 0 && data[1] == 0 && data[2] == 1 {
    // This could be 3-byte Annex B (00 00 01 <NAL>) or AVCC/HVCC with length 0x000001XX
    //
    // CRITICAL: Check if the length exactly matches data size FIRST, before NAL header checks.
    // This is the strongest signal for AVCC/HVCC format - length prefixes are exact.
    // WebCodecs chunks contain complete access units, so length + 4 == data.len() is definitive.
    if nal_len + 4 == data.len() {
      return true; // Length matches exactly - definitely AVCC/HVCC format
    }

    // For multi-NAL chunks, try parsing multiple NALs
    let mut offset = 0;
    let mut valid_multi_nal = true;
    while offset + 4 <= data.len() {
      let len = u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
      ]) as usize;
      if len == 0 || offset + 4 + len > data.len() {
        valid_multi_nal = false;
        break;
      }
      offset += 4 + len;
    }
    if valid_multi_nal && offset == data.len() {
      return true; // All NALs parsed perfectly - definitely AVCC/HVCC format
    }

    // Length doesn't match exactly - fall back to NAL header heuristics
    let nal_header_if_annexb = data[3]; // NAL header if this is Annex B
    let nal_header_if_avcc = data[4]; // NAL header if this is AVCC/HVCC

    // Check if Annex B interpretation is valid (data[3] is valid NAL header)
    // For H.264: forbidden_bit=0, type 1-23
    let annexb_forbidden_bit = (nal_header_if_annexb >> 7) & 1;
    let annexb_h264_nal_type = nal_header_if_annexb & 0x1F;
    let annexb_h264_valid = annexb_forbidden_bit == 0 && (1..=23).contains(&annexb_h264_nal_type);
    // For HEVC: forbidden_bit=0, type 0-40 (in 6 bits at position 1-6)
    let annexb_hevc_nal_type = (nal_header_if_annexb >> 1) & 0x3F;
    let annexb_hevc_valid = annexb_forbidden_bit == 0 && annexb_hevc_nal_type <= 40;
    let annexb_valid = annexb_h264_valid || annexb_hevc_valid;

    // Check if AVCC/HVCC interpretation is valid (data[4] is valid NAL header)
    // For H.264: forbidden_bit=0, type 1-23
    let avcc_forbidden_bit = (nal_header_if_avcc >> 7) & 1;
    let avcc_h264_nal_type = nal_header_if_avcc & 0x1F;
    let avcc_h264_valid = avcc_forbidden_bit == 0 && (1..=23).contains(&avcc_h264_nal_type);
    // For HEVC: forbidden_bit=0, type 0-40
    let avcc_hevc_nal_type = (nal_header_if_avcc >> 1) & 0x3F;
    let avcc_hevc_valid = avcc_forbidden_bit == 0 && avcc_hevc_nal_type <= 40;
    let avcc_valid = avcc_h264_valid || avcc_hevc_valid;

    // If only AVCC/HVCC interpretation is valid, it's AVCC/HVCC
    if avcc_valid && !annexb_valid {
      return true;
    }
    // If only Annex B interpretation is valid, it's Annex B
    if annexb_valid && !avcc_valid {
      return false;
    }
    // Default to Annex B for remaining ambiguous cases (both valid or neither valid)
    return false;
  }

  // For non-ambiguous cases, check if the 5th byte is a valid NAL header
  let nal_header = data[4];
  let h264_nal_type = nal_header & 0x1F;
  let h264_forbidden_bit = (nal_header >> 7) & 1;

  // For H.264, forbidden_zero_bit must be 0 and NAL type should be valid (1-23)
  if h264_forbidden_bit == 0 && h264_nal_type > 0 && h264_nal_type <= 23 {
    return true;
  }

  // Could be H.265 - check differently
  // H.265: forbidden_zero_bit (1) + nal_unit_type (6) + nuh_layer_id (6) + nuh_temporal_id_plus1 (3)
  let h265_forbidden_bit = (nal_header >> 7) & 1;
  h265_forbidden_bit == 0
}

/// Convert avcC box format extradata to Annex B format (SPS/PPS with start codes)
///
/// This is the reverse of convert_annexb_extradata_to_avcc.
/// Used when decoder receives avcC format description but FFmpeg needs Annex B.
pub fn convert_avcc_extradata_to_annexb(data: &[u8]) -> Option<Vec<u8>> {
  if data.len() < 7 {
    return None;
  }

  // Check version byte - should be 1 for avcC
  if data[0] != 1 {
    // Not avcC format, might already be Annex B
    return None;
  }

  // AVCC header layout (first 6 bytes):
  // byte 0: version (1)
  // byte 1: profile
  // byte 2: compatibility
  // byte 3: level
  // byte 4: lengthSizeMinusOne (lower 2 bits) - NAL unit length prefix size, usually 4
  // byte 5: numSPS (lower 5 bits)

  // Number of SPS (bits 0-4 of byte 5)
  let num_sps = data[5] & 0x1F;

  let mut result = Vec::new();
  let mut offset = 6;

  // Read SPS NALUs
  for _ in 0..num_sps {
    if offset + 2 > data.len() {
      return None;
    }
    let sps_len = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
    offset += 2;

    if offset + sps_len > data.len() {
      return None;
    }

    // Write start code + SPS
    result.extend_from_slice(&[0, 0, 0, 1]);
    result.extend_from_slice(&data[offset..offset + sps_len]);
    offset += sps_len;
  }

  // Number of PPS
  if offset >= data.len() {
    return None;
  }
  let num_pps = data[offset];
  offset += 1;

  // Read PPS NALUs
  for _ in 0..num_pps {
    if offset + 2 > data.len() {
      return None;
    }
    let pps_len = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
    offset += 2;

    if offset + pps_len > data.len() {
      return None;
    }

    // Write start code + PPS
    result.extend_from_slice(&[0, 0, 0, 1]);
    result.extend_from_slice(&data[offset..offset + pps_len]);
    offset += pps_len;
  }

  Some(result)
}

/// Check if extradata looks like avcC box format (H.264)
/// Returns true if the data starts with version byte 1 (avcC signature)
pub fn is_avcc_extradata(data: &[u8]) -> bool {
  // avcC starts with configurationVersion = 1
  // Annex B starts with start code (0x000001 or 0x00000001)
  // Check minimum length for avcC (version + profile + compat + level + length + numSPS)
  data.len() >= 7 && data[0] == 1 && !(data[1] == 0 && data[2] == 0)
}

/// Check if extradata looks like hvcC box format (H.265/HEVC)
/// Returns true if the data appears to be HEVCDecoderConfigurationRecord
pub fn is_hvcc_extradata(data: &[u8]) -> bool {
  // hvcC starts with configurationVersion = 1, followed by profile/tier/level info
  // Minimum size: 23 bytes header + at least one array entry
  // Check that it's not Annex B (start code) and has the right version
  if data.len() < 23 {
    return false;
  }
  // Version should be 1
  if data[0] != 1 {
    return false;
  }
  // Check it's not Annex B
  if data[1] == 0 && data[2] == 0 {
    return false;
  }
  // Check numOfArrays at offset 22 - should be reasonable
  let num_arrays = data[22];
  num_arrays > 0 && num_arrays <= 8 // Typically 3 (VPS, SPS, PPS) or less
}

/// Convert hvcC box format extradata to Annex B format (VPS/SPS/PPS with start codes)
///
/// hvcC (HEVCDecoderConfigurationRecord) per ISO/IEC 14496-15:
/// - configurationVersion (1 byte) = 1
/// - general_profile_space/tier_flag/profile_idc (1 byte)
/// - general_profile_compatibility_flags (4 bytes)
/// - general_constraint_indicator_flags (6 bytes)
/// - general_level_idc (1 byte)
/// - min_spatial_segmentation_idc (2 bytes with 4 reserved bits)
/// - parallelismType (1 byte with 6 reserved bits)
/// - chromaFormat (1 byte with 6 reserved bits)
/// - bitDepthLumaMinus8 (1 byte with 5 reserved bits)
/// - bitDepthChromaMinus8 (1 byte with 5 reserved bits)
/// - avgFrameRate (2 bytes)
/// - constantFrameRate/numTemporalLayers/temporalIdNested/lengthSizeMinusOne (1 byte)
/// - numOfArrays (1 byte)
/// - Arrays of NAL units (VPS, SPS, PPS, etc.)
pub fn convert_hvcc_extradata_to_annexb(data: &[u8]) -> Option<Vec<u8>> {
  if data.len() < 23 {
    return None;
  }

  // Check version byte - should be 1 for hvcC
  if data[0] != 1 {
    return None;
  }

  // numOfArrays is at offset 22
  let num_arrays = data[22] as usize;
  let mut result = Vec::new();
  let mut offset = 23;

  // Read each array (VPS, SPS, PPS, etc.)
  for _ in 0..num_arrays {
    if offset + 3 > data.len() {
      return None;
    }

    // First byte: array_completeness (1 bit) + reserved (1 bit) + NAL_unit_type (6 bits)
    // We don't need the NAL type here, just skip it
    offset += 1;

    // Number of NAL units in this array (2 bytes BE)
    let num_nalus = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
    offset += 2;

    // Read each NAL unit
    for _ in 0..num_nalus {
      if offset + 2 > data.len() {
        return None;
      }

      let nal_len = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
      offset += 2;

      if offset + nal_len > data.len() {
        return None;
      }

      // Write start code + NAL unit
      result.extend_from_slice(&[0, 0, 0, 1]);
      result.extend_from_slice(&data[offset..offset + nal_len]);
      offset += nal_len;
    }
  }

  if result.is_empty() {
    return None;
  }

  Some(result)
}

// ============================================================================
// AV1 OBU to av1C Conversion
// ============================================================================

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
#[napi(object)]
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
#[napi(object)]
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

impl FromNapiValue for VideoEncoderConfig {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // All fields stored as Option - validation happens in configure() or isConfigSupported()
    let codec: Option<String> = obj.get("codec")?;
    let width: Option<u32> = obj.get("width")?;
    let height: Option<u32> = obj.get("height")?;
    // null is 0, so a null display size fails the checks like Chrome
    let display_width: Option<u32> = get_number_member(&obj, "displayWidth")?;
    let display_height: Option<u32> = get_number_member(&obj, "displayHeight")?;
    let bitrate: Option<f64> = obj.get("bitrate")?;
    let framerate: Option<f64> = obj.get("framerate")?;
    let hardware_acceleration: Option<HardwareAcceleration> = obj.get("hardwareAcceleration")?;
    let latency_mode: Option<LatencyMode> = obj.get("latencyMode")?;
    let bitrate_mode: Option<VideoEncoderBitrateMode> = obj.get("bitrateMode")?;
    let alpha: Option<AlphaOption> = obj.get("alpha")?;
    let scalability_mode: Option<String> = obj.get("scalabilityMode")?;
    let content_hint: Option<String> = obj.get("contentHint")?;
    let avc: Option<AvcEncoderConfig> = obj.get("avc")?;
    let hevc: Option<HevcEncoderConfig> = obj.get("hevc")?;

    Ok(VideoEncoderConfig {
      codec,
      width,
      height,
      display_width,
      display_height,
      bitrate,
      framerate,
      hardware_acceleration,
      latency_mode,
      bitrate_mode,
      alpha,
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
  /// TypeError message from converting a member, e.g. a displayAspectWidth out of range. The
  /// read stopped there, so the other members are not set. configure() throws it and
  /// isConfigSupported() rejects with it, like Chrome.
  pub conversion_error: Option<String>,
  /// Color space parameters (uses init object for compatibility)
  pub color_space: Option<crate::webcodecs::video_frame::VideoColorSpaceInit>,
  /// Hardware acceleration preference (W3C spec enum)
  pub hardware_acceleration: Option<HardwareAcceleration>,
  /// Optimize for latency (W3C spec)
  pub optimize_for_latency: Option<bool>,
  /// Codec-specific description data (e.g., avcC for H.264) - BufferSource per spec.
  /// A copy taken when the config was read.
  pub description: Option<Vec<u8>>,
  /// The description's buffer was detached while the config was read
  /// (W3C: such a config is invalid, so configure() and isConfigSupported()
  /// throw a TypeError).
  pub description_detached: bool,
  /// Rotation in degrees clockwise, converted like Chrome 155: its VideoDecoderConfig takes
  /// rotation as `unsigned long` (ToUint32), not the spec's `double`. So -90 is 4294967206,
  /// which the output frame rounds to 180, and NaN is 0.
  pub rotation: Option<u32>,
  /// Horizontal flip per W3C spec
  pub flip: Option<bool>,
}

impl FromNapiValue for VideoDecoderConfig {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let _env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // All fields stored as Option - validation happens in configure() or isConfigSupported()
    let codec: Option<String> = obj.get("codec")?;
    let coded_width: Option<u32> = obj.get("codedWidth")?;
    let coded_height: Option<u32> = obj.get("codedHeight")?;
    let color_space: Option<crate::webcodecs::video_frame::VideoColorSpaceInit> =
      obj.get("colorSpace")?;
    // [EnforceRange] unsigned long, like Chrome. A plain u32 read would wrap -1 to 2^32 - 1,
    // and null is 0. Chrome reads members in IDL (name) order: colorSpace before the aspect
    // (description too, but this reader reads it later), and height before width. Like WebIDL,
    // the read stops at the first failure: no later member is read, so no later getter can
    // replace the TypeError. configure() throws it and isConfigSupported() rejects with it.
    let enforce_range = |name: &str| -> Result<std::result::Result<Option<u32>, String>> {
      let value: Option<f64> = get_number_member(&obj, name)?;
      Ok(
        value
          .map(|value| enforce_range_unsigned_long_value(value, name))
          .transpose(),
      )
    };
    let display_aspect = match enforce_range("displayAspectHeight")? {
      Ok(height) => enforce_range("displayAspectWidth")?.map(|width| (width, height)),
      Err(message) => Err(message),
    };
    let (display_aspect_width, display_aspect_height) = match display_aspect {
      Ok(aspect) => aspect,
      Err(message) => {
        return Ok(VideoDecoderConfig {
          conversion_error: Some(message),
          ..Default::default()
        });
      }
    };
    let hardware_acceleration: Option<HardwareAcceleration> = obj.get("hardwareAcceleration")?;
    let optimize_for_latency: Option<bool> = obj.get("optimizeForLatency")?;

    // Description: any BufferSource. Read here, in the same getter order as
    // before, but copied only after the getters below ran, like Chrome.
    let description: Unknown = obj.get_named_property("description")?;

    // Rotation and flip for VideoFrame orientation (W3C WebCodecs spec)
    let rotation: Option<f64> = get_number_member(&obj, "rotation")?;
    let rotation = rotation.map(to_unsigned_long);
    let flip: Option<bool> = obj.get("flip")?;

    // A value that is not a BufferSource (null included) is ignored, as before.
    let (description, description_detached) = match buffer_source::copy_member(env, &description)? {
      BufferSourceMember::Copied(bytes) => (Some(bytes), false),
      BufferSourceMember::Detached => (None, true),
      BufferSourceMember::Absent | BufferSourceMember::NotBufferSource => (None, false),
    };

    Ok(VideoDecoderConfig {
      codec,
      coded_width,
      coded_height,
      display_aspect_width,
      display_aspect_height,
      conversion_error: None,
      color_space,
      hardware_acceleration,
      optimize_for_latency,
      description,
      description_detached,
      rotation,
      flip,
    })
  }
}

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
