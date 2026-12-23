//! Resolution of audio codec configurations
//!
//! The one place that turns an `AudioEncoderConfig` or `AudioDecoderConfig` into
//! codec settings. `configure()` and `isConfigSupported()` both use it, so they
//! cannot disagree.

use crate::codec::audio::{
  AacFormat, AudioDecoderSettings, AudioEncoderCodec, AudioEncoderSettings, OpusApplication,
  OpusEncoderSettings, OpusHead, OpusSignal, PcmFormat, is_aac_encoder_sample_rate,
};
use crate::ffi::AVCodecID;

use super::encoded_audio_chunk::{
  AacBitstreamFormat, AacEncoderConfig, AudioDecoderConfig, AudioEncoderConfig, BitrateMode,
  FlacEncoderConfig, OpusBitstreamFormat, OpusEncoderConfig,
};
use super::encoded_audio_chunk::{
  OpusApplication as OpusApplicationOption, OpusSignal as OpusSignalOption,
};

/// Why a configuration cannot be used
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
  /// Not a valid configuration: TypeError
  Invalid(String),
  /// A valid configuration this library does not implement: NotSupportedError
  Unsupported(String),
}

impl ConfigError {
  fn invalid(message: impl Into<String>) -> Self {
    Self::Invalid(message.into())
  }

  fn unsupported(message: impl Into<String>) -> Self {
    Self::Unsupported(message.into())
  }
}

/// Bitrate used when the configuration has none
const DEFAULT_BITRATE: u64 = 128_000;
/// Chrome's limits (media/base/limits.h)
const MAX_CHANNELS: u32 = 32;
const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 3_000..=768_000;
/// Lowest bitrate libopus takes
const OPUS_MIN_BITRATE: u64 = 500;

/// Codec a codec string names
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioCodec {
  Aac {
    /// MPEG-4 audio object type
    object_type: u32,
  },
  Opus,
  Mp3,
  Flac,
  Vorbis,
  Alac,
  Ac3,
  Pcm(PcmFormat),
}

impl AudioCodec {
  fn parse(codec: &str) -> Option<Self> {
    let codec = codec.to_ascii_lowercase();
    if let Some(object_type) = codec.strip_prefix("mp4a.40.") {
      if object_type.is_empty() || !object_type.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
      }
      return Some(Self::Aac {
        object_type: object_type.parse().ok()?,
      });
    }
    Some(match codec.as_str() {
      "aac" | "mp4a.40" | "mp4a.67" => Self::Aac {
        object_type: object_type::LC,
      },
      "mp4a.66" => Self::Aac {
        object_type: object_type::MAIN,
      },
      "opus" => Self::Opus,
      "mp3" | "mp4a.69" | "mp4a.6b" => Self::Mp3,
      "flac" => Self::Flac,
      "vorbis" => Self::Vorbis,
      "alac" => Self::Alac,
      "ac3" | "ac-3" => Self::Ac3,
      "ulaw" => Self::Pcm(PcmFormat::Mulaw),
      "alaw" => Self::Pcm(PcmFormat::Alaw),
      "pcm-u8" => Self::Pcm(PcmFormat::U8),
      "pcm-s16" | "pcm_s16le" => Self::Pcm(PcmFormat::S16),
      "pcm-s24" => Self::Pcm(PcmFormat::S24),
      "pcm-s32" => Self::Pcm(PcmFormat::S32),
      "pcm-f32" | "pcm_f32le" => Self::Pcm(PcmFormat::F32),
      _ => return None,
    })
  }

  fn id(self) -> AVCodecID {
    match self {
      Self::Aac { .. } => AVCodecID::Aac,
      Self::Opus => AVCodecID::Opus,
      Self::Mp3 => AVCodecID::Mp3,
      Self::Flac => AVCodecID::Flac,
      Self::Vorbis => AVCodecID::Vorbis,
      Self::Alac => AVCodecID::Alac,
      Self::Ac3 => AVCodecID::Ac3,
      Self::Pcm(PcmFormat::U8) => AVCodecID::PcmU8,
      Self::Pcm(PcmFormat::S16) => AVCodecID::PcmS16le,
      Self::Pcm(PcmFormat::S24) => AVCodecID::PcmS24le,
      Self::Pcm(PcmFormat::S32) => AVCodecID::PcmS32le,
      Self::Pcm(PcmFormat::F32) => AVCodecID::PcmF32le,
      Self::Pcm(PcmFormat::Mulaw) => AVCodecID::PcmMulaw,
      Self::Pcm(PcmFormat::Alaw) => AVCodecID::PcmAlaw,
    }
  }
}

/// MPEG-4 audio object types
mod object_type {
  pub const MAIN: u32 = 1;
  pub const LC: u32 = 2;

  /// The object types FFmpeg's decoder implements: Main, LC, LTP, SBR (HE-AAC),
  /// ER LC, ER LTP, ER LD, PS (HE-AACv2), ER ELD and USAC (xHE-AAC)
  pub fn is_decodable(object_type: u32) -> bool {
    matches!(object_type, 1 | 2 | 4 | 5 | 17 | 19 | 23 | 29 | 39 | 42)
  }
}

/// The members every audio configuration has
struct Format<'a> {
  codec_string: &'a str,
  /// None when the string names no known codec
  codec: Option<AudioCodec>,
  sample_rate: u32,
  channels: u32,
}

impl<'a> Format<'a> {
  fn validate(
    codec: Option<&'a str>,
    sample_rate: Option<f64>,
    channels: Option<u32>,
  ) -> Result<Self, ConfigError> {
    let codec_string = codec
      .filter(|codec| !codec.trim().is_empty())
      .ok_or_else(|| ConfigError::invalid("codec is required"))?;
    let sample_rate = sample_rate.ok_or_else(|| ConfigError::invalid("sampleRate is required"))?;
    if sample_rate > u32::MAX as f64 {
      return Err(ConfigError::invalid("sampleRate is out of range"));
    }
    // NaN and rates below one hertz become 0
    let sample_rate = sample_rate as u32;
    if sample_rate == 0 {
      return Err(ConfigError::invalid("sampleRate must be greater than 0"));
    }
    match channels {
      None => Err(ConfigError::invalid("numberOfChannels is required")),
      Some(0) => Err(ConfigError::invalid(
        "numberOfChannels must be greater than 0",
      )),
      Some(channels) => Ok(Self {
        codec_string,
        codec: AudioCodec::parse(codec_string),
        sample_rate,
        channels,
      }),
    }
  }

  /// Checks that are about support, not validity
  fn supported_codec(&self) -> Result<AudioCodec, ConfigError> {
    let codec = self.codec.ok_or_else(|| self.unknown_codec())?;
    if self.channels > MAX_CHANNELS {
      return Err(ConfigError::unsupported(format!(
        "{} channels are more than the supported {MAX_CHANNELS}",
        self.channels
      )));
    }
    if !SAMPLE_RATES.contains(&self.sample_rate) {
      return Err(ConfigError::unsupported(format!(
        "sampleRate {} is outside of the supported {} to {}",
        self.sample_rate,
        SAMPLE_RATES.start(),
        SAMPLE_RATES.end()
      )));
    }
    Ok(codec)
  }

  fn unknown_codec(&self) -> ConfigError {
    ConfigError::unsupported(format!("Unknown codec: {}", self.codec_string))
  }
}

/// Fill in the defaults of the members that have one, so that a configuration
/// echoed by `isConfigSupported()` says what an encoder would use
pub fn fill_encoder_defaults(config: &mut AudioEncoderConfig) {
  config.bitrate_mode.get_or_insert_default();
  if let Some(opus) = &mut config.opus {
    opus.format.get_or_insert_default();
    opus.signal.get_or_insert_default();
    opus.application.get_or_insert_default();
    opus
      .frame_duration
      .get_or_insert(OPUS_DEFAULT_FRAME_DURATION);
    opus.complexity.get_or_insert(OPUS_DEFAULT_COMPLEXITY);
    opus.packetlossperc.get_or_insert(0);
    opus.useinbandfec.get_or_insert(false);
    opus.usedtx.get_or_insert(false);
  }
  if let Some(aac) = &mut config.aac {
    aac.format.get_or_insert_default();
  }
  if let Some(flac) = &mut config.flac {
    flac.block_size.get_or_insert(0);
    flac.compress_level.get_or_insert(FLAC_DEFAULT_LEVEL);
  }
}

const OPUS_DEFAULT_FRAME_DURATION: f64 = 20_000.0;
/// The registration asks for 5 on mobile platforms and 9 elsewhere
const OPUS_DEFAULT_COMPLEXITY: u32 = if cfg!(any(target_os = "android", target_os = "ios")) {
  5
} else {
  9
};
const FLAC_DEFAULT_LEVEL: u32 = 5;

/// Settings for an encoder configuration. A combination that only the encoder
/// itself can judge is found out by opening it.
pub fn resolve_encoder(config: &AudioEncoderConfig) -> Result<AudioEncoderSettings, ConfigError> {
  if let Some(message) = &config.conversion_error {
    return Err(ConfigError::invalid(message.clone()));
  }
  let format = Format::validate(
    config.codec.as_deref(),
    config.sample_rate,
    config.number_of_channels,
  )?;
  let bitrate = config.bitrate.map(validate_bitrate).transpose()?;
  let constant_bitrate = config.bitrate_mode == Some(BitrateMode::Constant);

  // The dictionaries of other codecs are ignored
  let codec = match format.codec {
    Some(AudioCodec::Opus) => {
      if bitrate.is_some_and(|bitrate| bitrate < OPUS_MIN_BITRATE) {
        return Err(ConfigError::invalid(format!(
          "bitrate must be at least {OPUS_MIN_BITRATE} for Opus"
        )));
      }
      AudioEncoderCodec::Opus(validate_opus(config.opus.as_ref())?)
    }
    Some(AudioCodec::Flac) => validate_flac(config.flac.as_ref())?,
    Some(AudioCodec::Aac { .. }) => AudioEncoderCodec::Aac(aac_format(config.aac.as_ref())),
    Some(AudioCodec::Mp3) => AudioEncoderCodec::Mp3,
    Some(AudioCodec::Vorbis) => AudioEncoderCodec::Vorbis,
    Some(AudioCodec::Alac) => AudioEncoderCodec::Alac,
    Some(AudioCodec::Ac3) => AudioEncoderCodec::Ac3,
    Some(AudioCodec::Pcm(pcm)) => AudioEncoderCodec::Pcm(pcm),
    None => return Err(format.unknown_codec()),
  };

  match format.supported_codec()? {
    AudioCodec::Aac { object_type } => {
      if object_type != object_type::LC {
        return Err(ConfigError::unsupported(format!(
          "AAC can only be encoded as LC (mp4a.40.2), not as object type {object_type}"
        )));
      }
      if !is_aac_encoder_sample_rate(format.sample_rate) {
        return Err(ConfigError::unsupported(format!(
          "AAC cannot be encoded at {} Hz",
          format.sample_rate
        )));
      }
      // FFmpeg's encoder averages the rate, and is up to a third off for seconds.
      // Its strict mode (bt=0) can loop forever on noise at low rates.
      if constant_bitrate {
        return Err(ConfigError::unsupported("AAC has no constant bitrate mode"));
      }
    }
    // Lower rates open, but fail once the side information alone fills a frame
    AudioCodec::Ac3 if format.channels > 2 && bitrate.is_some_and(|bitrate| bitrate < 64_000) => {
      return Err(ConfigError::unsupported(
        "AC-3 needs at least 64 kbit/s for more than two channels",
      ));
    }
    // The size of lossless audio follows from its content
    codec @ (AudioCodec::Flac | AudioCodec::Alac) => {
      if constant_bitrate {
        return Err(ConfigError::unsupported(format!(
          "{codec:?} has no constant bitrate mode"
        )));
      }
      if bitrate.is_some() {
        tracing::warn!(target: "webcodecs", ?codec, "Lossless encoding ignores the bitrate");
      }
    }
    _ => {}
  }

  let default_bitrate = match &codec {
    // Its range depends on the rate and channels, and no one value fits all
    AudioEncoderCodec::Vorbis if !constant_bitrate => 0,
    _ => DEFAULT_BITRATE,
  };

  Ok(AudioEncoderSettings {
    codec,
    sample_rate: format.sample_rate,
    channels: format.channels,
    bitrate: bitrate.unwrap_or(default_bitrate),
    constant_bitrate,
  })
}

fn validate_bitrate(bitrate: f64) -> Result<u64, ConfigError> {
  // NaN and fractions below one become 0
  if (bitrate as u64) == 0 {
    return Err(ConfigError::invalid("bitrate must be greater than 0"));
  }
  if bitrate > i32::MAX as f64 {
    return Err(ConfigError::invalid(format!(
      "bitrate must be at most {}",
      i32::MAX
    )));
  }
  Ok(bitrate as u64)
}

fn validate_opus(config: Option<&OpusEncoderConfig>) -> Result<OpusEncoderSettings, ConfigError> {
  let default = OpusEncoderConfig::default();
  let config = config.unwrap_or(&default);

  let frame_duration = config.frame_duration.unwrap_or(OPUS_DEFAULT_FRAME_DURATION);
  if !(2_500.0..=120_000.0).contains(&frame_duration) || frame_duration % 2_500.0 != 0.0 {
    return Err(ConfigError::invalid(
      "opus.frameDuration must be a multiple of 2500 from 2500 to 120000",
    ));
  }
  let complexity = config.complexity.unwrap_or(OPUS_DEFAULT_COMPLEXITY);
  if complexity > 10 {
    return Err(ConfigError::invalid("opus.complexity must be 0 to 10"));
  }
  let packet_loss_percent = config.packetlossperc.unwrap_or(0);
  if packet_loss_percent > 100 {
    return Err(ConfigError::invalid("opus.packetlossperc must be 0 to 100"));
  }
  // Both formats have the same chunks. The description that "ogg" needs is
  // always given, because it also holds the pre-skip.
  match config.format.unwrap_or_default() {
    OpusBitstreamFormat::Opus | OpusBitstreamFormat::Ogg => {}
  }

  Ok(OpusEncoderSettings {
    application: match config.application.unwrap_or_default() {
      OpusApplicationOption::Voip => OpusApplication::Voip,
      OpusApplicationOption::Audio => OpusApplication::Audio,
      OpusApplicationOption::Lowdelay => OpusApplication::LowDelay,
    },
    signal: match config.signal.unwrap_or_default() {
      OpusSignalOption::Auto => OpusSignal::Auto,
      OpusSignalOption::Voice => OpusSignal::Voice,
      OpusSignalOption::Music => OpusSignal::Music,
    },
    frame_duration: frame_duration as u32,
    complexity,
    packet_loss_percent,
    in_band_fec: config.useinbandfec.unwrap_or(false),
    dtx: config.usedtx.unwrap_or(false),
  })
}

fn validate_flac(config: Option<&FlacEncoderConfig>) -> Result<AudioEncoderCodec, ConfigError> {
  let block_size = config.and_then(|flac| flac.block_size).unwrap_or(0);
  // 0 lets the encoder choose; the others are the format's limits
  if !matches!(block_size, 0 | 16..=65_535) {
    return Err(ConfigError::invalid(
      "flac.blockSize must be 0 or from 16 to 65535",
    ));
  }
  let compression_level = config
    .and_then(|flac| flac.compress_level)
    .unwrap_or(FLAC_DEFAULT_LEVEL);
  if compression_level > 8 {
    return Err(ConfigError::invalid("flac.compressLevel must be 0 to 8"));
  }
  Ok(AudioEncoderCodec::Flac {
    block_size: (block_size > 0).then_some(block_size),
    compression_level,
  })
}

fn aac_format(config: Option<&AacEncoderConfig>) -> AacFormat {
  match config.and_then(|aac| aac.format).unwrap_or_default() {
    AacBitstreamFormat::Aac => AacFormat::Raw,
    AacBitstreamFormat::Adts => AacFormat::Adts,
  }
}

/// Is the decoder configuration one that `isConfigSupported()` says yes to? As
/// in Chrome that leaves out whether the description fits, which `configure()`
/// finds out.
pub fn check_decoder(config: &AudioDecoderConfig) -> Result<(), ConfigError> {
  decoder_settings(config).map(|_| ())
}

/// Settings for a decoder configuration
pub fn resolve_decoder(config: &AudioDecoderConfig) -> Result<AudioDecoderSettings, ConfigError> {
  let settings = decoder_settings(config)?;
  let description = settings.description.as_deref().unwrap_or_default();
  match settings.codec {
    AVCodecID::Flac | AVCodecID::Vorbis if description.is_empty() => {
      Err(ConfigError::unsupported(format!(
        "{:?} needs a description with its stream headers",
        settings.codec
      )))
    }
    AVCodecID::Opus if !description.is_empty() && OpusHead::parse(description).is_none() => Err(
      ConfigError::unsupported("The Opus description is not an identification header"),
    ),
    AVCodecID::Opus if settings.channels > 2 && description.is_empty() => Err(
      ConfigError::unsupported("Opus with more than 2 channels needs a description"),
    ),
    _ => Ok(settings),
  }
}

fn decoder_settings(config: &AudioDecoderConfig) -> Result<AudioDecoderSettings, ConfigError> {
  let format = Format::validate(
    config.codec.as_deref(),
    config.sample_rate,
    config.number_of_channels,
  )?;
  if config.description_detached {
    return Err(ConfigError::invalid(
      "Invalid config; description is detached.",
    ));
  }
  let codec = format.supported_codec()?;
  if let AudioCodec::Aac { object_type } = codec
    && !object_type::is_decodable(object_type)
  {
    return Err(ConfigError::unsupported(format!(
      "AAC object type {object_type} cannot be decoded"
    )));
  }
  if !AudioDecoderSettings::is_codec_available(codec.id()) {
    return Err(ConfigError::unsupported(format!(
      "This build has no {codec:?} decoder"
    )));
  }
  Ok(AudioDecoderSettings {
    codec: codec.id(),
    sample_rate: format.sample_rate,
    channels: format.channels,
    description: config.description.clone(),
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn encoder(codec: &str) -> AudioEncoderConfig {
    AudioEncoderConfig {
      codec: Some(codec.into()),
      sample_rate: Some(48_000.0),
      number_of_channels: Some(2),
      bitrate: None,
      bitrate_mode: None,
      opus: None,
      aac: None,
      flac: None,
      conversion_error: None,
    }
  }

  fn decoder(codec: &str, channels: u32, description: Option<&[u8]>) -> AudioDecoderConfig {
    AudioDecoderConfig {
      codec: Some(codec.into()),
      sample_rate: Some(48_000.0),
      number_of_channels: Some(channels),
      description: description.map(<[u8]>::to_vec),
      description_detached: false,
    }
  }

  fn is_invalid<T>(result: Result<T, ConfigError>) -> bool {
    matches!(result, Err(ConfigError::Invalid(_)))
  }

  fn is_unsupported<T>(result: Result<T, ConfigError>) -> bool {
    matches!(result, Err(ConfigError::Unsupported(_)))
  }

  #[test]
  fn aac_strings() {
    let object_type = |codec| match AudioCodec::parse(codec) {
      Some(AudioCodec::Aac { object_type }) => Some(object_type),
      _ => None,
    };
    for codec in ["mp4a.40.2", "mp4a.40.02", "MP4A.40.2", "mp4a.67", "aac"] {
      assert_eq!(object_type(codec), Some(2), "{codec}");
      assert!(resolve_encoder(&encoder(codec)).is_ok(), "{codec}");
    }
    for codec in ["mp4a.40.5", "mp4a.40.05", "mp4a.40.29", "mp4a.40.42"] {
      assert!(is_unsupported(resolve_encoder(&encoder(codec))), "{codec}");
      assert!(resolve_decoder(&decoder(codec, 2, None)).is_ok(), "{codec}");
    }
    for codec in [
      "mp4a.40.",
      "mp4a.40.+2",
      "mp4a.40.2.1",
      "mp4a.40x",
      "mp4a.FF.9",
    ] {
      assert_eq!(object_type(codec), None, "{codec}");
      assert!(is_unsupported(resolve_encoder(&encoder(codec))), "{codec}");
    }
    assert!(is_unsupported(resolve_decoder(&decoder(
      "mp4a.40.3",
      2,
      None
    ))));
  }

  #[test]
  fn numbers_out_of_range() {
    for sample_rate in [0.0, 0.5, -1.0, f64::NAN, f64::INFINITY, 1e10] {
      let mut config = encoder("opus");
      config.sample_rate = Some(sample_rate);
      assert!(is_invalid(resolve_encoder(&config)), "{sample_rate}");
    }
    for sample_rate in [1.0, 1e7] {
      let mut config = encoder("opus");
      config.sample_rate = Some(sample_rate);
      assert!(is_unsupported(resolve_encoder(&config)), "{sample_rate}");
    }
    for bitrate in [0.0, -1.0, f64::NAN, 1.0, 6e9] {
      let mut config = encoder("opus");
      config.bitrate = Some(bitrate);
      assert!(is_invalid(resolve_encoder(&config)), "{bitrate}");
    }
    let mut config = encoder("opus");
    config.number_of_channels = Some(1024);
    assert!(is_unsupported(resolve_encoder(&config)));
  }

  #[test]
  fn opus_options() {
    let with = |change: fn(&mut OpusEncoderConfig)| {
      let mut opus = OpusEncoderConfig::default();
      change(&mut opus);
      let mut config = encoder("opus");
      config.opus = Some(opus);
      config
    };
    for config in [
      with(|opus| opus.complexity = Some(11)),
      with(|opus| opus.packetlossperc = Some(101)),
      with(|opus| opus.frame_duration = Some(2_499.0)),
      with(|opus| opus.frame_duration = Some(3_000.0)),
      with(|opus| opus.frame_duration = Some(2_500.5)),
      with(|opus| opus.frame_duration = Some(122_500.0)),
      with(|opus| opus.frame_duration = Some(f64::NAN)),
    ] {
      assert!(is_invalid(resolve_encoder(&config)), "{config:?}");
      // Another codec does not look at them
      let other = AudioEncoderConfig {
        codec: Some("mp4a.40.2".into()),
        ..config
      };
      assert!(resolve_encoder(&other).is_ok());
    }
    let settings = resolve_encoder(&with(|opus| opus.frame_duration = Some(7_500.0))).unwrap();
    let AudioEncoderCodec::Opus(opus) = settings.codec else {
      panic!("{settings:?}");
    };
    assert_eq!(opus.frame_duration, 7_500);
    assert_eq!(opus.complexity, OPUS_DEFAULT_COMPLEXITY);
  }

  #[test]
  fn flac_options() {
    let with = |block_size, compress_level| {
      let mut config = encoder("flac");
      config.flac = Some(FlacEncoderConfig {
        block_size,
        compress_level,
      });
      resolve_encoder(&config)
    };
    assert_eq!(
      with(Some(512), Some(8)).unwrap().codec,
      AudioEncoderCodec::Flac {
        block_size: Some(512),
        compression_level: 8,
      }
    );
    assert_eq!(
      with(Some(0), None).unwrap().codec,
      AudioEncoderCodec::Flac {
        block_size: None,
        compression_level: 5,
      }
    );
    assert!(is_invalid(with(Some(15), None)));
    assert!(is_invalid(with(Some(65_536), None)));
    assert!(is_invalid(with(None, Some(9))));
  }

  #[test]
  fn constant_bitrate_is_for_codecs_that_keep_it() {
    for (codec, supported) in [
      ("opus", true),
      ("mp3", true),
      ("vorbis", true),
      ("ac-3", true),
      ("pcm-s16", true),
      ("mp4a.40.2", false),
      ("flac", false),
      ("alac", false),
    ] {
      let mut config = encoder(codec);
      config.bitrate_mode = Some(BitrateMode::Constant);
      let settings = resolve_encoder(&config);
      assert_eq!(settings.is_ok(), supported, "{codec}");
      assert_eq!(is_unsupported(settings), !supported, "{codec}");
    }
  }

  #[test]
  fn descriptions_are_judged_by_configure_only() {
    let head = b"OpusHead\x01\x03\x38\x01\x80\xbb\x00\x00\x00\x00\x01\x02\x01\x00\x02\x01";
    let refused = [
      decoder("flac", 2, None),
      decoder("vorbis", 2, Some(&[])),
      decoder("opus", 3, None),
      decoder("opus", 2, Some(b"OpusHead\x01")),
    ];
    for config in refused {
      assert_eq!(check_decoder(&config), Ok(()));
      assert!(is_unsupported(resolve_decoder(&config)));
    }
    assert!(resolve_decoder(&decoder("opus", 3, Some(head))).is_ok());
    assert!(resolve_decoder(&decoder("opus", 2, None)).is_ok());

    let mut detached = decoder("opus", 2, None);
    detached.description_detached = true;
    assert!(is_invalid(check_decoder(&detached)));
  }

  #[test]
  fn every_registered_codec_has_a_decoder() {
    for codec in [
      "opus", "vorbis", "mp3", "mp4a.69", "mp4a.6B", "flac", "alac", "ac-3", "ulaw", "alaw",
      "pcm-u8", "pcm-s16", "pcm-s24", "pcm-s32", "pcm-f32",
    ] {
      assert_eq!(check_decoder(&decoder(codec, 2, None)), Ok(()), "{codec}");
    }
    for codec in [
      "bogus",
      "  mp3  ",
      "opus.123",
      "vp8",
      "audio/webm; codecs=\"opus\"",
    ] {
      assert!(
        is_unsupported(check_decoder(&decoder(codec, 2, None))),
        "{codec}"
      );
    }
    for codec in ["", " "] {
      assert!(is_invalid(check_decoder(&decoder(codec, 2, None))));
    }
  }
}
