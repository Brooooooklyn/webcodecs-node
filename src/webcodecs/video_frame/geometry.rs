//! Visible rect, display size and rotation: the rules of the specification and of Chrome.

use napi::bindgen_prelude::*;

use crate::webcodecs::error::type_error;

use super::pixel_format::get_subsampling_factors;
use super::{DOMRectInit, DOMRectReadOnly, VideoPixelFormat};

/// A part of a picture, in pixels
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rect {
  pub(super) x: u32,
  pub(super) y: u32,
  pub(super) width: u32,
  pub(super) height: u32,
}

impl Rect {
  pub(super) fn of_size((width, height): (u32, u32)) -> Self {
    Self {
      x: 0,
      y: 0,
      width,
      height,
    }
  }
}

impl From<Rect> for DOMRectReadOnly {
  fn from(rect: Rect) -> Self {
    let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    Self {
      x,
      y,
      width,
      height,
    }
  }
}

/// "Parse Visible Rect" of the specification, for a picture of `coded_size`. `default_rect` is one
/// that is known to fit.
pub(super) fn parse_visible_rect(
  default_rect: Rect,
  override_rect: Option<&DOMRectInit>,
  (coded_width, coded_height): (u32, u32),
  format: VideoPixelFormat,
) -> Result<Rect> {
  let Some((x, y, width, height)) = override_rect.map(DOMRectInit::values) else {
    return Ok(default_rect);
  };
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

  Ok(Rect {
    x: x as u32,
    y: y as u32,
    width: width as u32,
    height: height as u32,
  })
}

/// Parse rotation value per W3C spec algorithm
/// Rounds to the nearest multiple of 90 (ties towards positive infinity), normalized to 0-270.
///
/// Same steps as Chromium's media::VideoTransformation(double, bool): flooring first keeps every
/// step exact, so huge values and negative ties (-315 -> 90) round like the spec says.
pub(crate) fn parse_rotation(rotation: f64) -> f64 {
  // An integer in (-360, 360); `%` on f64 is C fmod. Non-finite input (the VideoFrame
  // constructors reject it) gives NaN, which the cast turns into 0, so rotation 0.
  let bounded = rotation.floor() % 360.0;
  // Add 360 to make it non-negative and 45 to round ties up: quarter turns in [0, 8].
  let quarter_turns = (bounded as i32 + 360 + 45) / 90;
  f64::from((quarter_turns % 4) * 90)
}

/// Chromium media::limits::kMaxDimension and kMaxCanvas (media/base/limits.h)
const MAX_DIMENSION: u32 = (1 << 15) - 1;
pub(super) const MAX_CANVAS: u64 = (1 << 29) - 1;

/// Whether a display size fits Chromium's media::VideoFrame size limits.
pub(super) fn is_display_size_within_limits(width: f64, height: f64) -> bool {
  let max = f64::from(MAX_DIMENSION);
  width <= max && height <= max && width * height <= MAX_CANVAS as f64
}

/// Validates an explicit displayWidth/displayHeight pair like Chromium's
/// ParseAndValidateDisplaySize: both or neither, nonzero, within media limits.
pub(super) fn parse_display_size(
  width: Option<u32>,
  height: Option<u32>,
) -> Result<Option<(u32, u32)>> {
  let (width, height) = match (width, height) {
    (None, None) => return Ok(None),
    (None, Some(_)) => return Err(type_error("displayHeight specified without displayWidth.")),
    (Some(_), None) => return Err(type_error("displayWidth specified without displayHeight.")),
    (Some(width), Some(height)) => (width, height),
  };
  if width == 0 {
    return Err(type_error("displayWidth must be nonzero."));
  }
  if height == 0 {
    return Err(type_error("displayHeight must be nonzero."));
  }
  if !is_display_size_within_limits(width.into(), height.into()) {
    return Err(type_error(&format!(
      "Invalid display size ({width}, {height}); exceeds implementation limit."
    )));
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

/// Whether a VideoFrame whose visible size is `size` can be shown with this ratio.
pub(crate) fn is_display_aspect_within_limits(size: (u32, u32), aspect: (u32, u32)) -> bool {
  natural_size_for_display_aspect(size.0, size.1, aspect.0, aspect.1)
    .is_some_and(|(width, height)| is_display_size_within_limits(width, height))
}
