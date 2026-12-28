//! What the muxers are given: their options, the configs of their tracks, and what comes with a
//! chunk.

use crate::codec::muxer::ContainerFormat;
use crate::ffi::AVCodecID;
use crate::webcodecs::bitstream::codec_string::codec_of;
use crate::webcodecs::buffer_source::BufferSource;
use crate::webcodecs::error::failed;
use crate::webcodecs::hevc_sample_entry::HevcSampleEntry;
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, dictionary_arguments, double, enforced_unsigned_long, string,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;

// ============================================================================
// Dictionaries
// ============================================================================

/// Lets napi-rs convert an argument to `$name`. The members are read in the order given here, which
/// has to be alphabetical. Those that are not required may also be null.
macro_rules! muxer_dictionary {
  ($name:ident as $js_name:literal {
    $($member:literal => $field:ident: $kind:ident $convert:expr),* $(,)?
  }) => {
    impl FromDictionary<'_> for $name {
      const NAME: &'static str = $js_name;

      fn read(dictionary: &Dictionary) -> Result<Self> {
        Ok(Self {
          $($field: muxer_dictionary!(@$kind dictionary, $member, $convert),)*
        })
      }
    }
    dictionary_arguments!($name);
  };
  (@required $dictionary:ident, $member:literal, $convert:expr) => {
    $dictionary.require($member, $convert)?
  };
  (@optional $dictionary:ident, $member:literal, $convert:expr) => {
    $dictionary
      .get($member, $crate::webcodecs::webidl::nullable($convert))?
      .flatten()
  };
}
pub(crate) use muxer_dictionary;

/// The bytes of a description. An empty one counts as none.
pub fn description(value: Unknown) -> Result<Vec<u8>> {
  BufferSource::convert(value)?.copy_description()
}

/// `Uint8Array`, which a view of any kind stands for
fn bytes(value: Unknown) -> Result<Vec<u8>> {
  BufferSource::convert(value)?.copy()
}

/// JavaScript-facing metadata type for video chunks
#[napi(object, object_from_js = false)]
#[derive(Default)]
pub struct EncodedVideoChunkMetadataJs {
  /// Decoder configuration from encoder
  pub decoder_config: Option<VideoDecoderConfigJs>,
  /// SVC output metadata
  pub svc: Option<SvcOutputMetadataJs>,
  /// The encoded alpha plane of a VP8 or VP9 chunk, which WebM and MKV files
  /// have next to the picture (BlockAdditions).
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub alpha_side_data: Option<Vec<u8>>,
}

muxer_dictionary!(EncodedVideoChunkMetadataJs as "EncodedVideoChunkMetadata" {
  "alphaSideData" => alpha_side_data: optional bytes,
  "decoderConfig" => decoder_config: optional VideoDecoderConfigJs::convert,
  "svc" => svc: optional SvcOutputMetadataJs::convert,
});

/// JavaScript-facing decoder config type
#[napi(object, object_from_js = false)]
#[derive(Default)]
pub struct VideoDecoderConfigJs {
  /// Codec string
  pub codec: Option<String>,
  /// Codec-specific description
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<Vec<u8>>,
  /// Coded width
  pub coded_width: Option<u32>,
  /// Coded height
  pub coded_height: Option<u32>,
  /// Colour space, written into the container when this comes with the first chunk
  pub color_space: Option<VideoColorSpaceInit>,
  /// With displayAspectHeight the ratio in which the pictures are shown, before they are rotated.
  /// Written into the container when this comes with the first chunk.
  pub display_aspect_width: Option<u32>,
  /// See displayAspectWidth
  pub display_aspect_height: Option<u32>,
  /// Clockwise rotation in degrees (0, 90, 180, 270) that the pictures are shown with, written into
  /// the container when this comes with the first chunk
  pub rotation: Option<f64>,
  /// Whether the pictures are shown mirrored, after the rotation. Written like that.
  pub flip: Option<bool>,
}

muxer_dictionary!(VideoDecoderConfigJs as "VideoDecoderConfig" {
  "codec" => codec: optional string,
  "codedHeight" => coded_height: optional enforced_unsigned_long,
  "codedWidth" => coded_width: optional enforced_unsigned_long,
  "colorSpace" => color_space: optional VideoColorSpaceInit::convert,
  "description" => description: optional description,
  "displayAspectHeight" => display_aspect_height: optional enforced_unsigned_long,
  "displayAspectWidth" => display_aspect_width: optional enforced_unsigned_long,
  "flip" => flip: optional boolean,
  "rotation" => rotation: optional double,
});

/// JavaScript-facing SVC metadata
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct SvcOutputMetadataJs {
  /// Temporal layer ID
  pub temporal_layer_id: Option<u32>,
}

muxer_dictionary!(SvcOutputMetadataJs as "SvcOutputMetadata" {
  "temporalLayerId" => temporal_layer_id: optional enforced_unsigned_long,
});

/// JavaScript-facing metadata type for audio chunks
#[napi(object, object_from_js = false)]
#[derive(Default)]
pub struct EncodedAudioChunkMetadataJs {
  /// Decoder configuration from encoder
  pub decoder_config: Option<AudioDecoderConfigJs>,
}

muxer_dictionary!(EncodedAudioChunkMetadataJs as "EncodedAudioChunkMetadata" {
  "decoderConfig" => decoder_config: optional AudioDecoderConfigJs::convert,
});

/// JavaScript-facing audio decoder config type
#[napi(object, object_from_js = false)]
#[derive(Default)]
pub struct AudioDecoderConfigJs {
  /// Codec string
  pub codec: Option<String>,
  /// Sample rate
  pub sample_rate: Option<u32>,
  /// Number of channels
  pub number_of_channels: Option<u32>,
  /// Codec-specific description
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<Vec<u8>>,
}

muxer_dictionary!(AudioDecoderConfigJs as "AudioDecoderConfig" {
  "codec" => codec: optional string,
  "description" => description: optional description,
  "numberOfChannels" => number_of_channels: optional enforced_unsigned_long,
  "sampleRate" => sample_rate: optional enforced_unsigned_long,
});

/// Streaming mode options for muxers
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct StreamingMuxerOptions {
  /// Maximum bytes returned by each streaming read (default: 256KB).
  /// Muxer writes are queued without blocking the JavaScript consumer.
  pub buffer_capacity: Option<u32>,
}

muxer_dictionary!(StreamingMuxerOptions as "StreamingMuxerOptions" {
  "bufferCapacity" => buffer_capacity: optional enforced_unsigned_long,
});

/// Options of a muxer, from the options of any of the classes
#[derive(Default)]
pub struct MuxerOptions {
  /// MP4: put the `moov` atom before the media data
  pub fast_start: bool,
  /// MP4: write fragments
  pub fragmented: bool,
  /// WebM and Matroska: write without seeking back
  pub live: bool,
  /// Stream the output instead of returning it from `finalize()`
  pub streaming: Option<StreamingMuxerOptions>,
}

/// Configuration of a video track, from the configuration of any of the classes
pub struct VideoTrackConfig {
  pub codec: String,
  pub width: u32,
  pub height: u32,
  pub framerate: Option<f64>,
  pub description: Option<Vec<u8>>,
  /// Whether the chunks carry an alpha channel (VP8 and VP9)
  pub alpha: bool,
  /// HEVC sample-entry override (MP4 only)
  pub hevc_sample_entry: HevcSampleEntry,
}

/// Configuration of an audio track, from the configuration of any of the classes
pub struct AudioTrackConfig {
  pub codec: String,
  pub sample_rate: u32,
  pub number_of_channels: u32,
  pub description: Option<Vec<u8>>,
}

// ============================================================================
// Codecs of the containers
// ============================================================================

/// Parse the codec string of a video track that `format` can hold.
pub fn video_codec_id(format: ContainerFormat, codec: &str) -> Result<AVCodecID> {
  let codec_id = codec_of(codec).ok_or_else(|| failed(format!("Invalid codec string: {codec}")))?;
  match (format, codec_id) {
    (ContainerFormat::Mp4, AVCodecID::H264 | AVCodecID::Hevc | AVCodecID::Av1)
    | (ContainerFormat::WebM, AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1)
    | (ContainerFormat::Mkv, _) => Ok(codec_id),
    (ContainerFormat::Mp4, AVCodecID::Vp8 | AVCodecID::Vp9) => Err(failed(format!(
      "VP8/VP9 are not supported in MP4 container. Use WebM or MKV instead: {codec}"
    ))),
    (ContainerFormat::Mp4, _) => Err(failed(format!(
      "Unsupported MP4 video codec: {codec}. MP4 supports H.264, HEVC, and AV1."
    ))),
    (ContainerFormat::WebM, _) => Err(failed(format!(
      "Unsupported WebM video codec: {codec}. WebM supports VP8, VP9, and AV1."
    ))),
  }
}

/// Parse the codec string of an audio track that `format` can hold.
pub fn audio_codec_id(format: ContainerFormat, codec: &str) -> Result<AVCodecID> {
  let codec_id = match codec.to_lowercase().as_str() {
    // MPEG-4 names for MPEG-2 and MPEG-1 audio layer 3
    "mp4a.69" | "mp4a.6b" => Some(AVCodecID::Mp3),
    "aac" => Some(AVCodecID::Aac),
    codec if codec.starts_with("mp4a") => Some(AVCodecID::Aac),
    codec if codec.starts_with("mp3") => Some(AVCodecID::Mp3),
    "opus" => Some(AVCodecID::Opus),
    "flac" => Some(AVCodecID::Flac),
    "vorbis" => Some(AVCodecID::Vorbis),
    "alac" => Some(AVCodecID::Alac),
    "ac3" | "ac-3" => Some(AVCodecID::Ac3),
    "pcm-u8" => Some(AVCodecID::PcmU8),
    "pcm" | "pcm-s16" => Some(AVCodecID::PcmS16le),
    "pcm-s24" => Some(AVCodecID::PcmS24le),
    "pcm-s32" => Some(AVCodecID::PcmS32le),
    "pcm-f32" => Some(AVCodecID::PcmF32le),
    "ulaw" => Some(AVCodecID::PcmMulaw),
    "alaw" => Some(AVCodecID::PcmAlaw),
    _ => None,
  };
  match (format, codec_id) {
    (
      ContainerFormat::Mp4,
      Some(codec_id @ (AVCodecID::Aac | AVCodecID::Opus | AVCodecID::Mp3 | AVCodecID::Flac)),
    )
    | (ContainerFormat::WebM, Some(codec_id @ (AVCodecID::Opus | AVCodecID::Vorbis)))
    | (ContainerFormat::Mkv, Some(codec_id)) => Ok(codec_id),
    (ContainerFormat::Mp4, Some(AVCodecID::Vorbis)) => Err(failed(
      "Vorbis is not supported in MP4 container. Use WebM or MKV instead",
    )),
    (ContainerFormat::Mp4, _) if codec.to_lowercase().starts_with("pcm") => Err(failed(
      "PCM audio is not supported in MP4 container. Use MKV or WAV instead",
    )),
    (ContainerFormat::Mp4, _) => Err(failed(format!(
      "Unsupported MP4 audio codec: {codec}. MP4 supports AAC, Opus, MP3, and FLAC."
    ))),
    (ContainerFormat::WebM, _) => Err(failed(format!(
      "Unsupported WebM audio codec: {codec}. WebM supports Opus and Vorbis."
    ))),
    (ContainerFormat::Mkv, None) => Err(failed(format!(
      "Unsupported MKV audio codec: {codec}. MKV supports AAC, Opus, MP3, FLAC, Vorbis, ALAC, AC-3, and PCM with ulaw and alaw."
    ))),
  }
}

/// Check what an audio track config says besides the codec. Players and FFmpeg fail much later.
pub fn check_audio_config(
  format: ContainerFormat,
  codec_id: AVCodecID,
  config: &AudioTrackConfig,
) -> Result<()> {
  // MPEG-2.5, MPEG-2 and MPEG-1. AC-3 has the rates of MPEG-1.
  const RATES: &[u32] = &[
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
  ];
  let AudioTrackConfig {
    codec,
    sample_rate,
    number_of_channels: channels,
    ..
  } = config;
  let (name, rates, max_channels) = match codec_id {
    AVCodecID::Mp3 if format == ContainerFormat::Mp4 => ("MP3 in MP4", &RATES[3..], 2),
    AVCodecID::Mp3 => ("MP3", RATES, 2),
    AVCodecID::Ac3 => ("AC-3", &RATES[6..], 6),
    AVCodecID::Flac | AVCodecID::Alac => (codec.as_str(), &[][..], 8),
    _ => (codec.as_str(), &[][..], 255),
  };
  if !(1..=i32::MAX as u32).contains(sample_rate) {
    return Err(failed(format!("Invalid sample rate: {sample_rate}")));
  }
  if !rates.is_empty() && !rates.contains(sample_rate) {
    let rates: Vec<String> = rates.iter().map(u32::to_string).collect();
    return Err(failed(format!(
      "Invalid sample rate: {sample_rate}. sampleRate of {name} is one of {}",
      rates.join(", ")
    )));
  }
  if !(1..=max_channels).contains(channels) {
    return Err(failed(format!(
      "Invalid number of channels: {channels}. numberOfChannels of {name} is 1 to {max_channels}"
    )));
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn video_codecs_of_each_container() {
    use ContainerFormat::*;
    let cases = [
      ("avc1.42001E", AVCodecID::H264, [true, false, true]),
      ("hev1.1.6.L93.B0", AVCodecID::Hevc, [true, false, true]),
      ("av01.0.04M.08", AVCodecID::Av1, [true, true, true]),
      ("vp8", AVCodecID::Vp8, [false, true, true]),
      ("vp9", AVCodecID::Vp9, [false, true, true]),
      ("vp09.00.10.08", AVCodecID::Vp9, [false, true, true]),
    ];
    for (codec, codec_id, supported) in cases {
      for (format, supported) in [Mp4, WebM, Mkv].into_iter().zip(supported) {
        let result = video_codec_id(format, codec);
        assert_eq!(
          result.ok(),
          supported.then_some(codec_id),
          "{format:?} {codec}"
        );
      }
    }
    assert!(video_codec_id(Mkv, "nonsense").is_err());
  }

  #[test]
  fn audio_codecs_of_each_container() {
    use ContainerFormat::*;
    let cases = [
      ("mp4a.40.2", AVCodecID::Aac, [true, false, true]),
      ("mp4a.6B", AVCodecID::Mp3, [true, false, true]),
      ("mp3", AVCodecID::Mp3, [true, false, true]),
      ("opus", AVCodecID::Opus, [true, true, true]),
      ("vorbis", AVCodecID::Vorbis, [false, true, true]),
      ("flac", AVCodecID::Flac, [true, false, true]),
      ("ac-3", AVCodecID::Ac3, [false, false, true]),
      ("alac", AVCodecID::Alac, [false, false, true]),
      ("pcm-u8", AVCodecID::PcmU8, [false, false, true]),
      ("pcm-s16", AVCodecID::PcmS16le, [false, false, true]),
      ("pcm-s24", AVCodecID::PcmS24le, [false, false, true]),
      ("pcm-s32", AVCodecID::PcmS32le, [false, false, true]),
      ("pcm-f32", AVCodecID::PcmF32le, [false, false, true]),
      ("ulaw", AVCodecID::PcmMulaw, [false, false, true]),
      ("alaw", AVCodecID::PcmAlaw, [false, false, true]),
    ];
    for (codec, codec_id, supported) in cases {
      for (format, supported) in [Mp4, WebM, Mkv].into_iter().zip(supported) {
        let result = audio_codec_id(format, codec);
        assert_eq!(
          result.ok(),
          supported.then_some(codec_id),
          "{format:?} {codec}"
        );
      }
    }
    for codec in ["pcm-s8", "", "aacx"] {
      assert!(audio_codec_id(Mkv, codec).is_err(), "{codec}");
    }
  }

  #[test]
  fn sample_rates_and_channels_of_each_codec() {
    use ContainerFormat::*;
    for (format, codec, sample_rate, number_of_channels, expected) in [
      (Mp4, "mp3", 44_100, 2, Ok(())),
      (Mp4, "mp3", 8_000, 2, Err("16000, 22050, 24000")),
      (Mkv, "mp3", 8_000, 2, Ok(())),
      (Mkv, "mp3", 12_345, 2, Err("8000, 11025, 12000")),
      (Mp4, "mp3", 48_000, 3, Err("MP3 in MP4 is 1 to 2")),
      (Mkv, "ac-3", 22_050, 2, Err("32000, 44100, 48000")),
      (Mp4, "flac", 192_000, 9, Err("flac is 1 to 8")),
      (Mp4, "opus", 48_000, 0, Err("Invalid number of channels: 0")),
      (Mp4, "mp4a.40.2", 0, 2, Err("Invalid sample rate: 0")),
      (WebM, "opus", 12_345, 255, Ok(())),
    ] {
      let config = AudioTrackConfig {
        codec: codec.to_string(),
        sample_rate,
        number_of_channels,
        description: None,
      };
      let codec_id = audio_codec_id(format, codec).unwrap();
      let result = check_audio_config(format, codec_id, &config).map_err(|error| error.reason);
      match (result, expected) {
        (Ok(()), Ok(())) => {}
        (Err(error), Err(part)) if error.contains(part) => {}
        (result, _) => panic!("{format:?} {codec} {sample_rate}: {result:?}"),
      }
    }
  }
}
