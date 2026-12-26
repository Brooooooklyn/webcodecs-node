//! Audio sessions on top of `CodecContext`
//!
//! A session owns one FFmpeg codec and the state that decides what every chunk
//! or decoded frame contains and when it plays: sample conversion, framing,
//! encoder delay and timestamps. The WebCodecs classes only configure sessions,
//! feed them and deliver what they return.

pub mod aac;
mod decoder;
mod encoder;
mod mp3;
mod options;
mod opus;
mod refusal;

pub use decoder::{AudioDecoderSession, AudioDecoderSettings, DecodedAudio};
pub use encoder::{
  AacFormat, AudioEncoderCodec, AudioEncoderSession, AudioEncoderSettings, EncodedAudio,
  OpusApplication, OpusEncoderSettings, OpusSignal, PcmFormat, flac_stream_header,
};
pub use opus::OpusHead;
pub use refusal::{explain_decoder, explain_encoder};

/// Chrome's limit (media/base/limits.h)
pub const MAX_CHANNELS: u32 = 32;

/// The rates of configurations and of the audio itself: Chrome's limits (media/base/limits.h).
/// Far below them a few samples last for hours.
pub const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 3_000..=768_000;

/// The length of `samples` in microseconds, rounded down like Chrome's
/// AudioTimestampHelper
fn samples_to_us(samples: i64, sample_rate: u32) -> i64 {
  let microseconds = (samples as i128 * 1_000_000).div_euclid(sample_rate.max(1) as i128);
  microseconds.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Channel order the FFmpeg encoder expects for a channel count, where it is
/// not FFmpeg's default order for that count
mod layout {
  const FRONT_LEFT: u64 = 1 << 0;
  const FRONT_RIGHT: u64 = 1 << 1;
  const FRONT_CENTER: u64 = 1 << 2;
  const LOW_FREQUENCY: u64 = 1 << 3;
  const BACK_LEFT: u64 = 1 << 4;
  const BACK_RIGHT: u64 = 1 << 5;
  const FRONT_LEFT_OF_CENTER: u64 = 1 << 6;
  const FRONT_RIGHT_OF_CENTER: u64 = 1 << 7;
  const BACK_CENTER: u64 = 1 << 8;
  const SIDE_LEFT: u64 = 1 << 9;
  const SIDE_RIGHT: u64 = 1 << 10;

  const STEREO: u64 = FRONT_LEFT | FRONT_RIGHT;

  /// Front left, right and center
  pub const SURROUND: u64 = STEREO | FRONT_CENTER;
  /// Surround plus a back center
  pub const FOUR_POINT_ZERO: u64 = SURROUND | BACK_CENTER;
  /// Front and back pairs
  pub const QUAD: u64 = STEREO | BACK_LEFT | BACK_RIGHT;
  pub const FIVE_POINT_ZERO_BACK: u64 = SURROUND | BACK_LEFT | BACK_RIGHT;
  pub const FIVE_POINT_ONE_BACK: u64 = FIVE_POINT_ZERO_BACK | LOW_FREQUENCY;
  /// 5.1 with side speakers plus a back center (Vorbis order for 7 channels)
  pub const SIX_POINT_ONE: u64 = SURROUND | LOW_FREQUENCY | SIDE_LEFT | SIDE_RIGHT | BACK_CENTER;
  /// 5.1 with back speakers plus a back center (ALAC order for 7 channels)
  pub const SIX_POINT_ONE_BACK: u64 = FIVE_POINT_ONE_BACK | BACK_CENTER;
  /// The only order ALAC has for 8 channels
  pub const SEVEN_POINT_ONE_WIDE: u64 =
    FIVE_POINT_ONE_BACK | FRONT_LEFT_OF_CENTER | FRONT_RIGHT_OF_CENTER;
}

#[cfg(test)]
mod tests {
  use super::samples_to_us;

  #[test]
  fn durations_round_down() {
    assert_eq!(samples_to_us(960, 48_000), 20_000);
    assert_eq!(samples_to_us(1024, 48_000), 21_333);
    assert_eq!(samples_to_us(-1, 48_000), -21);
    assert_eq!(samples_to_us(i64::MAX, 1), i64::MAX);
  }
}
