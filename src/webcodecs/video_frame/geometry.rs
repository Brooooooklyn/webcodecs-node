//! Visible rect, display size and rotation: the rules of the specification and of Chrome.

use napi::bindgen_prelude::*;

use crate::webcodecs::error::type_error;

use super::pixel_format::get_subsampling_factors;
use super::{DOMRectInit, VideoPixelFormat};

/// Per W3C spec: Parse Visible Rect algorithm
/// Takes default rect, optional override rect, coded dimensions, and format
/// Returns (left, top, width, height) or error
pub(super) fn parse_visible_rect(
  default_rect: (f64, f64, f64, f64), // (x, y, width, height)
  override_rect: Option<&DOMRectInit>,
  coded_width: u32,
  coded_height: u32,
  format: VideoPixelFormat,
) -> Result<(u32, u32, u32, u32)> {
  let (x, y, width, height) = override_rect.map_or(default_rect, DOMRectInit::values);
  let error = |message: String| Err(type_error(&message));
  if ![x, y, width, height].iter().all(|value| value.is_finite()) {
    return error("visibleRect values must be finite".into());
  }
  // Like Chrome, drop the fractions before anything is checked.
  let (x, y, width, height) = (x.trunc(), y.trunc(), width.trunc(), height.trunc());
  if x < 0.0 || y < 0.0 || width <= 0.0 || height <= 0.0 {
    return error("visibleRect dimensions must be positive".into());
  }

  // In f64: `x + width` can overflow u32, and an out-of-bounds rect must not pass.
  if x + width > f64::from(coded_width) {
    return error("visibleRect.x + width exceeds codedWidth".into());
  }
  if y + height > f64::from(coded_height) {
    return error("visibleRect.y + height exceeds codedHeight".into());
  }

  let (h_factor, v_factor) = get_subsampling_factors(format);
  if x % f64::from(h_factor) != 0.0 || y % f64::from(v_factor) != 0.0 {
    return error(format!(
      "visibleRect offset ({x}, {y}) not aligned for format {format:?} (requires {h_factor}x{v_factor} alignment)"
    ));
  }

  Ok((x as u32, y as u32, width as u32, height as u32))
}

/// Parse rotation value per W3C spec algorithm
/// Rounds to the nearest multiple of 90 (ties towards positive infinity), normalized to 0-270.
///
/// Same steps as Chromium's media::VideoTransformation(double, bool): flooring first keeps every
/// step exact, so huge values and negative ties (-315 -> 90) round like the spec says.
pub(super) fn parse_rotation(rotation: f64) -> f64 {
  // An integer in (-360, 360); `%` on f64 is C fmod. Non-finite input (the VideoFrame
  // constructors reject it) gives NaN, which the cast turns into 0, so rotation 0.
  let bounded = rotation.floor() % 360.0;
  // Add 360 to make it non-negative and 45 to round ties up: quarter turns in [0, 8].
  let quarter_turns = (bounded as i32 + 360 + 45) / 90;
  f64::from((quarter_turns % 4) * 90)
}

/// Chromium media::limits::kMaxDimension and kMaxCanvas (media/base/limits.h)
pub(super) const MAX_DIMENSION: u32 = (1 << 15) - 1;
pub(super) const MAX_CANVAS: u64 = (1 << 29) - 1;

/// Whether a display size fits Chromium's media::VideoFrame size limits.
fn display_size_within_limits(width: u32, height: u32) -> bool {
  width <= MAX_DIMENSION
    && height <= MAX_DIMENSION
    && u64::from(width) * u64::from(height) <= MAX_CANVAS
}

/// Validates an explicit displayWidth/displayHeight pair like Chromium's
/// ParseAndValidateDisplaySize: both or neither, nonzero, within media limits.
/// Returns the TypeError message on failure.
pub(super) fn parse_display_size(
  width: Option<u32>,
  height: Option<u32>,
) -> std::result::Result<Option<(u32, u32)>, String> {
  let (width, height) = match (width, height) {
    (None, None) => return Ok(None),
    (None, Some(_)) => return Err("displayHeight specified without displayWidth.".into()),
    (Some(_), None) => return Err("displayWidth specified without displayHeight.".into()),
    (Some(width), Some(height)) => (width, height),
  };
  if width == 0 {
    return Err("displayWidth must be nonzero.".into());
  }
  if height == 0 {
    return Err("displayHeight must be nonzero.".into());
  }
  if !display_size_within_limits(width, height) {
    return Err(format!(
      "Invalid display size ({}, {}); exceeds implementation limit.",
      width, height
    ));
  }
  Ok(Some((width, height)))
}

/// Natural size for a decoder's displayAspectWidth:displayAspectHeight, like Chromium's
/// VideoAspectRatio::DAR(width, height).GetNaturalSize(visible_rect): grow one side of the
/// visible size until it matches the ratio. None keeps the visible size (Chromium casts the
/// members to int, so a value above i32::MAX makes the ratio invalid).
pub(super) fn natural_size_for_display_aspect(
  visible_width: u32,
  visible_height: u32,
  aspect_width: u32,
  aspect_height: u32,
) -> Option<(f64, f64)> {
  let (aspect_width, aspect_height) = (aspect_width as i32, aspect_height as i32);
  if aspect_height == 0 || visible_width == 0 || visible_height == 0 {
    return None;
  }
  let aspect = f64::from(aspect_width) / f64::from(aspect_height);
  if !aspect.is_finite() || aspect <= 0.0 {
    return None;
  }
  let (mut width, mut height) = (f64::from(visible_width), f64::from(visible_height));
  if aspect >= width / height {
    width = height * aspect;
  } else {
    height = width / aspect;
  }
  let (width, height) = (width.round(), height.round());
  let int_max = f64::from(i32::MAX);
  if width < 1.0 || width > int_max || height < 1.0 || height > int_max {
    return None;
  }
  Some((width, height))
}
