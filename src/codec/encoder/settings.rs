//! A fully resolved encoder configuration.

use crate::ffi::{
  AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic, AVPixelFormat,
  AVRational,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
  H264,
  Hevc,
  Vp8,
  Vp9,
  Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chroma {
  Yuv420,
  Yuv422,
  Yuv444,
}

/// Rates are in bits per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
  Constant(u32),
  Variable(u32),
  /// Every frame brings its own quantizer.
  Quantizer,
}

impl RateControl {
  pub fn bit_rate(self) -> Option<u32> {
    match self {
      Self::Constant(rate) | Self::Variable(rate) => Some(rate),
      Self::Quantizer => None,
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentHint {
  #[default]
  Camera,
  Screen,
}

/// Everything an encoder needs to know, except the colour space, which comes with the frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEncoderSettings {
  pub codec: VideoCodec,
  /// profile_idc of H.264, general_profile_idc of HEVC, the profile number of VP9 and AV1.
  pub profile: u8,
  /// level_idc of H.264, general_level_idc of HEVC. The levels of the other codecs do not
  /// restrict anything an encoder writes.
  pub level: Option<u8>,
  /// H.264 level 1b shares level_idc 11 with level 1.1; HEVC has a main and a high tier.
  pub level_variant: LevelVariant,
  pub width: u32,
  pub height: u32,
  pub bit_depth: u8,
  pub chroma: Chroma,
  pub alpha: bool,
  /// `None` when the configuration has no frame rate.
  pub frame_rate: Option<AVRational>,
  pub rate_control: RateControl,
  pub realtime: bool,
  /// Number of temporal layers, 1 to 3.
  pub temporal_layers: u8,
  pub content: ContentHint,
  /// Put the parameter sets into the extradata instead of the key frames.
  pub global_header: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LevelVariant {
  #[default]
  Normal,
  H264Level1b,
  HevcHighTier,
}

pub const DEFAULT_FRAME_RATE: AVRational = AVRational::new(30, 1);

/// Rate control buffers hold two seconds, so a longer frame has no larger budget, and libvpx
/// refuses frames of an hour.
pub const LONGEST_FRAME_SECONDS: i32 = 10;

impl VideoEncoderSettings {
  pub fn frame_rate_or_default(&self) -> AVRational {
    self.frame_rate.unwrap_or(DEFAULT_FRAME_RATE)
  }

  /// The frame rate an encoder is told.
  pub fn encoder_frame_rate(&self) -> AVRational {
    let rate = self.frame_rate_or_default();
    let slowest = AVRational::new(1, LONGEST_FRAME_SECONDS);
    if rate.as_f64() < slowest.as_f64() {
      slowest
    } else {
      rate
    }
  }

  /// The planar format the encoder works in.
  pub fn pixel_format(&self) -> AVPixelFormat {
    use Chroma::{Yuv420, Yuv422, Yuv444};
    match (self.chroma, self.bit_depth, self.alpha) {
      (Yuv420, 8, false) => AVPixelFormat::Yuv420p,
      (Yuv420, 8, true) => AVPixelFormat::Yuva420p,
      (Yuv420, 10, false) => AVPixelFormat::Yuv420p10le,
      (Yuv420, 10, true) => AVPixelFormat::Yuva420p10le,
      (Yuv420, 12, false) => AVPixelFormat::Yuv420p12le,
      (Yuv422, 8, false) => AVPixelFormat::Yuv422p,
      (Yuv422, 10, false) => AVPixelFormat::Yuv422p10le,
      (Yuv422, 12, false) => AVPixelFormat::Yuv422p12le,
      (Yuv444, 8, false) => AVPixelFormat::Yuv444p,
      (Yuv444, 10, false) => AVPixelFormat::Yuv444p10le,
      (Yuv444, 12, false) => AVPixelFormat::Yuv444p12le,
      _ => AVPixelFormat::None,
    }
  }

  /// Each frame must come out before the next one goes in. Besides realtime mode this covers
  /// layers, whose pattern allows no reordering, and per-frame quantizers, which lookahead
  /// and B-frames would redistribute.
  pub fn is_low_delay(&self) -> bool {
    self.realtime || self.temporal_layers > 1 || self.rate_control == RateControl::Quantizer
  }

  /// Key frames only when asked for. Realtime links cannot afford periodic ones, and a key
  /// frame inside a layer pattern would make an upper layer undroppable.
  pub fn has_open_ended_gop(&self) -> bool {
    self.realtime || self.temporal_layers > 1
  }

  /// Whether the encoder is told to hold a constant rate. The variable modes of libvpx and libaom
  /// miss the rate of a stream with layers by a factor of up to eight.
  pub fn holds_rate(&self) -> bool {
    matches!(self.rate_control, RateControl::Constant(_))
      || (matches!(self.rate_control, RateControl::Variable(_)) && self.temporal_layers > 1)
  }

  /// Hardware encoders are only used for what all of them do the same way.
  pub fn fits_hardware(&self) -> bool {
    self.bit_depth == 8
      && self.chroma == Chroma::Yuv420
      && !self.alpha
      && self.temporal_layers == 1
      && self.rate_control != RateControl::Quantizer
  }

  /// Whether going from `self` to `next` needs nothing but new rate control numbers.
  pub fn differs_only_in_rate(&self, next: &Self) -> bool {
    use RateControl::{Constant, Quantizer, Variable};
    let same_mode = matches!(
      (self.rate_control, next.rate_control),
      (Constant(_), Constant(_)) | (Variable(_), Variable(_)) | (Quantizer, Quantizer)
    );
    let with_rate = Self {
      rate_control: next.rate_control,
      frame_rate: next.frame_rate,
      ..self.clone()
    };
    same_mode && with_rate == *next
  }

  /// Whether nothing changes from `self` to `next` that the application would expect to find in the
  /// description of the stream.
  pub fn describes_same_stream(&self, next: &Self) -> bool {
    let with_next = Self {
      rate_control: next.rate_control,
      realtime: next.realtime,
      content: next.content,
      ..self.clone()
    };
    with_next == *next
  }

  /// Encoder threads by picture size, as in Chromium's software encoders. More threads than
  /// this only spin.
  pub fn thread_count(&self, cores: usize) -> usize {
    let area = u64::from(self.width) * u64::from(self.height);
    let wanted = match area {
      a if a >= 3840 * 2160 => 16,
      a if a >= 1920 * 1080 => 8,
      a if a >= 1280 * 720 => 4,
      a if a >= 640 * 480 => 2,
      _ => 1,
    };
    wanted.min(cores.max(1))
  }

  /// Bit rate for a configuration without one: 2 Mbit/s at 720p30, scaled by the pixel rate.
  pub fn default_bitrate(width: u32, height: u32, frame_rate: AVRational) -> u32 {
    let area = f64::from(width) * f64::from(height);
    let rate = 2_000_000.0 * (area / (1280.0 * 720.0)) * (frame_rate.as_f64() / 30.0);
    rate.clamp(10_000.0, f64::from(i32::MAX)) as u32
  }
}

/// The colour description of a stream or frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorTags {
  pub primaries: AVColorPrimaries,
  pub transfer: AVColorTransferCharacteristic,
  pub matrix: AVColorSpace,
  pub range: AVColorRange,
}

impl ColorTags {
  /// How an RGB picture with these tags is described after its conversion to YUV: limited
  /// range, with the matrix that belongs to its primaries.
  pub fn after_rgb_conversion(self) -> Self {
    let matrix = match self.primaries {
      AVColorPrimaries::Bt2020 => AVColorSpace::Bt2020Ncl,
      AVColorPrimaries::Smpte170m | AVColorPrimaries::Bt470bg => AVColorSpace::Smpte170m,
      _ => AVColorSpace::Bt709,
    };
    Self {
      matrix,
      range: AVColorRange::Mpeg,
      ..self
    }
  }

  /// The identity matrix marks RGB samples. On YUV samples it is an error the encoders
  /// refuse, so those count as untagged.
  pub fn for_yuv(self) -> Self {
    Self {
      matrix: match self.matrix {
        AVColorSpace::Rgb => AVColorSpace::Unspecified,
        matrix => matrix,
      },
      ..self
    }
  }
}

/// What encode() asks for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameParams {
  /// Presentation time in microseconds.
  pub timestamp: i64,
  /// Duration in microseconds.
  pub duration: Option<i64>,
  pub key_frame: bool,
  /// Quantizer in the units of the codec: QP 0 to 51 for H.264 and HEVC, q index 0 to 255 for
  /// VP9 and AV1. Only read with `RateControl::Quantizer`.
  pub quantizer: Option<u8>,
  pub color: ColorTags,
}

#[cfg(test)]
pub fn test_settings(codec: VideoCodec) -> VideoEncoderSettings {
  VideoEncoderSettings {
    codec,
    profile: match codec {
      VideoCodec::H264 => 100,
      VideoCodec::Hevc => 1,
      VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1 => 0,
    },
    level: None,
    level_variant: LevelVariant::Normal,
    width: 320,
    height: 192,
    bit_depth: 8,
    chroma: Chroma::Yuv420,
    alpha: false,
    frame_rate: Some(AVRational::new(30, 1)),
    rate_control: RateControl::Variable(500_000),
    realtime: true,
    temporal_layers: 1,
    content: ContentHint::Camera,
    global_header: false,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn threads_grow_with_the_picture_and_stop_at_the_cores() {
    let threads = |width, height, cores| {
      VideoEncoderSettings {
        width,
        height,
        ..test_settings(VideoCodec::Vp9)
      }
      .thread_count(cores)
    };
    assert_eq!(threads(320, 180, 32), 1);
    assert_eq!(threads(640, 480, 32), 2);
    assert_eq!(threads(1280, 720, 32), 4);
    assert_eq!(threads(1920, 1080, 32), 8);
    assert_eq!(threads(3840, 2160, 32), 16);
    assert_eq!(threads(3840, 2160, 4), 4);
    assert_eq!(threads(3840, 2160, 0), 1);
  }

  #[test]
  fn only_rate_changes_are_rate_changes() {
    let old = test_settings(VideoCodec::H264);
    let mut new = old.clone();
    new.rate_control = RateControl::Variable(1_000_000);
    new.frame_rate = Some(AVRational::new(60, 1));
    assert!(old.differs_only_in_rate(&new));
    new.rate_control = RateControl::Constant(1_000_000);
    assert!(!old.differs_only_in_rate(&new));
    new = old.clone();
    new.width = 160;
    assert!(!old.differs_only_in_rate(&new));
  }

  #[test]
  fn a_stream_is_the_same_until_its_picture_or_its_frame_rate_change() {
    let old = test_settings(VideoCodec::H264);
    let same = |change: fn(&mut VideoEncoderSettings)| {
      let mut new = old.clone();
      change(&mut new);
      old.describes_same_stream(&new)
    };
    assert!(same(|s| s.rate_control = RateControl::Constant(1_000_000)));
    assert!(same(|s| s.realtime = false));
    assert!(same(|s| s.content = ContentHint::Screen));
    assert!(!same(|s| s.frame_rate = None));
    assert!(!same(|s| s.height = 96));
    assert!(!same(|s| s.level = Some(40)));
  }

  #[test]
  fn default_bitrate_follows_the_pixel_rate() {
    let rate = |w, h, fps| VideoEncoderSettings::default_bitrate(w, h, AVRational::new(fps, 1));
    assert_eq!(rate(1280, 720, 30), 2_000_000);
    assert_eq!(rate(1920, 1080, 60), 9_000_000);
    assert_eq!(rate(16, 16, 1), 10_000);
  }

  #[test]
  fn rgb_gets_the_matrix_of_its_primaries() {
    let srgb = ColorTags {
      primaries: AVColorPrimaries::Bt709,
      transfer: AVColorTransferCharacteristic::Iec61966_2_1,
      matrix: AVColorSpace::Rgb,
      range: AVColorRange::Jpeg,
    };
    let yuv = srgb.after_rgb_conversion();
    assert_eq!(yuv.matrix, AVColorSpace::Bt709);
    assert_eq!(yuv.range, AVColorRange::Mpeg);
    assert_eq!(yuv.transfer, srgb.transfer);
    assert_eq!(srgb.for_yuv().matrix, AVColorSpace::Unspecified);
  }
}
