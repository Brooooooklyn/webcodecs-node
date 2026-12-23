//! The frame of a BMP

use super::failure::{incomplete_data, reject_metadata};
use super::pixels::{bgra_frame, frame_fits};
use super::state::{CachedFrame, ImageDecoderInner};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::bmp_decoder::{self, BmpDecoder};
use napi::bindgen_prelude::*;
use std::sync::{Arc, Mutex};

/// The frame of a BMP, decoded like Chrome decodes it. While more data can come, it is pending
/// while its data ends early.
pub(super) fn bmp_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  data: &[u8],
  data_complete: bool,
) -> Result<Vec<CachedFrame>> {
  let bmp = match BmpDecoder::new(data) {
    Ok(bmp) => bmp,
    Err(bmp_decoder::TRUNCATED) if !data_complete => return Err(incomplete_data()),
    Err(error) => return Err(reject_metadata(inner, error == bmp_decoder::TRUNCATED)),
  };
  let format = if bmp.has_alpha() {
    VideoPixelFormat::BGRA
  } else {
    VideoPixelFormat::BGRX
  };
  // an image too large for a frame only has its data checked (see `frame_fits`)
  let fits = frame_fits(bmp.width(), bmp.height());
  let pixels = if fits {
    bmp.decode()
  } else {
    bmp.check().map(|()| Vec::new())
  };
  let frame = match pixels {
    Err(bmp_decoder::TRUNCATED) if !data_complete => return Ok(vec![CachedFrame::Pending]),
    Ok(pixels) if fits => bgra_frame(bmp.width(), bmp.height(), &pixels, 0),
    _ => None,
  };
  Ok(vec![match frame {
    Some(frame) => CachedFrame::Decoded {
      frame: frame.into_shared(),
      format,
      duration: None,
    },
    None => CachedFrame::Failed { required: None },
  }])
}
