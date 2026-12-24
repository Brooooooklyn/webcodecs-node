//! EncodedAudioChunk - WebCodecs API implementation
//!
//! Represents a chunk of encoded audio data.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/EncodedAudioChunk

use crate::codec::EncodedData;
use crate::codec::audio::EncodedAudio;
use crate::webcodecs::buffer_source::{self, BufferSource, TransferList, new_array_buffer};
use crate::webcodecs::external_memory::{ExternalMemory, KeepsMemory};
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, check_new, dictionary_arguments, enforced_long_long,
  enforced_unsigned_long, enforced_unsigned_long_long, enumeration, set_member, string,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Arc;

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
  pub data: Vec<u8>,
}

impl FromDictionary<'_> for EncodedAudioChunkInit {
  const NAME: &'static str = "EncodedAudioChunkInit";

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

/// What an EncodedAudioChunk holds, and shares with the decoder
pub(crate) struct EncodedAudioChunkInner {
  pub data: EncodedData,
  pub chunk_type: EncodedAudioChunkType,
  pub timestamp_us: i64,
  pub duration_us: Option<i64>,
  /// Microseconds by which the sound comes later than the timestamp, because of the encoder's delay.
  /// `None` when nobody said.
  pub delay_us: Option<i64>,
}

/// EncodedAudioChunk - represents encoded audio data
///
/// This is a WebCodecs-compliant EncodedAudioChunk implementation.
#[napi]
pub struct EncodedAudioChunk {
  pub(crate) inner: Arc<EncodedAudioChunkInner>,
  memory: ExternalMemory,
}

impl From<EncodedAudioChunkInner> for EncodedAudioChunk {
  fn from(inner: EncodedAudioChunkInner) -> Self {
    Self {
      inner: Arc::new(inner),
      memory: ExternalMemory::default(),
    }
  }
}

impl KeepsMemory for EncodedAudioChunk {
  fn report_memory(&self) {
    self.memory.report(self.inner.data.as_slice().len());
  }
}

/// Wrap what an encoder made. Every audio packet decodes on its own.
impl From<EncodedAudio> for EncodedAudioChunk {
  fn from(encoded: EncodedAudio) -> Self {
    Self::from(EncodedAudioChunkInner {
      data: encoded.data,
      chunk_type: EncodedAudioChunkType::Key,
      timestamp_us: encoded.timestamp,
      duration_us: Some(encoded.duration),
      delay_us: Some(encoded.delay),
    })
  }
}

#[napi]
impl EncodedAudioChunk {
  /// Create a new EncodedAudioChunk
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: EncodedAudioChunkInit) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    let chunk = Self::from(EncodedAudioChunkInner {
      data: EncodedData::Bytes(init.data),
      chunk_type: init.chunk_type,
      timestamp_us: init.timestamp,
      duration_us: init.duration,
      delay_us: None,
    });
    chunk.report_memory();
    Ok(chunk)
  }

  /// Get the chunk type
  #[napi(catch_unwind, getter, js_name = "type")]
  pub fn chunk_type(&self) -> EncodedAudioChunkType {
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
#[derive(Debug, Clone)]
pub struct AudioEncoderConfig {
  /// Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus")
  pub codec: String,
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of channels
  pub number_of_channels: u32,
  /// Target bitrate in bits per second
  pub bitrate: Option<i64>,
  /// Bitrate mode (W3C spec enum)
  pub bitrate_mode: BitrateMode,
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
      codec,
      sample_rate,
      number_of_channels,
      bitrate,
      bitrate_mode: bitrate_mode.unwrap_or_default(),
      opus,
      aac,
      flac,
    })
  }
}

/// Audio decoder configuration (WebCodecs spec)
pub struct AudioDecoderConfig {
  /// Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus")
  pub codec: String,
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of channels
  pub number_of_channels: u32,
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
      codec,
      sample_rate,
      number_of_channels,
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

    obj.set("codec", val.codec)?;
    obj.set("sampleRate", val.sample_rate)?;
    obj.set("numberOfChannels", val.number_of_channels)?;
    set_member(&mut obj, "bitrate", val.bitrate)?;
    obj.set("bitrateMode", val.bitrate_mode)?;
    set_member(&mut obj, "opus", val.opus)?;
    set_member(&mut obj, "aac", val.aac)?;
    set_member(&mut obj, "flac", val.flac)?;

    unsafe { Object::to_napi_value(env, obj) }
  }
}

impl ToNapiValue for AudioDecoderConfig {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let env_wrapper = Env::from_raw(env);
    let mut obj = Object::new(&env_wrapper)?;

    obj.set("codec", val.codec)?;
    obj.set("sampleRate", val.sample_rate)?;
    obj.set("numberOfChannels", val.number_of_channels)?;
    if let Some(description) = val.description {
      // A copy, as an ArrayBuffer (like Chrome), never the caller's buffer.
      let description = new_array_buffer(env, vec![description])?;
      obj.set("description", unsafe {
        Unknown::from_raw_unchecked(env, description)
      })?;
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
