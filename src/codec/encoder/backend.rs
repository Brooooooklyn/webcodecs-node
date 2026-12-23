//! The FFmpeg encoders the library knows, and what each of them can really do.

use std::ffi::{CStr, CString};

use crate::ffi::accessors::{
  AV_CODEC_CAP_ENCODER_FLUSH, ffcodec_get_capabilities, ffcodec_get_name, ffcodec_has_option,
  ffcodec_supports_pix_fmt,
};
use crate::ffi::avcodec::avcodec_find_encoder_by_name;
use crate::ffi::{AVCodec, AVHWDeviceType, AVPixelFormat, AVRational};

use super::settings::{RateControl, VideoCodec, VideoEncoderSettings};

const MIN_RAV1E_DIMENSION: u32 = 16;

/// Samples per second in one tile: MaxTileSizeRate in Annex A of the AV1 specification, as in rav1e.
const MAX_AV1_TILE_RATE: f64 = 4096.0 * 2176.0 * 60.0 * 1.1;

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
  /// The backend behind an AVCodec name, `None` for an encoder nobody has configured yet.
  fn from_encoder_name(name: &str) -> Option<Self> {
    Some(match name {
      "libx264" => Self::X264,
      "libx265" => Self::X265,
      "libvpx" => Self::Vpx8,
      "libvpx-vp9" => Self::Vpx9,
      "libaom-av1" => Self::Aom,
      "librav1e" => Self::Rav1e,
      _ => match name.split_once('_')?.1 {
        "videotoolbox" => Self::VideoToolbox,
        "nvenc" => Self::Nvenc,
        "vaapi" => Self::Vaapi,
        "qsv" => Self::Qsv,
        "amf" => Self::Amf,
        "mf" => Self::MediaFoundation,
        "v4l2m2m" => Self::V4l2m2m,
        _ => return None,
      },
    })
  }

  pub fn is_hardware(self) -> bool {
    match self {
      Self::X264 | Self::X265 | Self::Vpx8 | Self::Vpx9 | Self::Aom | Self::Rav1e => false,
      Self::VideoToolbox
      | Self::Nvenc
      | Self::Vaapi
      | Self::Qsv
      | Self::Amf
      | Self::MediaFoundation
      | Self::V4l2m2m => true,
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
  /// Bitrate and frame rate can change between frames without a key frame.
  pub live_rate: bool,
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
    Self {
      live_rate: live_config || backend == EncoderBackend::X264,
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
  /// The device a hardware encoder runs on.
  pub device: Option<AVHWDeviceType>,
  /// The encoder reads NV12 frames as they are.
  pub takes_nv12: bool,
}

impl EncoderCandidate {
  fn find(name: &str, device: Option<AVHWDeviceType>) -> Option<(Self, EncoderCodec)> {
    let codec = EncoderCodec::find(name)?;
    let name = codec.name();
    let backend = EncoderBackend::from_encoder_name(name)?;
    let candidate = Self {
      name,
      backend,
      capabilities: EncoderCapabilities::probe(&codec, backend),
      device,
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
      let Some((candidate, codec)) = Self::find(name, None) else {
        continue;
      };
      match candidate.reason_against(settings, &codec) {
        None => return Ok(candidate),
        Some(problem) => reason = problem,
      }
    }
    Err(reason)
  }

  /// The hardware encoder of `device` for `settings`, if FFmpeg has one.
  pub fn hardware(settings: &VideoEncoderSettings, device: AVHWDeviceType) -> Option<Self> {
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
    let api = match device {
      AVHWDeviceType::Videotoolbox => "videotoolbox",
      AVHWDeviceType::Cuda => "nvenc",
      AVHWDeviceType::Vaapi => "vaapi",
      AVHWDeviceType::Qsv => "qsv",
      _ => return None,
    };
    Self::find(&format!("{codec}_{api}"), Some(device)).map(|(candidate, _)| candidate)
  }

  /// The frame rate this encoder is told. rav1e aborts the process if AV1 demands more tiles for
  /// the samples per second than the picture has rows of superblocks.
  pub fn frame_rate(&self, settings: &VideoEncoderSettings) -> AVRational {
    let rate = settings.encoder_frame_rate();
    if self.backend != EncoderBackend::Rav1e {
      return rate;
    }
    let samples = f64::from(settings.width.next_multiple_of(8))
      * f64::from(settings.height.next_multiple_of(8));
    let most_tiles = settings.height.div_ceil(64).min(64).next_power_of_two();
    let fastest = MAX_AV1_TILE_RATE * f64::from(most_tiles) / samples;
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
      .find_map(|name| EncoderCandidate::find(name, None))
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
    assert_eq!(rav1e.frame_rate(&settings), AVRational::new(30, 1));
    settings.frame_rate = Some(AVRational::new(1_000_000_000, 1));
    for (width, height, fastest) in [(16, 16, 2_297_856), (320, 180, 39_962), (4096, 64, 2_244)] {
      (settings.width, settings.height) = (width, height);
      assert_eq!(rav1e.frame_rate(&settings).num, fastest);
    }
    (settings.width, settings.height) = (16, 16);
    settings.temporal_layers = 2;
    assert!(rav1e.reason_against(&settings, &codec).is_some());
    settings.temporal_layers = 1;
    settings.rate_control = RateControl::Quantizer;
    assert!(rav1e.reason_against(&settings, &codec).is_some());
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
