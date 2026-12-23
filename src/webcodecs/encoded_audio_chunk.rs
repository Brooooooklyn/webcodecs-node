//! EncodedAudioChunk - WebCodecs API implementation
//!
//! Represents a chunk of encoded audio data.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/EncodedAudioChunk

use crate::codec::Packet;
use crate::codec::audio::{EncodedAudio, EncodedData};
use crate::webcodecs::buffer_source::{self, BufferSource, TransferList};
use crate::webcodecs::encoded_video_chunk::InternalSlice;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, check_new, dictionary_arguments, enforced_long_long,
  enforced_unsigned_long, enforced_unsigned_long_long, enumeration, string,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Arc, RwLock};

/// Type of encoded audio chunk
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodedAudioChunkType {
  /// Key chunk - can be decoded independently
  #[napi(value = "key")]
  Key,
  /// Delta chunk - depends on previous chunks
  #[napi(value = "delta")]
  Delta,
}

/// Bitrate mode for audio encoding (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitrateMode {
  /// Variable bitrate (default)
  #[default]
  #[napi(value = "variable")]
  Variable,
  /// Constant bitrate
  #[napi(value = "constant")]
  Constant,
}

/// Options for creating an EncodedAudioChunk
/// W3C spec: https://w3c.github.io/webcodecs/#dictdef-encodedaudiochunkinit
pub struct EncodedAudioChunkInit {
  /// Chunk type (key or delta)
  pub chunk_type: EncodedAudioChunkType,
  /// Timestamp in microseconds
  pub timestamp: i64,
  /// Duration in microseconds (optional)
  pub duration: Option<i64>,
  /// Encoded data (BufferSource per spec)
  pub(crate) data: Either<Vec<u8>, Packet>,
}

impl FromDictionary<'_> for EncodedAudioChunkInit {
  const NAME: &'static str = "EncodedAudioChunkInit";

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

/// Internal state for EncodedAudioChunk
pub(crate) struct EncodedAudioChunkInner {
  pub(crate) data: Either<Vec<u8>, Packet>,
  chunk_type: EncodedAudioChunkType,
  timestamp_us: i64,
  duration_us: Option<i64>,
  /// See `EncodedAudio::delay`. `None` when it is not known.
  delay_us: Option<i64>,
}

// SAFETY: EncodedAudioChunkInner can be safely sent and shared between threads.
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
unsafe impl Send for EncodedAudioChunkInner {}
unsafe impl Sync for EncodedAudioChunkInner {}

/// EncodedAudioChunk - represents encoded audio data
///
/// This is a WebCodecs-compliant EncodedAudioChunk implementation.
#[napi]
pub struct EncodedAudioChunk {
  pub(crate) inner: Arc<RwLock<Option<EncodedAudioChunkInner>>>,
}

// SAFETY: EncodedAudioChunk wraps EncodedAudioChunkInner in Arc<RwLock<>>.
// Arc provides atomic reference counting, RwLock provides interior mutability
// with proper synchronization. The inner type is Send + Sync (see above).
unsafe impl Send for EncodedAudioChunk {}
unsafe impl Sync for EncodedAudioChunk {}

#[napi]
impl EncodedAudioChunk {
  /// Create a new EncodedAudioChunk
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: EncodedAudioChunkInit) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    Ok(Self::from_init(init))
  }

  pub(crate) fn from_init(init: EncodedAudioChunkInit) -> Self {
    let inner = EncodedAudioChunkInner {
      // Only a demuxer makes a chunk of a packet, and containers take the delay off
      delay_us: matches!(init.data, Either::B(_)).then_some(0),
      data: init.data,
      chunk_type: init.chunk_type,
      timestamp_us: init.timestamp,
      duration_us: init.duration,
    };

    Self {
      inner: Arc::new(RwLock::new(Some(inner))),
    }
  }

  /// Wrap what an encoder made. Every audio packet decodes on its own.
  pub(crate) fn from_encoded(encoded: EncodedAudio) -> Self {
    let inner = EncodedAudioChunkInner {
      data: match encoded.data {
        EncodedData::Bytes(bytes) => Either::A(bytes),
        EncodedData::Packet(packet) => Either::B(packet),
      },
      chunk_type: EncodedAudioChunkType::Key,
      timestamp_us: encoded.timestamp,
      duration_us: Some(encoded.duration),
      delay_us: Some(encoded.delay),
    };
    Self {
      inner: Arc::new(RwLock::new(Some(inner))),
    }
  }

  /// Get the chunk type
  #[napi(catch_unwind, getter, js_name = "type")]
  pub fn chunk_type(&self) -> Result<EncodedAudioChunkType> {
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

  // ========================================================================
  // Internal helpers
  // ========================================================================

  /// Get timestamp for decoder
  pub(crate) fn get_timestamp(&self) -> Result<i64> {
    self.with_inner(|inner| Ok(inner.timestamp_us))
  }

  /// Microseconds by which the sound in this chunk comes later than its timestamp, because of the
  /// encoder's delay. `None` when nobody said.
  pub(crate) fn delay(&self) -> Result<Option<i64>> {
    self.with_inner(|inner| Ok(inner.delay_us))
  }

  /// Check if this is a key frame
  pub(crate) fn is_key(&self) -> bool {
    self
      .with_inner(|inner| Ok(inner.chunk_type == EncodedAudioChunkType::Key))
      .unwrap_or(false)
  }

  /// Get a packet for muxing, using shallow_clone if already a Packet (zero-copy),
  /// or creating a new packet with copy_data_from if Vec<u8>.
  ///
  /// This optimizes the common case where encoder output goes directly to muxer:
  /// - Encoder creates EncodedAudioChunk with Either::B(Packet)
  /// - Muxer calls this to get a packet reference (shallow clone, ~100 bytes copied)
  /// - No data copy needed for the actual encoded audio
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
    F: FnOnce(&EncodedAudioChunkInner) -> Result<R>,
  {
    let guard = self
      .inner
      .read()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => f(inner),
      None => Err(Error::new(
        Status::GenericFailure,
        "EncodedAudioChunk is closed",
      )),
    }
  }
}

// ============================================================================
// Codec-Specific Audio Encoder Configurations (W3C WebCodecs Codec Registry)
// ============================================================================

/// Opus bitstream format (W3C WebCodecs Opus Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpusBitstreamFormat {
  /// Opus packets (RFC 6716) - no metadata needed for decoding
  #[default]
  #[napi(value = "opus")]
  Opus,
  /// Ogg encapsulation (RFC 7845) - metadata in description
  #[napi(value = "ogg")]
  Ogg,
}

/// Opus signal type hint (W3C WebCodecs Opus Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpusSignal {
  /// Auto-detect signal type
  #[default]
  #[napi(value = "auto")]
  Auto,
  /// Music signal
  #[napi(value = "music")]
  Music,
  /// Voice/speech signal
  #[napi(value = "voice")]
  Voice,
}

/// Opus application mode (W3C WebCodecs Opus Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpusApplication {
  /// Optimize for VoIP (speech intelligibility)
  #[napi(value = "voip")]
  Voip,
  /// Optimize for audio fidelity (default)
  #[default]
  #[napi(value = "audio")]
  Audio,
  /// Minimize coding delay
  #[napi(value = "lowdelay")]
  Lowdelay,
}

/// Opus encoder configuration (W3C WebCodecs Opus Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct OpusEncoderConfig {
  /// Bitstream format (default: "opus")
  pub format: Option<OpusBitstreamFormat>,
  /// Signal type hint (default: "auto")
  pub signal: Option<OpusSignal>,
  /// Application mode (default: "audio")
  pub application: Option<OpusApplication>,
  /// Frame duration in microseconds (default: 20000)
  /// Note: W3C spec uses unsigned long long, but NAPI-RS uses f64 for JS compatibility
  pub frame_duration: Option<f64>,
  /// Encoder complexity 0-10 (default: 5 mobile, 9 desktop)
  pub complexity: Option<u32>,
  /// Expected packet loss percentage 0-100 (default: 0)
  pub packetlossperc: Option<u32>,
  /// Enable in-band FEC (default: false)
  pub useinbandfec: Option<bool>,
  /// Enable DTX (default: false)
  pub usedtx: Option<bool>,
}

/// AAC bitstream format (W3C WebCodecs AAC Registration)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AacBitstreamFormat {
  /// Raw AAC frames - metadata in description
  #[default]
  #[napi(value = "aac")]
  Aac,
  /// ADTS frames - metadata in each frame
  #[napi(value = "adts")]
  Adts,
}

/// AAC encoder configuration (W3C WebCodecs AAC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct AacEncoderConfig {
  /// Bitstream format (default: "aac")
  pub format: Option<AacBitstreamFormat>,
}

/// FLAC encoder configuration (W3C WebCodecs FLAC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct FlacEncoderConfig {
  /// Block size (0 = auto, default: 0)
  pub block_size: Option<u32>,
  /// Compression level 0-8 (default: 5)
  pub compress_level: Option<u32>,
}

/// Audio encoder configuration (WebCodecs spec)
///
/// Note: codec, sample_rate, and number_of_channels are Option to support
/// the W3C spec requirement that isConfigSupported() rejects with TypeError
/// (returns rejected Promise) for missing fields, rather than throwing synchronously.
#[derive(Debug, Clone)]
pub struct AudioEncoderConfig {
  /// Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus")
  /// W3C spec: required, but stored as Option for proper error handling
  pub codec: Option<String>,
  /// Sample rate in Hz - W3C spec uses float
  /// W3C spec: required, but stored as Option for proper error handling
  pub sample_rate: Option<f64>,
  /// Number of channels
  /// W3C spec: required, but stored as Option for proper error handling
  pub number_of_channels: Option<u32>,
  /// Target bitrate in bits per second
  pub bitrate: Option<f64>,
  /// Bitrate mode (W3C spec enum)
  pub bitrate_mode: Option<BitrateMode>,
  /// Opus codec-specific configuration
  pub opus: Option<OpusEncoderConfig>,
  /// AAC codec-specific configuration
  pub aac: Option<AacEncoderConfig>,
  /// FLAC codec-specific configuration
  pub flac: Option<FlacEncoderConfig>,
}

impl FromDictionary<'_> for OpusEncoderConfig {
  const NAME: &'static str = "OpusEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let application = config.get("application", enumeration)?;
    let complexity = config.get("complexity", enforced_unsigned_long)?;
    let format = config.get("format", enumeration)?;
    let frame_duration = config.get("frameDuration", enforced_unsigned_long_long)?;
    let packetlossperc = config.get("packetlossperc", enforced_unsigned_long)?;
    let signal = config.get("signal", enumeration)?;
    let usedtx = config.get("usedtx", boolean)?;
    let useinbandfec = config.get("useinbandfec", boolean)?;
    Ok(Self {
      format,
      signal,
      application,
      frame_duration: frame_duration.map(|duration| duration as f64),
      complexity,
      packetlossperc,
      useinbandfec,
      usedtx,
    })
  }
}

impl FromDictionary<'_> for AacEncoderConfig {
  const NAME: &'static str = "AacEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    Ok(Self {
      format: config.get("format", enumeration)?,
    })
  }
}

impl FromDictionary<'_> for FlacEncoderConfig {
  const NAME: &'static str = "FlacEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let block_size = config.get("blockSize", enforced_unsigned_long)?;
    let compress_level = config.get("compressLevel", enforced_unsigned_long)?;
    Ok(Self {
      block_size,
      compress_level,
    })
  }
}

impl FromDictionary<'_> for AudioEncoderConfig {
  const NAME: &'static str = "AudioEncoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let aac = config.get("aac", AacEncoderConfig::convert)?;
    let bitrate = config.get("bitrate", enforced_unsigned_long_long)?;
    let bitrate_mode = config.get("bitrateMode", enumeration)?;
    let codec = config.require("codec", string)?;
    let flac = config.get("flac", FlacEncoderConfig::convert)?;
    let number_of_channels = config.require("numberOfChannels", enforced_unsigned_long)?;
    let opus = config.get("opus", OpusEncoderConfig::convert)?;
    let sample_rate = config.require("sampleRate", enforced_unsigned_long)?;
    Ok(Self {
      codec: Some(codec),
      sample_rate: Some(f64::from(sample_rate)),
      number_of_channels: Some(number_of_channels),
      bitrate: bitrate.map(|bitrate| bitrate as f64),
      bitrate_mode,
      opus,
      aac,
      flac,
    })
  }
}

/// Audio decoder configuration (WebCodecs spec)
///
/// Note: codec, sample_rate, and number_of_channels are Option to support
/// the W3C spec requirement that isConfigSupported() rejects with TypeError
/// (returns rejected Promise) for missing fields, rather than throwing synchronously.
pub struct AudioDecoderConfig {
  /// Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus")
  /// W3C spec: required, but stored as Option for proper error handling
  pub codec: Option<String>,
  /// Sample rate in Hz - W3C spec uses float
  /// W3C spec: required, but stored as Option for proper error handling
  pub sample_rate: Option<f64>,
  /// Number of channels
  /// W3C spec: required, but stored as Option for proper error handling
  pub number_of_channels: Option<u32>,
  /// Codec-specific description data (e.g., AudioSpecificConfig for AAC) - BufferSource per spec.
  /// A copy taken when the config was read.
  pub description: Option<Vec<u8>>,
}

impl FromDictionary<'_> for AudioDecoderConfig {
  const NAME: &'static str = "AudioDecoderConfig";

  fn read(config: &Dictionary) -> Result<Self> {
    let codec = config.require("codec", string)?;
    let description = config.get("description", BufferSource::convert)?;
    let number_of_channels = config.require("numberOfChannels", enforced_unsigned_long)?;
    let sample_rate = config.require("sampleRate", enforced_unsigned_long)?;
    Ok(Self {
      codec: Some(codec),
      sample_rate: Some(f64::from(sample_rate)),
      number_of_channels: Some(number_of_channels),
      description: description
        .map(|bytes| bytes.copy_description())
        .transpose()?,
    })
  }
}

dictionary_arguments!(
  AudioDecoderConfig,
  AudioEncoderConfig,
  EncodedAudioChunkInit
);

impl ToNapiValue for AudioEncoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    if let Some(codec) = val.codec {
      obj.set("codec", codec)?;
    }
    if let Some(sample_rate) = val.sample_rate {
      obj.set("sampleRate", sample_rate)?;
    }
    if let Some(number_of_channels) = val.number_of_channels {
      obj.set("numberOfChannels", number_of_channels)?;
    }
    if let Some(bitrate) = val.bitrate {
      obj.set("bitrate", bitrate)?;
    }
    if let Some(bitrate_mode) = val.bitrate_mode {
      obj.set("bitrateMode", bitrate_mode)?;
    }
    if let Some(opus) = val.opus {
      obj.set("opus", opus)?;
    }
    if let Some(aac) = val.aac {
      obj.set("aac", aac)?;
    }
    if let Some(flac) = val.flac {
      obj.set("flac", flac)?;
    }

    unsafe { Object::to_napi_value(env, obj) }
  }
}

impl ToNapiValue for AudioDecoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    if let Some(codec) = val.codec {
      obj.set("codec", codec)?;
    }
    if let Some(sample_rate) = val.sample_rate {
      obj.set("sampleRate", sample_rate)?;
    }
    if let Some(number_of_channels) = val.number_of_channels {
      obj.set("numberOfChannels", number_of_channels)?;
    }
    if let Some(description) = val.description {
      // A copy, as an ArrayBuffer (like Chrome), never the caller's buffer.
      obj.set(
        "description",
        ArrayBuffer::from_data(&env_wrapper, description)?,
      )?;
    }

    unsafe { Object::to_napi_value(env, obj) }
  }
}

/// Audio encoder support information
#[napi(object)]
pub struct AudioEncoderSupport {
  /// Whether the configuration is supported
  pub supported: bool,
  /// The configuration that was tested
  pub config: AudioEncoderConfig,
}

/// Audio decoder support information
#[napi(object)]
pub struct AudioDecoderSupport {
  /// Whether the configuration is supported
  pub supported: bool,
  /// The configuration that was tested
  pub config: AudioDecoderConfig,
}

impl std::fmt::Debug for EncodedAudioChunk {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if let Ok(guard) = self.inner.read()
      && let Some(ref inner) = *guard
    {
      return f
        .debug_struct("EncodedAudioChunk")
        .field("type", &inner.chunk_type)
        .field("timestamp", &inner.timestamp_us)
        .field("duration", &inner.duration_us)
        .field("byte_length", &inner.data.len())
        .finish();
    }
    f.debug_struct("EncodedAudioChunk")
      .field("closed", &true)
      .finish()
  }
}
