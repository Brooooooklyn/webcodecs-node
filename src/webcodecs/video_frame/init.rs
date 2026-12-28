//! VideoFrameBufferInit and VideoFrameInit.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::webcodecs::buffer_source::TransferList;
use crate::webcodecs::encoded_video_chunk::AlphaOption;
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, double, enforced_long_long, enforced_unsigned_long,
  enforced_unsigned_long_long, enumeration, sequence,
};

use super::{DOMRectInit, PlaneLayout, VideoColorSpaceInit, VideoFrameMetadata, VideoPixelFormat};

/// Options for creating a VideoFrame from an image source (VideoFrameInit per spec)
#[napi(object, object_from_js = false)]
#[expect(dead_code, reason = "only a type for index.d.ts")]
pub struct VideoFrameInit {
  /// Timestamp in microseconds (optional when creating from another VideoFrame; required when creating from a Canvas)
  pub timestamp: Option<i64>,
  /// Duration in microseconds (optional)
  pub duration: Option<i64>,
  /// Alpha handling: "keep" (default) or "discard"
  #[napi(ts_type = "AlphaOption")]
  pub alpha: Option<String>,
  /// Visible rect (optional)
  pub visible_rect: Option<DOMRectInit>,
  /// Rotation in degrees clockwise (0, 90, 180, 270) - default 0
  pub rotation: Option<f64>,
  /// Horizontal flip - default false
  pub flip: Option<bool>,
  /// Display width (optional)
  pub display_width: Option<u32>,
  /// Display height (optional)
  pub display_height: Option<u32>,
  /// Metadata associated with the frame
  pub metadata: Option<VideoFrameMetadata>,
}

/// Unified init type for VideoFrame constructor
/// Handles both VideoFrameBufferInit (buffer) and VideoFrameInit (frame clone) cases
/// Required field validation happens in constructor based on source type
#[derive(Default)]
pub struct VideoFrameConstructorInit {
  // Fields from VideoFrameBufferInit (required for buffer, optional for frame clone)
  pub format: Option<VideoPixelFormat>,
  pub coded_width: Option<u32>,
  pub coded_height: Option<u32>,
  pub timestamp: Option<i64>,
  // Optional fields (both cases)
  pub duration: Option<i64>,
  pub layout: Option<Vec<PlaneLayout>>,
  pub visible_rect: Option<DOMRectInit>,
  pub rotation: Option<f64>,
  pub flip: Option<bool>,
  pub display_width: Option<u32>,
  pub display_height: Option<u32>,
  pub color_space: Option<VideoColorSpaceInit>,
  pub(super) transfer: Option<TransferList>,
  // Only for frame clone (VideoFrameInit)
  pub alpha: Option<AlphaOption>,
}

/// VideoFrameBufferInit, for a frame from a BufferSource.
impl FromDictionary<'_> for VideoFrameConstructorInit {
  const NAME: &'static str = "VideoFrameBufferInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let coded_height = init.get("codedHeight", enforced_unsigned_long)?;
    let coded_width = init.get("codedWidth", enforced_unsigned_long)?;
    let color_space = init.get("colorSpace", VideoColorSpaceInit::convert)?;
    let display_height = init.get("displayHeight", enforced_unsigned_long)?;
    let display_width = init.get("displayWidth", enforced_unsigned_long)?;
    let duration = init.get("duration", enforced_unsigned_long_long)?;
    let flip = init.get("flip", boolean)?;
    let format = init.get("format", enumeration)?;
    let layout = init.get("layout", |layout| sequence(layout, PlaneLayout::convert))?;
    let rotation = init.get("rotation", double)?;
    let timestamp = init.get("timestamp", enforced_long_long)?;
    let transfer = init.get("transfer", TransferList::convert)?;
    let visible_rect = init.get("visibleRect", DOMRectInit::convert)?;
    Ok(Self {
      format,
      coded_width,
      coded_height,
      timestamp,
      duration,
      layout,
      visible_rect,
      rotation,
      flip,
      display_width,
      display_height,
      color_space,
      transfer,
      alpha: None,
    })
  }
}

impl VideoFrameConstructorInit {
  /// VideoFrameInit, for a frame from another one or from a canvas.
  pub(super) fn from_image(value: Unknown) -> Result<Self> {
    let init = Dictionary::new(value, "VideoFrameInit")?;
    let alpha = init.get("alpha", enumeration)?;
    let display_height = init.get("displayHeight", enforced_unsigned_long)?;
    let display_width = init.get("displayWidth", enforced_unsigned_long)?;
    let duration = init.get("duration", enforced_unsigned_long_long)?;
    let flip = init.get("flip", boolean)?;
    let rotation = init.get("rotation", double)?;
    let timestamp = init.get("timestamp", enforced_long_long)?;
    let visible_rect = init.get("visibleRect", DOMRectInit::convert)?;
    Ok(Self {
      timestamp,
      duration,
      visible_rect,
      rotation,
      flip,
      display_width,
      display_height,
      // Not in the dictionary, but the canvas constructor honours it.
      color_space: init.get("colorSpace", VideoColorSpaceInit::convert)?,
      alpha,
      ..Default::default()
    })
  }
}
