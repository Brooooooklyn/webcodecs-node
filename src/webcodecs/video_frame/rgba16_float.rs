//! Opaque RGBA16Float frames, for native canvas and image packages.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::webcodecs::buffer_source::{self, RawBufferSource};
use crate::webcodecs::encoded_video_chunk::AlphaOption;
use crate::webcodecs::error::{throw_as_native_error, type_error};
use crate::webcodecs::external_memory::KeepsMemory;
use crate::webcodecs::webidl::{Dictionary, FromDictionary, Instance, enumeration};

use super::geometry::{Rect, parse_display_size, parse_rotation, parse_visible_rect};
use super::init::VideoFrameConstructorInit;
use super::resource::VideoFrameResource;
use super::{VideoColorSpace, VideoFrame, VideoFrameInner, VideoPixelFormat};

/// Native canvas-provider interop, separate from the browser VideoFrame interface.
#[napi(
  catch_unwind,
  js_name = "createVideoFrameFromRGBA16Float",
  ts_args_type = "data: Uint16Array, init: Omit<VideoFrameBufferInit, 'format' | 'layout' | 'transfer'> & {rotation?: number; flip?: boolean; alpha?: 'keep' | 'discard'}"
)]
// Only napi's registration refers to it, and `cargo test` builds leave that out.
#[cfg_attr(test, allow(dead_code))]
pub fn create_video_frame_from_rgba16_float(
  env: Env,
  data: Unknown,
  init: Unknown,
) -> Result<VideoFrame> {
  let create = || {
    let init = Dictionary::new(init, "VideoFrameBufferInit")?;
    let alpha = init.get("alpha", enumeration)?;
    let init = VideoFrameConstructorInit {
      alpha,
      ..FromDictionary::read(&init)?
    };
    // Look for the samples only after `init` is converted: its getters may detach the buffer.
    let data = unsafe { buffer_source::inspect_uint16_array(env.raw(), data.raw())? };
    let frame = VideoFrame::from_rgba16_float(&data, init)?;
    frame.report_memory();
    Ok(frame)
  };
  create().map_err(|error| throw_as_native_error(&env, error))
}

/// Native image-consumer interop: copies the half-float bits of an RGBA16Float frame into a new
/// `Uint16Array`. Returns the whole coded image; `visibleRect` is ignored. Throws a TypeError if
/// `frame` is not a VideoFrame, InvalidStateError if it is closed, and NotSupportedError if it does
/// not hold an RGBA16Float image.
#[napi(
  catch_unwind,
  js_name = "copyVideoFrameRGBA16Float",
  ts_args_type = "frame: VideoFrame",
  ts_return_type = "Uint16Array"
)]
#[cfg_attr(test, allow(dead_code))]
pub fn copy_video_frame_rgba16_float<'env>(
  env: &'env Env,
  frame: Instance<VideoFrame>,
) -> Result<Unknown<'env>> {
  frame
    .copy_rgba16_float(env)
    .map_err(|error| throw_as_native_error(env, error))
}

impl VideoFrame {
  /// Native host interop for a retained rgba16float canvas image.
  /// Public WebCodecs pixel formats intentionally have no alias for this resource.
  fn from_rgba16_float(data: &RawBufferSource, init: VideoFrameConstructorInit) -> Result<Self> {
    let required = |name: &str| type_error(&format!("{name} is required"));
    let width = init.coded_width.ok_or_else(|| required("codedWidth"))?;
    let height = init.coded_height.ok_or_else(|| required("codedHeight"))?;
    let timestamp = init.timestamp.ok_or_else(|| required("timestamp"))?;
    let expected = (width as usize)
      .checked_mul(height as usize)
      .and_then(|n| n.checked_mul(4))
      .filter(|_| width > 0 && height > 0)
      .ok_or_else(|| type_error("invalid rgba16float image dimensions"))?;
    if data.len() / 2 != expected {
      return Err(type_error(
        "rgba16float image size does not match its dimensions",
      ));
    }
    if init.format.is_some() || init.layout.is_some() || init.transfer.is_some() {
      return Err(type_error(
        "rgba16float images do not use a public buffer format, layout or transfer list",
      ));
    }
    let visible = parse_visible_rect(
      Rect::of_size((width, height)),
      init.visible_rect.as_ref(),
      (width, height),
      VideoPixelFormat::RGBA,
    )?;
    let (display_width, display_height) =
      parse_display_size(init.display_width, init.display_height)?
        .unwrap_or((visible.width, visible.height));
    let samples = data.read(|bytes| {
      let samples = bytes.as_chunks().0.iter().copied();
      Ok(samples.map(u16::from_ne_bytes).collect())
    })?;
    let resource = VideoFrameResource::from_rgba16_float((width, height), samples);
    let resource = match init.alpha {
      Some(AlphaOption::Discard) => resource.discard_alpha()?,
      _ => resource,
    };
    let color_space = match init.color_space {
      Some(color) => VideoColorSpace::from_init(Some(color)),
      None => VideoColorSpace::srgb(),
    };
    let inner = VideoFrameInner {
      resource,
      visible,
      display_width,
      display_height,
      rotation: parse_rotation(init.rotation.unwrap_or(0.)),
      flip: init.flip.unwrap_or(false),
      color_space,
    };
    Ok(Self::from_inner(timestamp, init.duration, inner))
  }

  /// Native consumer interop; returns an independent copy without changing public copyTo.
  fn copy_rgba16_float<'env>(&self, env: &'env Env) -> Result<Unknown<'env>> {
    let samples = self.with_inner(|inner| Ok(inner.resource.rgba16_float()?.clone()))?;
    buffer_source::uint16_array_of(env, &samples)
  }
}
