//! The dictionaries and enums of the VideoEncoder API.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::codec::encoder::VideoCodec;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, dictionary_arguments, unsigned_short,
};
use crate::webcodecs::{VideoColorSpaceInit, VideoEncoderConfig};

/// Encoder state per WebCodecs spec
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodecState {
  /// Encoder not configured
  #[default]
  #[napi(value = "unconfigured")]
  Unconfigured,
  /// Encoder configured and ready
  #[napi(value = "configured")]
  Configured,
  /// Encoder closed
  #[napi(value = "closed")]
  Closed,
}

/// SVC (Scalable Video Coding) output metadata (W3C WebCodecs spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct SvcOutputMetadata {
  /// Temporal layer ID for this frame
  pub temporal_layer_id: Option<u32>,
}

/// Output callback metadata per WebCodecs spec
#[napi(object)]
pub struct EncodedVideoChunkMetadata {
  /// Decoder configuration for this chunk (only present for keyframes)
  pub decoder_config: Option<VideoDecoderConfigOutput>,
  /// SVC metadata (temporal layer info)
  pub svc: Option<SvcOutputMetadata>,
  /// The alpha plane of a VP8 or VP9 chunk, as an encoded picture of the same codec (when the
  /// alpha option is "keep")
  pub alpha_side_data: Option<Uint8Array>,
}

/// Decoder configuration output (for passing to decoder)
#[napi(object)]
pub struct VideoDecoderConfigOutput {
  /// Codec string
  pub codec: String,
  /// Coded width
  pub coded_width: Option<u32>,
  /// Coded height
  pub coded_height: Option<u32>,
  /// Codec description (e.g., avcC for H.264) - Uint8Array per spec
  pub description: Option<Uint8Array>,
  /// Color space information for the video content
  pub color_space: Option<VideoColorSpaceInit>,
  /// Display aspect width (for non-square pixels)
  pub display_aspect_width: Option<u32>,
  /// Display aspect height (for non-square pixels)
  pub display_aspect_height: Option<u32>,
  /// Rotation in degrees clockwise (0, 90, 180, 270) per W3C spec
  pub rotation: Option<f64>,
  /// Horizontal flip per W3C spec
  pub flip: Option<bool>,
}

/// AVC (H.264) encode options (W3C WebCodecs AVC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct VideoEncoderEncodeOptionsForAvc {
  /// Per-frame quantizer (0-51, lower = higher quality)
  pub quantizer: Option<u16>,
}

/// HEVC (H.265) encode options (W3C WebCodecs HEVC Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct VideoEncoderEncodeOptionsForHevc {
  /// Per-frame quantizer (0-51, lower = higher quality)
  pub quantizer: Option<u16>,
}

/// VP9 encode options (W3C WebCodecs VP9 Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct VideoEncoderEncodeOptionsForVp9 {
  /// Per-frame quantizer (0-255, lower = higher quality)
  pub quantizer: Option<u16>,
}

/// AV1 encode options (W3C WebCodecs AV1 Registration)
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct VideoEncoderEncodeOptionsForAv1 {
  /// Per-frame quantizer (0-255, lower = higher quality)
  pub quantizer: Option<u16>,
}

/// Encode options per WebCodecs spec
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct VideoEncoderEncodeOptions {
  /// Force this frame to be a keyframe
  pub key_frame: Option<bool>,
  /// AVC (H.264) codec-specific options
  pub avc: Option<VideoEncoderEncodeOptionsForAvc>,
  /// HEVC (H.265) codec-specific options
  pub hevc: Option<VideoEncoderEncodeOptionsForHevc>,
  /// VP9 codec-specific options
  pub vp9: Option<VideoEncoderEncodeOptionsForVp9>,
  /// AV1 codec-specific options
  pub av1: Option<VideoEncoderEncodeOptionsForAv1>,
}

impl FromDictionary<'_> for VideoEncoderEncodeOptions {
  const NAME: &'static str = "VideoEncoderEncodeOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let quantizer = |member, name| {
      options.get(member, |codec| {
        Dictionary::new(codec, name)?.get("quantizer", unsigned_short)
      })
    };
    let av1 = quantizer("av1", "VideoEncoderEncodeOptionsForAv1")?;
    let avc = quantizer("avc", "VideoEncoderEncodeOptionsForAvc")?;
    let hevc = quantizer("hevc", "VideoEncoderEncodeOptionsForHevc")?;
    let key_frame = options.get("keyFrame", boolean)?;
    let vp9 = quantizer("vp9", "VideoEncoderEncodeOptionsForVp9")?;
    Ok(Self {
      key_frame,
      avc: avc.map(|quantizer| VideoEncoderEncodeOptionsForAvc { quantizer }),
      hevc: hevc.map(|quantizer| VideoEncoderEncodeOptionsForHevc { quantizer }),
      vp9: vp9.map(|quantizer| VideoEncoderEncodeOptionsForVp9 { quantizer }),
      av1: av1.map(|quantizer| VideoEncoderEncodeOptionsForAv1 { quantizer }),
    })
  }
}

dictionary_arguments!(VideoEncoderEncodeOptions);

impl VideoEncoderEncodeOptions {
  /// The quantizer for `codec`. Members for other codecs do not count.
  pub(super) fn quantizer(&self, codec: VideoCodec) -> Option<u8> {
    let (value, max) = match codec {
      VideoCodec::H264 => (self.avc.as_ref()?.quantizer?, 51),
      VideoCodec::Hevc => (self.hevc.as_ref()?.quantizer?, 51),
      VideoCodec::Vp9 => (self.vp9.as_ref()?.quantizer?, 255),
      VideoCodec::Av1 => (self.av1.as_ref()?.quantizer?, 255),
      VideoCodec::Vp8 => return None,
    };
    Some(value.min(max) as u8)
  }
}

/// Result of isConfigSupported per WebCodecs spec
#[napi(object)]
#[derive(Debug, Clone)]
pub struct VideoEncoderSupport {
  /// Whether the configuration is supported
  pub supported: bool,
  /// The configuration that was checked
  pub config: VideoEncoderConfig,
}

/// Options for addEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AddEventListenerOptions {
  pub capture: Option<bool>,
  pub once: Option<bool>,
  pub passive: Option<bool>,
}

/// Options for removeEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct EventListenerOptions {
  pub capture: Option<bool>,
}
