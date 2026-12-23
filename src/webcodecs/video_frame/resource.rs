//! The pixels of a VideoFrame, shared by its clones.

use std::sync::Arc;

use napi::bindgen_prelude::*;
use parking_lot::RwLock;

use crate::codec::{Frame, Scaler};
use crate::webcodecs::error::not_supported_error;

use super::VideoPixelFormat;

/// Owned native image data with no eight-bit staging or public pixel-format alias.
#[derive(Clone)]
pub(super) enum VideoFrameResource {
  Software {
    frame: Arc<RwLock<Frame>>,
    format: VideoPixelFormat,
  },
  Rgba16Float {
    width: u32,
    height: u32,
    pixels: Arc<[u16]>,
  },
}

impl VideoFrameResource {
  pub(super) fn dimensions(&self) -> (u32, u32) {
    match self {
      Self::Software { frame, .. } => {
        let frame = frame.read();
        (frame.width(), frame.height())
      }
      Self::Rgba16Float { width, height, .. } => (*width, *height),
    }
  }

  pub(super) fn format(&self) -> Option<VideoPixelFormat> {
    match self {
      Self::Software { format, .. } => Some(*format),
      Self::Rgba16Float { .. } => None,
    }
  }

  pub(super) fn software(&self) -> Result<(&Arc<RwLock<Frame>>, VideoPixelFormat)> {
    match self {
      Self::Software { frame, format } => Ok((frame, *format)),
      Self::Rgba16Float { .. } => Err(not_supported_error(
        "opaque float image cannot be copied to a WebCodecs pixel format",
      )),
    }
  }

  pub(super) fn discard_alpha(&self) -> Result<Self> {
    match self {
      Self::Software { frame, format } if format.has_alpha() => {
        let source = frame.read();
        let target_format = format.without_alpha();
        let scaler = Scaler::new_converter(
          source.width(),
          source.height(),
          format.to_av_format(),
          target_format.to_av_format(),
        )
        .map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to create converter for alpha discard: {}", e),
          )
        })?;
        let converted = scaler.scale_alloc(&source).map_err(|e| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to convert frame for alpha discard: {}", e),
          )
        })?;
        Ok(Self::Software {
          frame: converted.into_shared(),
          format: target_format,
        })
      }
      Self::Rgba16Float {
        width,
        height,
        pixels,
      } => {
        let mut pixels = pixels.to_vec();
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
          *alpha = 0x3c00;
        }
        Ok(Self::Rgba16Float {
          width: *width,
          height: *height,
          pixels: pixels.into(),
        })
      }
      _ => Ok(self.clone()),
    }
  }
}
