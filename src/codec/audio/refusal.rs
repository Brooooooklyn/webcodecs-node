//! Which option of a configuration a codec refuses, and what it takes instead
//!
//! FFmpeg answers most mistakes with "Invalid argument". The codec itself knows its limits, so
//! this asks it: it tries other values of one option after the other until the codec opens.

use super::decoder::AudioDecoderSettings;
use super::encoder::AudioEncoderSettings;
use super::{MAX_CHANNELS, SAMPLE_RATES};
use crate::codec::CodecError;
use crate::ffi::AVCodecID;

/// Why the encoder did not open with `settings`, in words for the user
pub fn explain_encoder(settings: &AudioEncoderSettings, error: CodecError) -> String {
  if let CodecError::InvalidConfig(message) = error {
    return message;
  }
  let codec = settings.codec.name();
  let opens_with = |change: &dyn Fn(&mut AudioEncoderSettings)| {
    let mut other = settings.clone();
    change(&mut other);
    other.open().is_ok()
  };

  let rate = settings.sample_rate;
  let rates = settings.encoder_sample_rates();
  if !rates.is_empty() && !rates.contains(&settings.encoder_input().sample_rate) {
    let rates = one_of(rates);
    return format!("sampleRate must be {rates} for {codec}, not {rate}");
  }
  let bitrate = settings.bitrate as u32;
  let limit = nearest_limit(bitrate, 500, i32::MAX as u32, |bitrate| {
    opens_with(&|other| other.bitrate = u64::from(bitrate))
  });
  if let Some(limit) = limit {
    return format!(
      "bitrate must be {limit} for {codec} with this sampleRate and numberOfChannels, not {bitrate}"
    );
  }
  let channels: Vec<u32> = (1..=MAX_CHANNELS)
    .filter(|channels| opens_with(&|other| other.channels = *channels))
    .collect();
  if !channels.is_empty() {
    let (channels, given) = (one_of(channels), settings.channels);
    return format!("numberOfChannels must be {channels} for {codec}, not {given}");
  }
  let limit = nearest_limit(rate, *SAMPLE_RATES.start(), *SAMPLE_RATES.end(), |rate| {
    opens_with(&|other| other.sample_rate = rate)
  });
  match limit {
    Some(limit) => format!("sampleRate must be {limit} for {codec}, not {rate}"),
    None => format!(
      "{codec} cannot have this combination of sampleRate, numberOfChannels and bitrate: {error}"
    ),
  }
}

/// Why the decoder did not open with `settings`, in words for the user
pub fn explain_decoder(settings: &AudioDecoderSettings, error: CodecError) -> String {
  let bare = AudioDecoderSettings {
    description: None,
    ..settings.clone()
  };
  if settings.needs_description() || bare.open().is_ok() {
    let expected = match settings.codec {
      AVCodecID::Aac => "an AudioSpecificConfig",
      AVCodecID::Alac => "an ALAC magic cookie",
      AVCodecID::Flac => "the bytes 'fLaC' and a STREAMINFO block",
      AVCodecID::Opus => "an Opus identification header",
      AVCodecID::Vorbis => "the three Vorbis headers with Xiph lacing",
      _ => "what the decoder takes",
    };
    return format!("description is not {expected}: {error}");
  }
  let (codec, rate) = (settings.codec_name(), settings.sample_rate);
  let limit = nearest_limit(rate, *SAMPLE_RATES.start(), *SAMPLE_RATES.end(), |rate| {
    let other = AudioDecoderSettings {
      sample_rate: rate,
      ..bare.clone()
    };
    other.open().is_ok()
  });
  match limit {
    Some(limit) => format!("sampleRate must be {limit} for {codec}, not {rate}"),
    None => format!("the {codec} decoder does not take this configuration: {error}"),
  }
}

/// The accepted value next to a refused one, as "at least" or "at most" that value. None when no
/// value in between `lowest` and `highest` is accepted.
fn nearest_limit(
  refused: u32,
  lowest: u32,
  highest: u32,
  accepts: impl Fn(u32) -> bool,
) -> Option<String> {
  let distance = |value: u32| (f64::from(value) / f64::from(refused.max(1))).ln().abs();
  let steps = |value: &u32| {
    value
      .checked_add(value / 4)
      .filter(|value| *value < highest)
  };
  let mut candidates: Vec<u32> = std::iter::successors(Some(lowest), steps).collect();
  candidates.push(highest);
  candidates.sort_by(|a, b| distance(*a).total_cmp(&distance(*b)));
  let mut accepted = candidates.into_iter().find(|value| accepts(*value))?;
  let mut refused = refused;
  while accepted.abs_diff(refused) > 1 {
    let middle = accepted.midpoint(refused);
    if accepts(middle) {
      accepted = middle;
    } else {
      refused = middle;
    }
  }
  let side = if accepted > refused {
    "at least"
  } else {
    "at most"
  };
  Some(format!("{side} {accepted}"))
}

/// "1 to 6 or 8" for these numbers
fn one_of(mut numbers: Vec<u32>) -> String {
  numbers.sort_unstable();
  let mut words: Vec<String> = numbers
    .chunk_by(|a, b| a + 1 == *b)
    .flat_map(|run| match run {
      [first, _, .., last] => vec![format!("{first} to {last}")],
      _ => run.iter().map(u32::to_string).collect(),
    })
    .collect();
  let last = words.pop().unwrap_or_default();
  if words.is_empty() {
    return last;
  }
  format!("{} or {last}", words.join(", "))
}

#[cfg(test)]
mod tests {
  use super::super::{AacFormat, AudioEncoderCodec};
  use super::*;

  fn refusal(codec: AudioEncoderCodec, sample_rate: u32, channels: u32, bitrate: u64) -> String {
    let settings = AudioEncoderSettings {
      codec,
      sample_rate,
      channels,
      bitrate,
      constant_bitrate: false,
      high_depth: false,
    };
    let error = settings.open().err().expect("a refusal");
    explain_encoder(&settings, error)
  }

  #[test]
  fn numbers_become_runs() {
    assert_eq!(one_of(vec![8, 1, 3, 2]), "1 to 3 or 8");
    assert_eq!(
      one_of(vec![44_100, 32_000, 48_000]),
      "32000, 44100 or 48000"
    );
    assert_eq!(one_of(vec![1]), "1");
  }

  #[test]
  fn limits_are_found_on_both_sides() {
    let inside = |value: u32| (1_234..=98_765).contains(&value);
    let limit = |refused| nearest_limit(refused, 500, i32::MAX as u32, inside);
    assert_eq!(limit(1).unwrap(), "at least 1234");
    assert_eq!(limit(1_233).unwrap(), "at least 1234");
    assert_eq!(limit(98_766).unwrap(), "at most 98765");
    assert_eq!(limit(i32::MAX as u32).unwrap(), "at most 98765");
    assert_eq!(nearest_limit(7, 500, 600, |_| false), None);
  }

  #[test]
  fn the_option_and_its_values_are_named() {
    assert_eq!(
      refusal(AudioEncoderCodec::Mp3, 96_000, 2, 128_000),
      "sampleRate must be 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100 or 48000 for MP3, \
       not 96000"
    );
    assert_eq!(
      refusal(AudioEncoderCodec::Mp3, 48_000, 6, 128_000),
      "numberOfChannels must be 1 or 2 for MP3, not 6"
    );
    let aac = AudioEncoderCodec::Aac(AacFormat::Raw);
    let message = refusal(aac.clone(), 48_000, 2, 1);
    assert!(
      message.starts_with("bitrate must be at least "),
      "{message}"
    );
    let message = refusal(aac, 50_000, 2, 128_000);
    assert!(
      message.starts_with("sampleRate must be 7350, 8000, "),
      "{message}"
    );
    let message = refusal(AudioEncoderCodec::Vorbis, 384_000, 2, 0);
    assert_eq!(
      message,
      "sampleRate must be at most 200000 for Vorbis, not 384000"
    );
  }
}
