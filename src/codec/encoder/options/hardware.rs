//! The options of the encoders on a GPU or another chip.

use super::{EncoderOption, NO_PERIODIC_KEY_FRAMES, Options, rate};
use crate::codec::encoder::backend::EncoderBackend;
use crate::codec::encoder::level;
use crate::codec::encoder::settings::{
  LevelVariant, RateControl, VideoCodec, VideoEncoderSettings,
};

/// The level is left to encoders that find the lowest one for the stream: some refuse to open when
/// the bit rate does not fit the one they are given.
pub fn hardware(options: &mut Options, backend: EncoderBackend, settings: &VideoEncoderSettings) {
  let realtime = settings.realtime;
  let constant = matches!(settings.rate_control, RateControl::Constant(_));
  let baseline = settings.codec == VideoCodec::H264 && settings.profile == 66;
  if settings.has_open_ended_gop() {
    options.set("g", hardware_open_ended_gop(backend));
  }
  rate(options, settings);
  hardware_profile(options, backend, settings);
  // For the reasons x264 has none. Many chips cannot reorder HEVC and AV1 at all, and some
  // wrappers have B-frames by default.
  options.set("bf", 0);
  match backend {
    EncoderBackend::VideoToolbox => {
      options.set("allow_sw", 0);
      if realtime {
        options.set("realtime", 1);
      } else {
        // FFmpeg's own default is a key frame every 12 frames.
        options.set("g", 0);
        if !baseline {
          options.set("bf", 2);
        }
      }
    }
    EncoderBackend::Nvenc => {
      options.set("forced-idr", 1);
      options.set("rc", if constant { "cbr" } else { "vbr" });
      if realtime {
        options
          .set("preset", "p1")
          .set("tune", "ll")
          .set("rc-lookahead", 0)
          .set("delay", 0)
          .set("zerolatency", 1);
      } else {
        options
          .set("preset", "p4")
          .set("tune", "hq")
          .set("rc-lookahead", 20)
          .set("spatial-aq", 1);
      }
    }
    EncoderBackend::Vaapi => {
      // The rate control mode follows from the rates. Naming one is an error on drivers without it.
      options.set("compression_level", if realtime { 6 } else { 2 });
      if realtime {
        options.set("async_depth", 1);
      }
    }
    EncoderBackend::Qsv => {
      // Not `look_ahead`: it is a rate control of its own, which ignores a constant rate and the
      // peak, and newer chips do not have it.
      options
        .set("preset", if realtime { "veryfast" } else { "medium" })
        .set("forced_idr", 1);
      if realtime {
        options.set("async_depth", 1);
      }
    }
    EncoderBackend::Amf => {
      options
        .set("quality", if realtime { "speed" } else { "balanced" })
        .set("forced_idr", 1);
      // Without a level AMF writes a fixed one: 4.2 for H.264, 6.2 for HEVC.
      let frame_rate = settings.encoder_frame_rate().as_f64();
      match settings.codec {
        VideoCodec::H264 => {
          if settings.level.is_some()
            && let Some(level) = level::h264_level(settings, frame_rate)
          {
            // It has no name for 1b, which is 9 in some codec strings.
            options.set("level", level.max(10));
          }
        }
        VideoCodec::Hevc => {
          let bumped = settings
            .level
            .and_then(|_| level::hevc_level(settings, frame_rate));
          if let Some((level, _)) = bumped {
            options.set("level", level);
          }
          let high = bumped.map_or(
            settings.level_variant == LevelVariant::HevcHighTier,
            |(_, high)| high,
          );
          options.set("profile_tier", if high { "high" } else { "main" });
        }
        VideoCodec::Av1 => {
          // Valid AV1 seq_level_idx values are 0..=23 (levels 2.0..=7.3); 31 means unrestricted
          // and has no AMF option.
          if let Some(level) = settings.level.filter(|&level| level < 24) {
            options.set("level", level);
          }
        }
        VideoCodec::Vp8 | VideoCodec::Vp9 => {}
      }
      if realtime {
        // The flag has the wrapper ask for the packet of the last frame, and the depth wait for it.
        options
          .set("usage", "lowlatency")
          .set("flags", "+low_delay")
          .set("async_depth", 1);
      }
    }
    EncoderBackend::MediaFoundation => {
      // Only ever the encoders of the device. Windows has a software one too.
      options.set("hw_encoding", 1);
      options.set("rate_control", if constant { "cbr" } else { "pc_vbr" });
      if realtime {
        options.set("flags", "+low_delay");
      }
    }
    EncoderBackend::V4l2m2m => {
      if !realtime {
        options.set("g", 250);
      }
    }
    EncoderBackend::X264
    | EncoderBackend::X265
    | EncoderBackend::Vpx8
    | EncoderBackend::Vpx9
    | EncoderBackend::Aom
    | EncoderBackend::Rav1e => {}
  }
}

/// The key-frame distance that asks a hardware encoder for no periodic key frames.
fn hardware_open_ended_gop(backend: EncoderBackend) -> i32 {
  match backend {
    // The runtime of Intel, which also is behind Media Foundation, has 16 bits for it. A longer
    // distance would lose its upper bits, and 0 lets the runtime choose.
    EncoderBackend::Qsv | EncoderBackend::MediaFoundation => i32::from(u16::MAX),
    // The longest distance is 1000, and 0 means none.
    EncoderBackend::Amf => 0,
    _ => NO_PERIODIC_KEY_FRAMES,
  }
}

/// Newer Intel chips have nothing but the low power entry point of VAAPI, where the FFmpeg encoder
/// only looks when it is told to.
pub fn vaapi_low_power() -> EncoderOption {
  EncoderOption {
    name: "low_power",
    value: "1".into(),
  }
}

/// VP9 and AV1 encoders derive the profile from the pixel format.
fn hardware_profile(
  options: &mut Options,
  backend: EncoderBackend,
  settings: &VideoEncoderSettings,
) {
  match backend {
    EncoderBackend::V4l2m2m => return,
    // It has no names for them, and H.264 is baseline unless the number says otherwise.
    EncoderBackend::MediaFoundation => {
      if settings.codec == VideoCodec::H264 {
        options.set("profile", settings.profile);
      }
      return;
    }
    _ => {}
  }
  let name = match (settings.codec, settings.profile) {
    (VideoCodec::H264, 66) if matches!(backend, EncoderBackend::Nvenc | EncoderBackend::Qsv) => {
      "baseline"
    }
    (VideoCodec::H264, 66) => "constrained_baseline",
    (VideoCodec::H264, 77) => "main",
    (VideoCodec::H264, _) => "high",
    (VideoCodec::Hevc, _) => "main",
    (VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1, _) => return,
  };
  options.set("profile", name);
}

#[cfg(test)]
mod tests {
  use super::super::tests::{Given, HARDWARE, STOCK, encoder};
  use super::*;
  use crate::codec::encoder::settings::test_settings;

  #[test]
  fn hardware_in_realtime_never_waits_for_later_frames() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let settings = test_settings(codec);
      let given = |backend| Given::new(encoder(backend, STOCK), &settings);
      for backend in HARDWARE {
        assert_eq!(given(backend).get("bf"), Some("0"), "{backend:?}");
      }
      assert_eq!(given(EncoderBackend::Nvenc).get("delay"), Some("0"));
      for backend in [
        EncoderBackend::Vaapi,
        EncoderBackend::Qsv,
        EncoderBackend::Amf,
      ] {
        let given = given(backend);
        assert_eq!(given.get("async_depth"), Some("1"), "{backend:?}");
      }
      for backend in [EncoderBackend::Amf, EncoderBackend::MediaFoundation] {
        assert_eq!(given(backend).get("flags"), Some("+low_delay"));
      }
    }
  }

  #[test]
  fn hardware_reorders_nothing_except_on_macos() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let mut settings = test_settings(codec);
      settings.realtime = false;
      for backend in HARDWARE {
        let given = Given::new(encoder(backend, STOCK), &settings);
        let frames = if backend == EncoderBackend::VideoToolbox {
          "2"
        } else {
          "0"
        };
        assert_eq!(given.get("bf"), Some(frames), "{backend:?}");
      }
    }
  }

  #[test]
  fn hardware_key_frame_distances_fit_their_fields() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
      let settings = test_settings(codec);
      let distance = |backend| {
        let given = Given::new(encoder(backend, STOCK), &settings);
        given.get("g").unwrap().parse::<i32>().unwrap()
      };
      // mfxU16 GopPicSize
      assert_eq!(distance(EncoderBackend::Qsv), 65535);
      assert_eq!(distance(EncoderBackend::MediaFoundation), 65535);
      assert_eq!(distance(EncoderBackend::Amf), 0);
      assert_eq!(distance(EncoderBackend::Nvenc), 1 << 29);
      assert_eq!(distance(EncoderBackend::Vaapi), 1 << 29);
    }
  }

  #[test]
  fn hardware_follows_the_bitrate_mode() {
    let mut settings = test_settings(VideoCodec::H264);
    for (rate_control, nvenc, media_foundation, maxrate) in [
      (RateControl::Constant(1_000_000), "cbr", "cbr", "1000000"),
      (RateControl::Variable(1_000_000), "vbr", "pc_vbr", "2000000"),
    ] {
      settings.rate_control = rate_control;
      let given = Given::new(encoder(EncoderBackend::Nvenc, STOCK), &settings);
      assert_eq!(given.get("rc"), Some(nvenc));
      let given = Given::new(encoder(EncoderBackend::MediaFoundation, STOCK), &settings);
      assert_eq!(given.get("rate_control"), Some(media_foundation));
      assert_eq!(given.get("hw_encoding"), Some("1"));
      // The mode of the others follows from the rates.
      for backend in HARDWARE {
        let given = Given::new(encoder(backend, STOCK), &settings);
        assert_eq!(given.get("maxrate"), Some(maxrate), "{backend:?}");
        assert_eq!(given.get("look_ahead"), None, "{backend:?}");
      }
    }
  }

  #[test]
  fn hardware_writes_the_profile_of_the_codec_string() {
    let mut settings = test_settings(VideoCodec::H264);
    for (profile, short, long, number) in [
      (66, "baseline", "constrained_baseline", "66"),
      (77, "main", "main", "77"),
      (100, "high", "high", "100"),
    ] {
      settings.profile = profile;
      let profile = |backend| {
        let given = Given::new(encoder(backend, STOCK), &settings);
        given.get("profile").map(str::to_owned)
      };
      for backend in [EncoderBackend::Nvenc, EncoderBackend::Qsv] {
        assert_eq!(profile(backend).as_deref(), Some(short));
      }
      for backend in [EncoderBackend::Vaapi, EncoderBackend::Amf] {
        assert_eq!(profile(backend).as_deref(), Some(long));
      }
      let media_foundation = profile(EncoderBackend::MediaFoundation);
      assert_eq!(media_foundation.as_deref(), Some(number));
    }
  }

  #[test]
  fn amf_gets_the_level_it_would_not_find_itself() {
    use crate::ffi::AVRational;

    let mut settings = test_settings(VideoCodec::Hevc);
    assert_eq!(
      Given::new(encoder(EncoderBackend::Amf, STOCK), &settings).get("level"),
      None
    );
    settings.level = Some(120);
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("level"), Some("120"));
    assert_eq!(given.get("profile_tier"), Some("main"));
    settings.level_variant = LevelVariant::HevcHighTier;
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("profile_tier"), Some("high"));

    // HEVC level bumps when frame rate exceeds the codec string's level
    let mut hevc_fast = test_settings(VideoCodec::Hevc);
    (hevc_fast.width, hevc_fast.height) = (1280, 720);
    hevc_fast.frame_rate = Some(AVRational::new(60, 1));
    hevc_fast.level = Some(93);
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &hevc_fast);
    assert_eq!(given.get("level"), Some("120"));
    assert_eq!(given.get("profile_tier"), Some("main"));

    // H.264 level 1b (9) is clamped to 10 for AMF when it actually fits 1b
    settings = test_settings(VideoCodec::H264);
    assert_eq!(
      Given::new(encoder(EncoderBackend::Amf, STOCK), &settings).get("level"),
      None
    );
    (settings.width, settings.height) = (128, 96);
    settings.rate_control = RateControl::Variable(100_000);
    settings.level = Some(9);
    settings.level_variant = LevelVariant::H264Level1b;
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &settings);
    assert_eq!(given.get("level"), Some("10"));
    let given = Given::new(encoder(EncoderBackend::Nvenc, STOCK), &settings);
    assert_eq!(given.get("level"), None);

    // H.264 level bumps when frame rate exceeds the codec string's level
    let mut h264_fast = test_settings(VideoCodec::H264);
    (h264_fast.width, h264_fast.height) = (1280, 720);
    h264_fast.frame_rate = Some(AVRational::new(60, 1));
    h264_fast.level = Some(31);
    let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &h264_fast);
    assert_eq!(given.get("level"), Some("32"));

    // AV1 passes valid seq_level_idx 0..=23 untouched (never clamped with .max(10)) and omits 31
    let mut av1 = test_settings(VideoCodec::Av1);
    for (level, expected) in [
      (None, None),
      (Some(0), Some("0")),
      (Some(4), Some("4")),
      (Some(9), Some("9")),
      (Some(23), Some("23")),
      (Some(31), None),
    ] {
      av1.level = level;
      let given = Given::new(encoder(EncoderBackend::Amf, STOCK), &av1);
      assert_eq!(given.get("level"), expected, "AV1 level {level:?}");
    }
  }
}
