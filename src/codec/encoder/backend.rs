//! The FFmpeg encoders the library knows, and what each of them can really do.

use std::ffi::{CStr, CString};

use crate::ffi::accessors::{
  AV_CODEC_CAP_ENCODER_FLUSH, ffcodec_get_capabilities, ffcodec_get_name, ffcodec_has_option,
  ffcodec_supports_pix_fmt,
};
use crate::ffi::avcodec::avcodec_find_encoder_by_name;
use crate::ffi::{AVCodec, AVHWDeviceType, AVPixelFormat, AVRational};

use super::level;
use super::settings::{RateControl, VideoCodec, VideoEncoderSettings};
use super::timeline::{frame_time, is_close};

const MIN_RAV1E_DIMENSION: u32 = 16;

/// Samples per second in one tile: MaxTileSizeRate in Annex A of the AV1 specification, as in rav1e.
const MAX_AV1_TILE_RATE: f64 = 4096.0 * 2176.0 * 60.0 * 1.1;

/// rav1e takes no picture with fewer rows of superblocks than it needs tiles.
fn rav1e_fastest(settings: &VideoEncoderSettings) -> f64 {
  let samples =
    f64::from(settings.width.next_multiple_of(8)) * f64::from(settings.height.next_multiple_of(8));
  let most_tiles = settings.height.div_ceil(64).min(64).next_power_of_two();
  MAX_AV1_TILE_RATE * f64::from(most_tiles) / samples
}

/// Which library or device API does the encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderBackend {
  X264,
  X265,
  Vpx8,
  Vpx9,
  Aom,
  Rav1e,
  VideoToolbox,
  Nvenc,
  Vaapi,
  Qsv,
  Amf,
  MediaFoundation,
  V4l2m2m,
}

impl EncoderBackend {
  const HARDWARE: [Self; 7] = [
    Self::VideoToolbox,
    Self::Nvenc,
    Self::Vaapi,
    Self::Qsv,
    Self::Amf,
    Self::MediaFoundation,
    Self::V4l2m2m,
  ];

  /// The backend behind an AVCodec name, `None` for an encoder nobody has configured yet.
  fn from_encoder_name(name: &str) -> Option<Self> {
    Some(match name {
      "libx264" => Self::X264,
      "libx265" => Self::X265,
      "libvpx" => Self::Vpx8,
      "libvpx-vp9" => Self::Vpx9,
      "libaom-av1" => Self::Aom,
      "librav1e" => Self::Rav1e,
      _ => {
        let (_, suffix) = name.split_once('_')?;
        return Self::HARDWARE
          .into_iter()
          .find(|backend| backend.hardware_suffix() == Some(suffix));
      }
    })
  }

  pub fn is_hardware(self) -> bool {
    self.hardware_suffix().is_some()
  }

  /// What the hardware encoders of this backend have after the codec in their name.
  fn hardware_suffix(self) -> Option<&'static str> {
    Some(match self {
      Self::VideoToolbox => "videotoolbox",
      Self::Nvenc => "nvenc",
      Self::Vaapi => "vaapi",
      Self::Qsv => "qsv",
      Self::Amf => "amf",
      Self::MediaFoundation => "mf",
      Self::V4l2m2m => "v4l2m2m",
      Self::X264 | Self::X265 | Self::Vpx8 | Self::Vpx9 | Self::Aom | Self::Rav1e => return None,
    })
  }

  /// The device that opens where the encoders of this backend can work. `None`: only the encoder
  /// itself can tell.
  pub fn device(self) -> Option<AVHWDeviceType> {
    match self {
      Self::VideoToolbox => Some(AVHWDeviceType::Videotoolbox),
      Self::Nvenc => Some(AVHWDeviceType::Cuda),
      Self::Vaapi => Some(AVHWDeviceType::Vaapi),
      Self::Qsv => Some(AVHWDeviceType::Qsv),
      Self::Amf => Some(AVHWDeviceType::Amf),
      Self::MediaFoundation | Self::V4l2m2m => None,
      Self::X264 | Self::X265 | Self::Vpx8 | Self::Vpx9 | Self::Aom | Self::Rav1e => None,
    }
  }
}

/// How a quantizer can be given for a single frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameQuantizer {
  /// It cannot.
  Unsupported,
  /// The `frame_qp` option of the patched wrappers takes it from `AVFrame.quality`.
  FrameQp,
  /// A region of interest over the whole frame moves every block from a fixed base quantizer
  /// to the wanted one (x264 and x265).
  RegionOfInterest,
  /// With `crf` at its maximum, libvpx-vp9 encodes a frame at `AVCodecContext.qmax`.
  MaxQuantizer,
}

/// How temporal layers are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalLayers {
  Unsupported,
  /// The `temporal_layers` option of the patched wrappers; packets carry their layer id.
  Native,
  /// The `ts-parameters` option of the stock libvpx wrapper; the id follows from the pattern.
  TsParameters,
}

/// What an encoder can do, probed on the AVCodec at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderCapabilities {
  /// The bitrate can change between frames. All but NVENC do that without a key frame.
  pub live_rate: bool,
  /// So can the frame rate.
  pub live_frame_rate: bool,
  /// `live_rate` has to be switched on with the `live_config` option.
  pub live_rate_option: bool,
  pub frame_quantizer: FrameQuantizer,
  pub temporal_layers: TemporalLayers,
  /// The encoder accepts frames again after a drain.
  pub resumes_after_flush: bool,
  /// `resumes_after_flush` has to be switched on with the `encoder_flush` option.
  pub flush_option: bool,
}

impl EncoderCapabilities {
  fn probe(codec: &EncoderCodec, backend: EncoderBackend) -> Self {
    let live_config = codec.has_option(c"live_config");
    let encoder_flush = codec.has_option(c"encoder_flush") && codec.has_flush_capability();
    let native_layers = codec.has_option(c"temporal_layers");
    let quantizer_or = |fallback| {
      if codec.has_option(c"frame_qp") {
        FrameQuantizer::FrameQp
      } else {
        fallback
      }
    };
    let layers_or = |fallback| {
      if native_layers {
        TemporalLayers::Native
      } else {
        fallback
      }
    };
    let (frame_quantizer, temporal_layers) = match backend {
      EncoderBackend::X264 => (
        quantizer_or(FrameQuantizer::RegionOfInterest),
        layers_or(TemporalLayers::Unsupported),
      ),
      EncoderBackend::X265 => (
        quantizer_or(FrameQuantizer::RegionOfInterest),
        TemporalLayers::Unsupported,
      ),
      // WebCodecs defines no per-frame quantizer for VP8.
      EncoderBackend::Vpx8 => (
        FrameQuantizer::Unsupported,
        layers_or(TemporalLayers::TsParameters),
      ),
      EncoderBackend::Vpx9 => (
        quantizer_or(FrameQuantizer::MaxQuantizer),
        layers_or(TemporalLayers::TsParameters),
      ),
      EncoderBackend::Aom => (
        quantizer_or(FrameQuantizer::Unsupported),
        layers_or(TemporalLayers::Unsupported),
      ),
      EncoderBackend::Rav1e
      | EncoderBackend::VideoToolbox
      | EncoderBackend::Nvenc
      | EncoderBackend::Vaapi
      | EncoderBackend::Qsv
      | EncoderBackend::Amf
      | EncoderBackend::MediaFoundation
      | EncoderBackend::V4l2m2m => (FrameQuantizer::Unsupported, TemporalLayers::Unsupported),
    };
    let live_frame_rate =
      live_config || matches!(backend, EncoderBackend::X264 | EncoderBackend::Qsv);
    Self {
      live_rate: live_frame_rate || backend == EncoderBackend::Nvenc,
      live_frame_rate,
      live_rate_option: live_config,
      frame_quantizer,
      temporal_layers,
      resumes_after_flush: encoder_flush || (backend.is_hardware() && codec.has_flush_capability()),
      flush_option: encoder_flush,
    }
  }
}

/// A codec registered in FFmpeg. AVCodec structs are static, immutable data.
#[derive(Debug, Clone, Copy)]
struct EncoderCodec(*const AVCodec);

impl EncoderCodec {
  fn find(name: &str) -> Option<Self> {
    let name = CString::new(name).ok()?;
    let codec = unsafe { avcodec_find_encoder_by_name(name.as_ptr()) };
    (!codec.is_null()).then_some(Self(codec))
  }

  fn name(&self) -> &'static str {
    let name = unsafe { CStr::from_ptr(ffcodec_get_name(self.0)) };
    name.to_str().unwrap_or("")
  }

  fn has_option(&self, name: &CStr) -> bool {
    unsafe { ffcodec_has_option(self.0, name.as_ptr()) != 0 }
  }

  fn has_flush_capability(&self) -> bool {
    unsafe { ffcodec_get_capabilities(self.0) & AV_CODEC_CAP_ENCODER_FLUSH != 0 }
  }

  fn takes(&self, format: AVPixelFormat) -> bool {
    unsafe { ffcodec_supports_pix_fmt(self.0, format.as_raw()) != 0 }
  }
}

/// An encoder of this FFmpeg build that fits a configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderCandidate {
  /// The name of the AVCodec, "libx264" for example.
  pub name: &'static str,
  pub backend: EncoderBackend,
  pub capabilities: EncoderCapabilities,
  /// The encoder reads NV12 frames as they are.
  pub takes_nv12: bool,
}

impl EncoderCandidate {
  fn find(name: &str) -> Option<(Self, EncoderCodec)> {
    let codec = EncoderCodec::find(name)?;
    let name = codec.name();
    let backend = EncoderBackend::from_encoder_name(name)?;
    let candidate = Self {
      name,
      backend,
      capabilities: EncoderCapabilities::probe(&codec, backend),
      takes_nv12: codec.takes(AVPixelFormat::Nv12),
    };
    Some((candidate, codec))
  }

  /// The software encoder for `settings`, or why there is none.
  pub fn software(settings: &VideoEncoderSettings) -> Result<Self, String> {
    let names: &[&str] = match settings.codec {
      VideoCodec::H264 => &["libx264"],
      VideoCodec::Hevc => &["libx265"],
      VideoCodec::Vp8 => &["libvpx"],
      VideoCodec::Vp9 => &["libvpx-vp9"],
      VideoCodec::Av1 => &["libaom-av1", "librav1e"],
    };
    let mut reason = format!("this build has no {:?} encoder", settings.codec);
    for name in names {
      let Some((candidate, codec)) = Self::find(name) else {
        continue;
      };
      match candidate.reason_against(settings, &codec) {
        None => return Ok(candidate),
        Some(problem) => reason = problem,
      }
    }
    Err(reason)
  }

  /// The hardware encoder of `backend` for `settings`, if this build has one.
  pub fn hardware(settings: &VideoEncoderSettings, backend: EncoderBackend) -> Option<Self> {
    if !settings.fits_hardware() {
      return None;
    }
    let codec = match settings.codec {
      VideoCodec::H264 => "h264",
      VideoCodec::Hevc => "hevc",
      VideoCodec::Vp8 => "vp8",
      VideoCodec::Vp9 => "vp9",
      VideoCodec::Av1 => "av1",
    };
    let name = format!("{codec}_{}", backend.hardware_suffix()?);
    Self::find(&name).map(|(candidate, _)| candidate)
  }

  /// The format of the frames to give the encoder, when `planar` is what it works in and frames
  /// come in as `incoming`. NV12 and I420 hold the same samples.
  pub fn input_format(&self, planar: AVPixelFormat, incoming: AVPixelFormat) -> AVPixelFormat {
    if planar != AVPixelFormat::Yuv420p {
      return planar;
    }
    let nv12 = match self.backend {
      // What the devices behind these work in, and for most the only format they take.
      EncoderBackend::VideoToolbox
      | EncoderBackend::Vaapi
      | EncoderBackend::Qsv
      | EncoderBackend::MediaFoundation => true,
      // The others copy either layout into their own buffers, so nothing is converted first.
      _ => self.takes_nv12 && incoming == AVPixelFormat::Nv12,
    };
    if nv12 { AVPixelFormat::Nv12 } else { planar }
  }

  /// The frame rate this encoder is told, when the frames come at the one of `settings` and the
  /// description of the stream says the one of `declared`.
  pub fn frame_rate(
    &self,
    settings: &VideoEncoderSettings,
    declared: &VideoEncoderSettings,
  ) -> AVRational {
    let rate = settings.encoder_frame_rate();
    let declared = declared.encoder_frame_rate();
    let fastest = match self.backend {
      EncoderBackend::X265 => level::hevc_fastest(settings),
      EncoderBackend::Rav1e => rav1e_fastest(settings),
      // They go by the times of the frames. x264 writes this rate into the SPS.
      EncoderBackend::X264 | EncoderBackend::Vpx8 | EncoderBackend::Vpx9 | EncoderBackend::Aom => {
        return declared;
      }
      // They count frames, and the SPS has the rate as well. A new description is worth it only
      // when the bit rate would be far off.
      _ if is_close(frame_time(rate), frame_time(declared)) => return declared,
      _ => return rate,
    };
    // Some crash or abort the process when no level or no number of tiles allows the samples per
    // second.
    if rate.as_f64() > fastest {
      AVRational::new(fastest as i32, 1)
    } else {
      rate
    }
  }

  fn reason_against(
    &self,
    settings: &VideoEncoderSettings,
    codec: &EncoderCodec,
  ) -> Option<String> {
    let format = settings.pixel_format();
    if !codec.takes(format) {
      return Some(format!("{} does not encode {:?}", self.name, format));
    }
    if self.backend == EncoderBackend::Rav1e
      && settings.width.min(settings.height) < MIN_RAV1E_DIMENSION
    {
      return Some(format!(
        "{} encodes no picture smaller than {MIN_RAV1E_DIMENSION}x{MIN_RAV1E_DIMENSION}",
        self.name
      ));
    }
    if settings.rate_control == RateControl::Quantizer
      && self.capabilities.frame_quantizer == FrameQuantizer::Unsupported
    {
      return Some(format!("{} has no per-frame quantizer", self.name));
    }
    // The other ways only reach the colours: libvpx has an encoder of its own for the alpha picture,
    // whose limit stays at `crf`, and x265 leaves the regions out of the alpha layer.
    if settings.alpha
      && settings.rate_control == RateControl::Quantizer
      && self.capabilities.frame_quantizer != FrameQuantizer::FrameQp
    {
      return Some(format!(
        "{} here cannot give the alpha picture the quantizer of a frame. Set bitrateMode to \
         \"variable\" or \"constant\", or alpha to \"discard\"",
        self.name
      ));
    }
    if settings.temporal_layers > 1
      && self.capabilities.temporal_layers == TemporalLayers::Unsupported
    {
      return Some(format!("{} has no temporal layers", self.name));
    }
    None
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::settings::test_settings;

  #[test]
  fn backends_come_from_the_codec_name() {
    for (name, backend) in [
      ("libx264", EncoderBackend::X264),
      ("libvpx", EncoderBackend::Vpx8),
      ("libvpx-vp9", EncoderBackend::Vpx9),
      ("h264_videotoolbox", EncoderBackend::VideoToolbox),
      ("hevc_nvenc", EncoderBackend::Nvenc),
      ("vp9_vaapi", EncoderBackend::Vaapi),
      ("av1_qsv", EncoderBackend::Qsv),
      ("h264_amf", EncoderBackend::Amf),
      ("h264_mf", EncoderBackend::MediaFoundation),
      ("h264_v4l2m2m", EncoderBackend::V4l2m2m),
    ] {
      assert_eq!(EncoderBackend::from_encoder_name(name), Some(backend));
    }
    assert_eq!(EncoderBackend::from_encoder_name("mpeg4"), None);
    assert_eq!(EncoderBackend::from_encoder_name("h264_omx"), None);
  }

  #[test]
  fn every_codec_has_a_software_encoder() {
    for codec in [
      VideoCodec::H264,
      VideoCodec::Hevc,
      VideoCodec::Vp8,
      VideoCodec::Vp9,
      VideoCodec::Av1,
    ] {
      let candidate = EncoderCandidate::software(&test_settings(codec)).unwrap();
      assert!(!candidate.backend.is_hardware());
      assert!(EncoderCodec::find(candidate.name).is_some());
    }
  }

  #[test]
  fn options_are_probed_without_a_context() {
    let codec = EncoderCodec::find("libx264").unwrap();
    assert!(codec.has_option(c"preset"));
    assert!(!codec.has_option(c"no_such_option"));
    assert!(codec.takes(AVPixelFormat::Yuv420p));
    assert!(!codec.takes(AVPixelFormat::Yuva420p));
  }

  #[test]
  fn rav1e_is_not_asked_for_what_it_cannot_do() {
    // Only the Windows x64 archive has rav1e. Any AV1 encoder answers the questions about formats.
    let (any, codec) = ["libaom-av1", "librav1e"]
      .iter()
      .find_map(|name| EncoderCandidate::find(name))
      .unwrap();
    let rav1e = EncoderCandidate {
      name: "librav1e",
      backend: EncoderBackend::Rav1e,
      capabilities: EncoderCapabilities::probe(&codec, EncoderBackend::Rav1e),
      ..any
    };
    let mut settings = test_settings(VideoCodec::Av1);
    assert_eq!(rav1e.reason_against(&settings, &codec), None);
    (settings.width, settings.height) = (16, 16);
    assert_eq!(rav1e.reason_against(&settings, &codec), None);
    settings.height = 15;
    assert!(rav1e.reason_against(&settings, &codec).is_some());
    settings.height = 16;
    assert_eq!(
      rav1e.frame_rate(&settings, &settings),
      AVRational::new(30, 1)
    );
    settings.frame_rate = Some(AVRational::new(1_000_000_000, 1));
    for (width, height, fastest) in [(16, 16, 2_297_856), (320, 180, 39_962), (4096, 64, 2_244)] {
      (settings.width, settings.height) = (width, height);
      assert_eq!(rav1e.frame_rate(&settings, &settings).num, fastest);
    }
    (settings.width, settings.height) = (16, 16);
    settings.temporal_layers = 2;
    assert!(rav1e.reason_against(&settings, &codec).is_some());
    settings.temporal_layers = 1;
    settings.rate_control = RateControl::Quantizer;
    assert!(rav1e.reason_against(&settings, &codec).is_some());
  }

  #[test]
  fn alpha_needs_an_encoder_that_gives_it_the_quantizer_too() {
    for (codec, name, unpatched) in [
      (VideoCodec::Vp9, "libvpx-vp9", FrameQuantizer::MaxQuantizer),
      (
        VideoCodec::Hevc,
        "libx265",
        FrameQuantizer::RegionOfInterest,
      ),
    ] {
      let mut settings = test_settings(codec);
      settings.alpha = true;
      let (mut encoder, codec) = EncoderCandidate::find(name).unwrap();
      for quantizer in [FrameQuantizer::FrameQp, unpatched] {
        encoder.capabilities.frame_quantizer = quantizer;
        settings.rate_control = RateControl::Quantizer;
        let is_taken = encoder.reason_against(&settings, &codec).is_none();
        assert_eq!(is_taken, quantizer != unpatched, "{name} {quantizer:?}");
        settings.rate_control = RateControl::Variable(600_000);
        assert_eq!(encoder.reason_against(&settings, &codec), None);
      }
    }
  }

  #[test]
  fn hardware_is_told_another_frame_rate_only_when_it_is_far_off() {
    let declared = test_settings(VideoCodec::H264);
    let told = |backend, num, den| {
      let encoder = EncoderCandidate {
        backend,
        ..EncoderCandidate::software(&declared).unwrap()
      };
      let mut settings = declared.clone();
      settings.frame_rate = Some(AVRational::new(num, den));
      encoder.frame_rate(&settings, &declared)
    };
    let nvenc = EncoderBackend::Nvenc;
    assert_eq!(told(nvenc, 1_000_000, 33_333), AVRational::new(30, 1));
    assert_eq!(told(nvenc, 60, 1), AVRational::new(60, 1));
    assert_eq!(told(EncoderBackend::X264, 60, 1), AVRational::new(30, 1));
    assert_eq!(told(EncoderBackend::X265, 60, 1), AVRational::new(60, 1));
  }

  #[test]
  fn vp8_layers_work_on_every_archive_and_its_quantizer_on_none() {
    let mut settings = test_settings(VideoCodec::Vp8);
    settings.temporal_layers = 3;
    let candidate = EncoderCandidate::software(&settings).unwrap();
    assert_ne!(
      candidate.capabilities.temporal_layers,
      TemporalLayers::Unsupported
    );
    settings.rate_control = RateControl::Quantizer;
    assert!(EncoderCandidate::software(&settings).is_err());
  }
}
