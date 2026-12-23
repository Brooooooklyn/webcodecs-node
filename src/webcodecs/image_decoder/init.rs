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

/// ColorSpaceConversion for ImageDecoder (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpaceConversion {
  /// Apply default color space conversion (spec default)
  #[default]
  #[napi(value = "default")]
  Default,
  /// No color space conversion
  #[napi(value = "none")]
  None,
}

/// Data source for ImageDecoder - stores the encoded image data
pub enum ImageDecoderData {
  /// Encoded bytes owned by the decoder: a copy of the BufferSource passed to
  /// the constructor, or the stream chunks collected so far.
  Vec(Vec<u8>),
  /// Empty (data has been consumed or not yet available)
  Empty,
}

/// ImageDecoder init options
/// Per W3C spec, `data` can be either a BufferSource or a ReadableStream
pub struct ImageDecoderInit<'env> {
  /// The image data (encoded bytes or stream) - BufferSource | ReadableStream per spec.
  /// Only a handle: a BufferSource is copied by the constructor, after every
  /// init getter has run.
  pub data: Unknown<'env>,
  /// MIME type of the image (e.g., "image/png", "image/jpeg")
  pub mime_type: String,
  /// Color space conversion mode (default: "default")
  pub color_space_conversion: ColorSpaceConversion,
  /// Desired width (optional). Like Chrome, only a JPEG uses it, and only with desired_height.
  pub desired_width: Option<u32>,
  /// Desired height (optional). Like Chrome, only a JPEG uses it, and only with desired_width.
  pub desired_height: Option<u32>,
  /// Whether to prefer animation (for animated formats)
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
  /// Frame index to decode (for animated images)
  pub frame_index: Option<u32>,
  /// Whether to only decode complete frames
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
/// Note: W3C spec defines this as a dictionary, but NAPI-RS doesn't support
/// class instances in objects, so we use a class with the same properties.
#[napi]
pub struct ImageDecodeResult {
  /// The decoded image as a VideoFrame
  pub(super) image: VideoFrame,
  /// Whether the image is fully decoded
  pub(super) complete: bool,
}

#[napi]
impl ImageDecodeResult {
  /// Get the decoded image
  #[napi(getter)]
  pub fn image(&self, env: Env) -> Result<VideoFrame> {
    self.image.clone_frame(env)
  }

  /// Get whether the decode is complete
  #[napi(getter)]
  pub fn complete(&self) -> bool {
    self.complete
  }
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

  Err(Error::new(
    Status::GenericFailure,
    format!("Unsupported image type: {}", mime_type),
  ))
}
