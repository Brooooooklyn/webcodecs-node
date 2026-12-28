//! What `new VideoFrame()` does with each source, and frames from decoders.

use std::sync::Arc;

use napi::bindgen_prelude::*;

use crate::codec::Frame;
use crate::webcodecs::buffer_source::{self, RawBufferSource};
use crate::webcodecs::encoded_video_chunk::AlphaOption;
use crate::webcodecs::error::{DOMExceptionName, dom_exception, type_error};
use crate::webcodecs::orientation::Orientation;
use crate::webcodecs::webidl::{FromDictionary, Instance};

use super::color_space::color_space_from_frame;
use super::geometry::{
  MAX_CANVAS, Rect, is_display_size_within_limits, parse_display_size, parse_rotation,
  parse_visible_rect,
};
use super::init::VideoFrameConstructorInit;
use super::layout::{resolve_layout, row_bytes, row_count};
use super::resource::{VideoFrameResource, set_packed_rgb_opaque};
use super::{PlaneLayout, VideoColorSpace, VideoFrame, VideoFrameInner, VideoPixelFormat};

/// A @napi-rs/canvas Canvas, found by duck typing: width, height and a data() method, but no
/// codedWidth/naturalWidth. Only objects are probed, so no exception is left pending.
fn canvas_source<'env>(source: &Unknown<'env>) -> Option<Object<'env>> {
  if !matches!(
    source.get_type(),
    Ok(ValueType::Object | ValueType::Function)
  ) {
    return None;
  }
  let source = source.coerce_to_object().ok()?;
  let has = |name| source.has_named_property(name).unwrap_or(false);
  if !(has("width") && has("height") && has("data")) || has("codedWidth") || has("naturalWidth") {
    return None;
  }
  // Canvas.data() is a method, ImageData.data a property.
  let data = source.get_named_property::<Unknown>("data").ok()?;
  (data.get_type().ok()? == ValueType::Function).then_some(source)
}

impl VideoFrame {
  pub(super) fn from_source(env: Env, source: Unknown, init: Unknown) -> Result<Self> {
    // The type tag tells a VideoFrame, also one of a second copy of this package. `instanceof` would
    // only know the class of this copy.
    let is_video_frame = Instance::<VideoFrame>::convert(source).is_ok();
    let buffer_source = || unsafe { buffer_source::inspect(env.raw(), source.raw()) };
    // Only the kind of source counts here: the init getters below can change the bytes.
    let is_buffer = !is_video_frame && buffer_source()?.is_some();
    let canvas = if is_video_frame || is_buffer {
      None
    } else {
      canvas_source(&source)
    };
    let not_a_source = || {
      type_error(
        "First argument must be a VideoFrame, a Canvas, or a BufferSource (an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView)",
      )
    };
    if !is_video_frame && !is_buffer && canvas.is_none() {
      // Something that only inherits from VideoFrame gets an error of its own.
      if VideoFrame::instance_of(&env, &source)? {
        Instance::<VideoFrame>::convert(source)?;
      }
      return Err(not_a_source());
    }
    // The source picks the dictionary, which is converted before any step below.
    let init = match init.get_type()? {
      ValueType::Undefined => None,
      _ if is_buffer => Some(VideoFrameConstructorInit::convert(init)?),
      _ => Some(VideoFrameConstructorInit::from_image(init)?),
    };

    if is_video_frame {
      let source = Instance::<VideoFrame>::convert(source)?;
      return Self::from_video_frame(&source, init.unwrap_or_default());
    }
    if let Some(canvas) = canvas {
      return Self::from_canvas(env, canvas, init);
    }
    let data = buffer_source()?.ok_or_else(not_a_source)?;
    let init = init.ok_or_else(|| type_error("init is required when creating from buffer"))?;
    Self::from_buffer(env, &data, init)
  }

  /// `new VideoFrame(data, init)`. `data` is read in place, so nothing here runs JS before the
  /// copy.
  fn from_buffer(
    env: Env,
    data: &RawBufferSource,
    init: VideoFrameConstructorInit,
  ) -> Result<Self> {
    let required = |name: &str| type_error(&format!("{name} is required"));
    let format = init.format.ok_or_else(|| required("format"))?;
    let width = init.coded_width.ok_or_else(|| required("codedWidth"))?;
    let height = init.coded_height.ok_or_else(|| required("codedHeight"))?;
    let timestamp = init.timestamp.ok_or_else(|| required("timestamp"))?;

    // Like Chrome, check everything first: a call that throws detaches nothing.
    if width == 0 {
      return Err(type_error("codedWidth must be greater than 0"));
    }
    if height == 0 {
      return Err(type_error("codedHeight must be greater than 0"));
    }
    // Chrome's limit on the area. Its limit of 32767 on each side is not applied: such frames have
    // always been accepted here. FFmpeg may still refuse the size below.
    if u64::from(width) * u64::from(height) > MAX_CANVAS {
      return Err(type_error(&format!(
        "Coded size {width} x {height} exceeds implementation limit."
      )));
    }
    let visible = parse_visible_rect(
      Rect::of_size((width, height)),
      init.visible_rect.as_ref(),
      (width, height),
      format,
    )?;
    let (layout, size) = resolve_layout(format, width, height, init.layout)?;
    if data.is_detached()? {
      return Err(type_error("data is detached"));
    }
    if data.len() < size {
      return Err(type_error(&format!(
        "data is too small: need {size} bytes, got {}",
        data.len()
      )));
    }
    // Store the natural (unrotated) size. Explicit displayWidth/displayHeight are
    // taken as the natural size too, like Chromium (the spec text stores them as
    // already rotated). The displayWidth/displayHeight getters apply rotation.
    let (display_width, display_height) =
      parse_display_size(init.display_width, init.display_height)?
        .unwrap_or((visible.width, visible.height));

    let mut frame = Frame::new_video(width, height, format.to_av_format()).map_err(|error| {
      let message = format!(
        "Failed to create a VideoFrame with format {format:?} and coded size {width} x {height}: {error}"
      );
      dom_exception(DOMExceptionName::OperationError, &message)
    })?;
    data.read(|bytes| copy_planes(&mut frame, bytes, format, (width, height), &layout))?;
    // When created from a Canvas with `alpha: 'discard'`, replace alpha with 255 on the owned
    // native frame instead of mutating the caller's JS buffer in place.
    if init.alpha == Some(AlphaOption::Discard) && format == VideoPixelFormat::RGBX {
      set_packed_rgb_opaque(&mut frame)?;
    }

    // https://w3c.github.io/webcodecs/#videoframe-pick-color-space
    let color_space = if init.color_space.is_some() {
      VideoColorSpace::from_init(init.color_space)
    } else if format.is_rgb() {
      VideoColorSpace::srgb()
    } else {
      VideoColorSpace::rec709()
    };

    if let Some(transfer) = init.transfer {
      transfer.detach(&env)?;
    }

    let inner = VideoFrameInner {
      resource: VideoFrameResource::from_frame(Arc::new(frame), format),
      visible,
      display_width,
      display_height,
      rotation: parse_rotation(init.rotation.unwrap_or(0.0)),
      flip: init.flip.unwrap_or(false),
      color_space,
    };
    Ok(Self::from_inner(timestamp, init.duration, inner))
  }

  /// `new VideoFrame(canvas, init)`, whose pixels canvas.data() returns as RGBA. As the
  /// specification says for a canvas, the timestamp is required.
  fn from_canvas(
    env: Env,
    canvas: Object,
    init: Option<VideoFrameConstructorInit>,
  ) -> Result<Self> {
    let size = |name: &str| {
      let size = canvas.get::<u32>(name).ok().flatten();
      size.ok_or_else(|| Error::new(Status::InvalidArg, format!("Canvas has no {name} property")))
    };
    let (width, height) = (size("width")?, size("height")?);
    if width == 0 || height == 0 {
      return Err(dom_exception(
        DOMExceptionName::InvalidStateError,
        "The canvas has no pixels",
      ));
    }

    let init = init
      .ok_or_else(|| type_error("init with timestamp is required when creating from Canvas"))?;
    if init.timestamp.is_none() {
      return Err(type_error(
        "timestamp is required when creating VideoFrame from Canvas",
      ));
    }

    let data: Function<(), Unknown> = canvas
      .get_named_property("data")
      .map_err(|_| Error::from_reason("Failed to get Canvas.data method"))?;
    let pixels = data
      .apply(canvas, ())
      .map_err(|_| Error::from_reason("Canvas.data() call failed"))?;
    let pixels = unsafe { buffer_source::inspect(env.raw(), pixels.raw())? }
      .ok_or_else(|| type_error("Canvas.data() did not return a buffer"))?;
    let expected = (width as usize)
      .checked_mul(height as usize)
      .and_then(|n| n.checked_mul(4))
      .ok_or_else(|| {
        type_error(&format!(
          "Canvas size {width} x {height} exceeds implementation limit."
        ))
      })?;
    if pixels.len() < expected {
      return Err(type_error(&format!(
        "Canvas data buffer too small: need {expected} bytes, got {}",
        pixels.len()
      )));
    }

    // "When alpha is 'discard', the alpha plane should be discarded and replaced with an opaque
    // alpha value (255)." `from_buffer` copies the pixels first (supporting SharedArrayBuffer and
    // leaving the caller's buffer untouched) and then sets alpha to 255 on the owned frame.
    let format = if init.alpha == Some(AlphaOption::Discard) {
      VideoPixelFormat::RGBX
    } else {
      VideoPixelFormat::RGBA
    };
    let init = VideoFrameConstructorInit {
      format: Some(format),
      coded_width: Some(width),
      coded_height: Some(height),
      ..init
    };
    Self::from_buffer(env, &pixels, init)
  }

  /// `new VideoFrame(frame, init)`
  fn from_video_frame(source: &VideoFrame, init: VideoFrameConstructorInit) -> Result<Self> {
    let inner = source.with_inner(|source| {
      let resource = if init.alpha == Some(AlphaOption::Discard) {
        source.resource.discard_alpha()?
      } else {
        source.resource.clone()
      };
      // Opaque RGBA has one-pixel alignment even though it has no public format.
      let alignment_format = resource.format().unwrap_or(VideoPixelFormat::RGBA);
      let visible = parse_visible_rect(
        source.visible,
        init.visible_rect.as_ref(),
        resource.dimensions(),
        alignment_format,
      )?;

      // "Add Rotations": a flipped base turns the other way.
      let init_rotation = parse_rotation(init.rotation.unwrap_or(0.0));
      let rotation = if source.flip {
        source.rotation - init_rotation
      } else {
        source.rotation + init_rotation
      };

      let explicit_size = parse_display_size(init.display_width, init.display_height)?;
      let (display_width, display_height) = match explicit_size {
        Some(size) => size,
        None if init.visible_rect.is_some() => scaled_display_size(source, visible)?,
        None => (source.display_width, source.display_height),
      };

      Ok(VideoFrameInner {
        resource,
        visible,
        display_width,
        display_height,
        rotation: parse_rotation(rotation),
        flip: source.flip != init.flip.unwrap_or(false),
        color_space: source.color_space.clone(),
      })
    })?;
    Ok(Self::from_inner(
      init.timestamp.unwrap_or(source.timestamp_us),
      init.duration.or(source.duration_us),
      inner,
    ))
  }

  /// A frame from a decoder, with the colour space of `frame`. `format` must describe the memory of
  /// `frame` (see `decoded_frame::decoded_frame_format`).
  pub(crate) fn from_decoded(
    frame: Frame,
    format: VideoPixelFormat,
    timestamp_us: i64,
    duration_us: Option<i64>,
    rotation: f64,
    flip: bool,
  ) -> Self {
    let color_space = color_space_from_frame(&frame);
    let inner = VideoFrameInner {
      rotation: parse_rotation(rotation),
      flip,
      ..VideoFrameInner::of_frame(Arc::new(frame), format, color_space)
    };
    Self::from_inner(timestamp_us, duration_us, inner)
  }

  /// Like `from_decoded`, for a frame that others have too (the cache of ImageDecoder)
  pub(crate) fn from_shared(
    frame: Arc<Frame>,
    format: VideoPixelFormat,
    timestamp_us: i64,
    duration_us: Option<i64>,
    color_space: VideoColorSpace,
    orientation: Orientation,
  ) -> Self {
    let inner = VideoFrameInner {
      rotation: orientation.rotation.into(),
      flip: orientation.flip,
      ..VideoFrameInner::of_frame(frame, format, color_space)
    };
    Self::from_inner(timestamp_us, duration_us, inner)
  }
}

impl VideoFrameInner {
  /// All of `frame`, upright and in its own size.
  fn of_frame(frame: Arc<Frame>, format: VideoPixelFormat, color_space: VideoColorSpace) -> Self {
    let resource = VideoFrameResource::from_frame(frame, format);
    let (width, height) = resource.dimensions();
    Self {
      resource,
      visible: Rect::of_size((width, height)),
      display_width: width,
      display_height: height,
      rotation: 0.0,
      flip: false,
      color_space,
    }
  }
}

/// The display size of `source` for another visible rect: scaled by as much as that is larger or
/// smaller, like Chromium's ParsedVideoFrameInit (spec step 8.5).
fn scaled_display_size(source: &VideoFrameInner, visible: Rect) -> Result<(u32, u32)> {
  let scaled = |display: u32, visible: u32, source_visible: u32| {
    if source_visible == 0 {
      return f64::from(visible);
    }
    let scale = f64::from(visible) / f64::from(source_visible);
    (f64::from(display) * scale).round()
  };
  let width = scaled(source.display_width, visible.width, source.visible.width);
  let height = scaled(source.display_height, visible.height, source.visible.height);
  if width == 0.0 {
    return Err(type_error("computed displayWidth must be nonzero"));
  }
  if height == 0.0 {
    return Err(type_error("computed displayHeight must be nonzero"));
  }
  // Chromium cannot wrap a frame whose natural size exceeds the media limits and throws
  // OperationError. Checking here also keeps the casts below exact.
  if !is_display_size_within_limits(width, height) {
    let message = format!(
      "Failed to create a VideoFrame: computed display size {width}x{height} exceeds implementation limit."
    );
    return Err(dom_exception(DOMExceptionName::OperationError, &message));
  }
  Ok((width as u32, height as u32))
}

/// Copies the planes of `data` into a new frame of the same format. `layout` comes from
/// `resolve_layout`, and `data` is at least as large as the size it returned.
fn copy_planes(
  frame: &mut Frame,
  data: &[u8],
  format: VideoPixelFormat,
  (width, height): (u32, u32),
  layout: &[PlaneLayout],
) -> Result<()> {
  for (index, PlaneLayout { offset, stride }) in layout.iter().enumerate() {
    let row_bytes = row_bytes(format, width, index as u32) as usize;
    let rows = row_count(format, height, index as u32) as usize;
    let linesize = frame.linesize(index) as usize;
    let plane = frame
      .plane_data_mut(index)
      .ok_or_else(|| Error::from_reason(format!("Failed to get plane {index}")))?;
    for row in 0..rows {
      let source = *offset as usize + row * *stride as usize;
      plane[row * linesize..][..row_bytes].copy_from_slice(&data[source..][..row_bytes]);
    }
  }
  Ok(())
}
