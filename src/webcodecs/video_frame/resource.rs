//! The pixels of a VideoFrame, shared by its clones.

use std::sync::Arc;

use napi::bindgen_prelude::*;

use crate::codec::{Frame, Scaler};
use crate::webcodecs::error::not_supported_error;
use crate::webcodecs::external_memory::ExternalMemory;

use super::VideoPixelFormat;

/// Owned native image data with no eight-bit staging or public pixel-format alias.
#[derive(Clone)]
pub(super) struct VideoFrameResource {
  pixels: Pixels,
  memory: Arc<ExternalMemory>,
}

#[derive(Clone)]
enum Pixels {
  Software {
    frame: Arc<Frame>,
    format: VideoPixelFormat,
  },
  Rgba16Float {
    width: u32,
    height: u32,
    pixels: Arc<[u16]>,
  },
}

impl From<Pixels> for VideoFrameResource {
  fn from(pixels: Pixels) -> Self {
    Self {
      pixels,
      memory: Arc::default(),
    }
  }
}

impl VideoFrameResource {
  pub(super) fn from_frame(frame: Arc<Frame>, format: VideoPixelFormat) -> Self {
    Pixels::Software { frame, format }.into()
  }

  pub(super) fn from_rgba16_float((width, height): (u32, u32), pixels: Arc<[u16]>) -> Self {
    let pixels = Pixels::Rgba16Float {
      width,
      height,
      pixels,
    };
    pixels.into()
  }

  /// Tells V8 of the memory. JS thread
  pub(super) fn report_memory(&self, env: sys::napi_env) {
    let bytes = match &self.pixels {
      Pixels::Software { frame, .. } => frame.byte_size(),
      Pixels::Rgba16Float { pixels, .. } => size_of_val(&**pixels),
    };
    self.memory.report_open(env, bytes);
  }

  pub(super) fn dimensions(&self) -> (u32, u32) {
    match &self.pixels {
      Pixels::Software { frame, .. } => (frame.width(), frame.height()),
      Pixels::Rgba16Float { width, height, .. } => (*width, *height),
    }
  }

  pub(super) fn format(&self) -> Option<VideoPixelFormat> {
    match &self.pixels {
      Pixels::Software { format, .. } => Some(*format),
      Pixels::Rgba16Float { .. } => None,
    }
  }

  pub(super) fn software(&self) -> Result<&Arc<Frame>> {
    match &self.pixels {
      Pixels::Software { frame, .. } => Ok(frame),
      Pixels::Rgba16Float { .. } => Err(not_supported_error(
        "opaque float image cannot be copied to a WebCodecs pixel format",
      )),
    }
  }

  pub(super) fn rgba16_float(&self) -> Result<&[u16]> {
    match &self.pixels {
      Pixels::Rgba16Float { pixels, .. } => Ok(pixels),
      Pixels::Software { .. } => Err(not_supported_error(
        "VideoFrame does not contain an rgba16float image",
      )),
    }
  }

  pub(super) fn discard_alpha(&self) -> Result<Self> {
    match &self.pixels {
      Pixels::Software { frame, format } if format.has_alpha() => {
        let target_format = format.without_alpha();
        let scaler = Scaler::new_converter(
          frame.width(),
          frame.height(),
          format.to_av_format(),
          target_format.to_av_format(),
        )
        .map_err(|e| {
          Error::from_reason(format!(
            "Failed to create converter for alpha discard: {}",
            e
          ))
        })?;
        let converted = scaler.scale_alloc(frame).map_err(|e| {
          Error::from_reason(format!("Failed to convert frame for alpha discard: {}", e))
        })?;
        Ok(Self::from_frame(Arc::new(converted), target_format))
      }
      Pixels::Rgba16Float {
        width,
        height,
        pixels,
      } => {
        let mut pixels = pixels.to_vec();
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
          *alpha = 0x3c00;
        }
        Ok(Self::from_rgba16_float((*width, *height), pixels.into()))
      }
      _ => Ok(self.clone()),
    }
  }
}
