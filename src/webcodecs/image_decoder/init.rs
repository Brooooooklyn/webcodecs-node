//! What JS gives an ImageDecoder: the init dictionary, the decode options, and the decode result

use crate::ffi::AVCodecID;
use crate::webcodecs::VideoFrame;
use crate::webcodecs::buffer_source::{self, TransferList};
use crate::webcodecs::error::type_error;
use crate::webcodecs::webidl::{
  self, Dictionary, FromDictionary, boolean, enforced_unsigned_long, enumeration, string,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;

/// `ImageDecoderInit.colorSpaceConversion`
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpaceConversion {
  /// The frames have the colour space that the image names, or sRGB
  #[default]
  #[napi(value = "default")]
  Default,
  /// They have only what their samples need: the matrix and the range of YUV
  #[napi(value = "none")]
  None,
}

/// `ImageDecoderInit`, with its members read
pub struct ImageDecoderInit<'env> {
  /// A BufferSource or a ReadableStream. Only a handle: the constructor copies a BufferSource, after
  /// every init getter has run.
  pub data: Unknown<'env>,
  pub mime_type: String,
  pub color_space_conversion: ColorSpaceConversion,
  /// Like Chrome, only a JPEG uses the desired size, and only when both sides are there
  pub desired_width: Option<u32>,
  pub desired_height: Option<u32>,
  /// Which track of an AVIF is selected at first: the animation or the still picture
  pub prefer_animation: Option<bool>,
  /// Buffers to detach, once `data` is copied
  pub(super) transfer: Option<TransferList>,
}

impl<'env> FromDictionary<'env> for ImageDecoderInit<'env> {
  const NAME: &'static str = "ImageDecoderInit";

  fn read(init: &Dictionary<'env>) -> Result<Self> {
    let color_space_conversion = init.get("colorSpaceConversion", enumeration)?;
    let data = init.require("data", |data: Unknown<'env>| {
      if unsafe { buffer_source::inspect(data.value().env, data.raw())? }.is_some()
        || is_readable_stream(data)?
      {
        Ok(data)
      } else {
        Err(type_error(
          "The provided value is not of type '(ArrayBuffer or ArrayBufferView or ReadableStream)'.",
        ))
      }
    })?;
    // One of the two sizes alone is no error: Chrome ignores it.
    let desired_height = init.get("desiredHeight", enforced_unsigned_long)?;
    let desired_width = init.get("desiredWidth", enforced_unsigned_long)?;
    let prefer_animation = init.get("preferAnimation", boolean)?;
    let transfer = init.get("transfer", TransferList::convert)?;
    let mime_type = init.require("type", string)?;
    Ok(Self {
      data,
      mime_type: mime_type.to_ascii_lowercase(),
      color_space_conversion: color_space_conversion.unwrap_or(ColorSpaceConversion::Default),
      desired_width,
      desired_height,
      prefer_animation,
      transfer,
    })
  }
}

/// By its method, so that the streams of a polyfill work too.
pub(super) fn is_readable_stream(value: Unknown) -> Result<bool> {
  if value.get_type()? != ValueType::Object {
    return Ok(false);
  }
  let get_reader: Unknown = value
    .coerce_to_object()?
    .get_named_property_unchecked("getReader")?;
  Ok(get_reader.get_type()? == ValueType::Function)
}

impl FromNapiValue for ImageDecoderInit<'_> {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    unsafe { webidl::argument(env, value) }
  }
}

/// Image decode options
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone, Default)]
pub struct ImageDecodeOptions {
  /// Which frame of an animation, 0 if not given
  pub frame_index: Option<u32>,
  /// Has no effect: every frame is complete, also with `false`
  pub complete_frames_only: Option<bool>,
}

impl FromDictionary<'_> for ImageDecodeOptions {
  const NAME: &'static str = "ImageDecodeOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let complete_frames_only = options.get("completeFramesOnly", boolean)?;
    let frame_index = options.get("frameIndex", enforced_unsigned_long)?;
    Ok(Self {
      frame_index,
      complete_frames_only,
    })
  }
}

/// Image decode result
#[napi(object, object_from_js = false)]
pub struct ImageDecodeResult {
  /// The decoded image as a VideoFrame
  pub image: VideoFrame,
  /// Whether the image is fully decoded
  pub complete: bool,
}

/// Parse MIME type to FFmpeg codec ID
pub(super) fn parse_mime_type(mime_type: &str) -> Result<AVCodecID> {
  let mime_lower = mime_type.to_lowercase();

  if mime_lower == "image/jpeg" || mime_lower == "image/jpg" {
    return Ok(AVCodecID::Mjpeg);
  }
  if mime_lower == "image/png" {
    return Ok(AVCodecID::Png);
  }
  if mime_lower == "image/webp" {
    return Ok(AVCodecID::Webp);
  }
  if mime_lower == "image/gif" {
    return Ok(AVCodecID::Gif);
  }
  if mime_lower == "image/bmp" || mime_lower == "image/x-bmp" {
    return Ok(AVCodecID::Bmp);
  }
  if mime_lower == "image/avif" {
    // AVIF uses AV1 codec
    return Ok(AVCodecID::Av1);
  }
  if mime_lower == "image/jxl" {
    return Ok(AVCodecID::Jpegxl);
  }

  Err(Error::from_reason(format!(
    "Unsupported image type: {}",
    mime_type
  )))
}
