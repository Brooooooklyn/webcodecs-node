//! What `new VideoFrame()` does with each source, and frames from decoders.

use std::sync::Arc;

use napi::bindgen_prelude::*;
use parking_lot::RwLock;

use crate::codec::Frame;
use crate::webcodecs::buffer_source::{self, RawBufferSource};
use crate::webcodecs::encoded_video_chunk::AlphaOption;
use crate::webcodecs::error::{
  DOMExceptionName, throw_dom_exception, throw_invalid_state_error, type_error,
};
use crate::webcodecs::webidl::{FromDictionary, Instance};

use super::color_space::color_space_from_frame;
use super::geometry::{
  MAX_CANVAS, MAX_DIMENSION, parse_display_size, parse_rotation, parse_visible_rect,
};
use super::init::VideoFrameConstructorInit;
use super::resource::VideoFrameResource;
use super::{PlaneLayout, VideoColorSpace, VideoFrame, VideoFrameInner, VideoPixelFormat};

/// Helper to throw TypeError and return an error
fn throw_type_error(env: napi::sys::napi_env, message: &str) -> Error {
  let env_wrapper = Env::from_raw(env);
  let _ = env_wrapper.throw_type_error(message, None);
  Error::new(Status::InvalidArg, message)
}

/// A @napi-rs/canvas Canvas, found by duck typing: width, height and a data() method, but no
/// codedWidth/naturalWidth. Only objects are probed, so no exception is left pending.
fn canvas_source<'env>(source: &Unknown<'env>) -> Option<Object<'env>> {
  if !matches!(
    source.get_type(),
    Ok(ValueType::Object | ValueType::Function)
  ) {
    return None;
  }
  let source_obj = source.coerce_to_object().ok()?;
  let has_width = source_obj.has_named_property("width").unwrap_or(false);
  let has_height = source_obj.has_named_property("height").unwrap_or(false);
  let has_data = source_obj.has_named_property("data").unwrap_or(false);
  let has_coded_width = source_obj.has_named_property("codedWidth").unwrap_or(false);
  let has_natural_width = source_obj
    .has_named_property("naturalWidth")
    .unwrap_or(false);
  if !(has_width && has_height && has_data && !has_coded_width && !has_natural_width) {
    return None;
  }
  // Verify data is a function (Canvas.data() method vs property)
  let data_prop = source_obj.get_named_property::<Unknown>("data").ok()?;
  (data_prop.get_type().unwrap_or(ValueType::Undefined) == ValueType::Function)
    .then_some(source_obj)
}

impl VideoFrame {
  pub(super) fn from_source(env: Env, source: Unknown, init: Unknown) -> Result<Self> {
    // Try VideoFrame first. This is a real `instanceof` check rather than a probe for
    // `codedWidth`: any object could carry that property, and unwrapping a non-VideoFrame
    // would blindly cast a foreign pointer to `&VideoFrame`.
    let is_video_frame = VideoFrame::instance_of(&env, &source).unwrap_or(false);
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
      let video_frame: &VideoFrame = &source;

      // Check if source is closed and throw native DOMException
      {
        let guard = video_frame
          .inner
          .lock()
          .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
        if guard.is_none() {
          return throw_invalid_state_error(&env, "VideoFrame is closed");
        }
      }

      return Self::new_from_video_frame(&env, video_frame, init);
    }

    if let Some(source_obj) = canvas {
      return Self::new_from_canvas(env, source_obj, init);
    }

    let data = buffer_source()?.ok_or_else(not_a_source)?;
    Self::new_from_buffer(env, &data, init)
  }

  /// Internal: Create VideoFrame from buffer data (VideoFrameBufferInit constructor form)
  ///
  /// `data` is read in place, so nothing here runs JS before the copy.
  fn new_from_buffer(
    env: Env,
    data: &RawBufferSource,
    init: Option<VideoFrameConstructorInit>,
  ) -> Result<Self> {
    let required = |name: &str| type_error(&format!("{name} is required"));
    let init = init.ok_or_else(|| type_error("init is required when creating from buffer"))?;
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
    let (visible_left, visible_top, visible_width, visible_height) = parse_visible_rect(
      (0.0, 0.0, width as f64, height as f64),
      init.visible_rect.as_ref(),
      width,
      height,
      format,
    )?;
    let (layout, size) = Self::resolve_layout(format, width, height, init.layout)?;
    if data.is_detached()? {
      return Err(type_error("data is detached"));
    }
    if data.len() < size {
      return Err(type_error(&format!(
        "data is too small: need {} bytes, got {}",
        size,
        data.len()
      )));
    }
    // Store the natural (unrotated) size. Explicit displayWidth/displayHeight are
    // taken as the natural size too, like Chromium (the spec text stores them as
    // already rotated). The displayWidth/displayHeight getters apply rotation.
    let (display_width, display_height) =
      parse_display_size(init.display_width, init.display_height)
        .map_err(|message| type_error(&message))?
        .unwrap_or((visible_width, visible_height));

    let mut frame = Frame::new_video(width, height, format.to_av_format()).map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!(
          "OperationError: Failed to create a VideoFrame with format {format:?} and coded size {width} x {height}: {error}"
        ),
      )
    })?;
    data
      .read(|bytes| Self::copy_data_to_frame(&mut frame, bytes, format, width, height, &layout))?;

    // Microseconds are the time base of every VideoFrame.
    frame.set_pts(timestamp);
    if let Some(duration) = init.duration {
      frame.set_duration(duration);
    }

    // https://w3c.github.io/webcodecs/#videoframe-pick-color-space
    let color_space = if init.color_space.is_some() {
      VideoColorSpace::new(init.color_space)
    } else if format.is_rgb() {
      VideoColorSpace::srgb()
    } else {
      VideoColorSpace::rec709()
    };

    if let Some(transfer) = init.transfer {
      transfer.detach(&env)?;
    }

    Ok(Self::from_inner(VideoFrameInner {
      resource: VideoFrameResource::Software {
        frame: frame.into_shared(),
        format,
      },
      timestamp_us: timestamp,
      duration_us: init.duration,
      visible_left,
      visible_top,
      visible_width,
      visible_height,
      display_width,
      display_height,
      rotation: parse_rotation(init.rotation.unwrap_or(0.0)),
      flip: init.flip.unwrap_or(false),
      color_space,
    }))
  }

  /// Internal: Create VideoFrame from @napi-rs/canvas Canvas (CanvasImageSource constructor form)
  ///
  /// Per W3C spec, timestamp is REQUIRED when creating from Canvas.
  /// Canvas.data() returns RGBA pixel data as a Buffer.
  fn new_from_canvas(
    env: Env,
    canvas_obj: Object,
    init: Option<VideoFrameConstructorInit>,
  ) -> Result<Self> {
    // Get canvas dimensions
    let width: u32 = canvas_obj
      .get::<u32>("width")
      .map_err(|_| Error::new(Status::InvalidArg, "Canvas has no width property"))?
      .ok_or_else(|| Error::new(Status::InvalidArg, "Canvas has no width property"))?;
    let height: u32 = canvas_obj
      .get::<u32>("height")
      .map_err(|_| Error::new(Status::InvalidArg, "Canvas has no height property"))?
      .ok_or_else(|| Error::new(Status::InvalidArg, "Canvas has no height property"))?;

    if width == 0 || height == 0 {
      return Err(Error::new(
        Status::GenericFailure,
        "InvalidStateError: The canvas has no pixels",
      ));
    }

    // init with timestamp is REQUIRED for Canvas source per W3C spec
    let init = init.ok_or_else(|| {
      let _ = env.throw_type_error(
        "init with timestamp is required when creating from Canvas",
        None,
      );
      Error::new(
        Status::InvalidArg,
        "init with timestamp is required when creating from Canvas",
      )
    })?;

    let timestamp = init.timestamp.ok_or_else(|| {
      let _ = env.throw_type_error(
        "timestamp is required when creating VideoFrame from Canvas",
        None,
      );
      Error::new(
        Status::InvalidArg,
        "timestamp is required when creating VideoFrame from Canvas",
      )
    })?;

    // Get pixel data by calling canvas.data() with proper 'this' context
    // Canvas.data() returns a Buffer containing raw RGBA pixel data
    // We need to use low-level napi to call with 'this' bound to canvas
    let data_fn: Unknown = canvas_obj
      .get_named_property("data")
      .map_err(|_| Error::new(Status::GenericFailure, "Failed to get Canvas.data method"))?;

    let pixel_data = {
      let mut result: napi::sys::napi_value = std::ptr::null_mut();
      let status = unsafe {
        napi::sys::napi_call_function(
          env.raw(),
          canvas_obj.raw(), // 'this' is the canvas object
          data_fn.raw(),    // the data() method
          0,                // no arguments
          std::ptr::null(), // no arguments array
          &mut result,      // result
        )
      };
      if status != napi::sys::Status::napi_ok {
        return Err(Error::new(
          Status::GenericFailure,
          "Canvas.data() call failed",
        ));
      }
      unsafe { buffer_source::inspect(env.raw(), result)? }
        .ok_or_else(|| type_error("Canvas.data() did not return a buffer"))?
    };

    // Validate buffer size (RGBA = 4 bytes per pixel)
    let expected_size = (width as usize) * (height as usize) * 4;
    if pixel_data.len() < expected_size {
      let _ = env.throw_type_error(
        &format!(
          "Canvas data buffer too small: need {} bytes, got {}",
          expected_size,
          pixel_data.len()
        ),
        None,
      );
      return Err(Error::new(
        Status::InvalidArg,
        format!(
          "Canvas data buffer too small: need {} bytes, got {}",
          expected_size,
          pixel_data.len()
        ),
      ));
    }

    // Check if alpha should be discarded per W3C spec
    // When alpha is "discard", we must set all alpha bytes to 255 (opaque)
    // per W3C spec: "When alpha is 'discard', the alpha plane should be discarded
    // and replaced with an opaque alpha value (255)."
    let should_discard_alpha = init.alpha == Some(AlphaOption::Discard);

    let format = if should_discard_alpha {
      VideoPixelFormat::RGBX // Opaque format
    } else {
      VideoPixelFormat::RGBA // Keep alpha channel
    };

    // If discarding alpha, create a new buffer with all alpha bytes set to 255
    if should_discard_alpha {
      pixel_data.write_with(pixel_data.len(), |pixels| {
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
          *alpha = 255;
        }
        Ok(())
      })?;
    };

    // Build init with Canvas-derived values, preserving user-provided options
    let canvas_init = VideoFrameConstructorInit {
      format: Some(format),
      coded_width: Some(width),
      coded_height: Some(height),
      timestamp: Some(timestamp),
      duration: init.duration,
      layout: None, // Canvas data is always tightly packed
      visible_rect: init.visible_rect,
      rotation: init.rotation,
      flip: init.flip,
      display_width: init.display_width,
      display_height: init.display_height,
      color_space: init.color_space, // Will default to sRGB in new_from_buffer
      transfer: None,
      alpha: init.alpha,
    };

    // Delegate to new_from_buffer with processed pixel data
    Self::new_from_buffer(env, &pixel_data, Some(canvas_init))
  }

  /// Internal: Create VideoFrame from another VideoFrame (image source constructor form)
  fn new_from_video_frame(
    env: &Env,
    source: &VideoFrame,
    init: Option<VideoFrameConstructorInit>,
  ) -> Result<Self> {
    // The closure returns Err(message) for an OperationError, thrown once the source lock is
    // released: constructing a DOMException runs JS.
    let new_inner = source.with_inner(|source_inner| {
      // Check if alpha should be discarded per W3C spec
      let should_discard_alpha =
        init.as_ref().and_then(|init| init.alpha) == Some(AlphaOption::Discard);

      let resource = if should_discard_alpha {
        source_inner.resource.discard_alpha()?
      } else {
        source_inner.resource.clone()
      };
      let (coded_width, coded_height) = resource.dimensions();
      // Opaque RGBA has one-pixel alignment even though it has no public format.
      let alignment_format = resource.format().unwrap_or(VideoPixelFormat::RGBA);

      // Apply overrides from init (all fields optional for frame clone)
      let timestamp_us = init
        .as_ref()
        .and_then(|i| i.timestamp)
        .unwrap_or(source_inner.timestamp_us);
      let duration_us = init
        .as_ref()
        .and_then(|i| i.duration)
        .or(source_inner.duration_us);

      // Parse visible rect per W3C spec (source's visible rect is the default)
      let default_rect = (
        source_inner.visible_left as f64,
        source_inner.visible_top as f64,
        source_inner.visible_width as f64,
        source_inner.visible_height as f64,
      );
      let (visible_left, visible_top, visible_width, visible_height) = parse_visible_rect(
        default_rect,
        init.as_ref().and_then(|i| i.visible_rect.as_ref()),
        coded_width,
        coded_height,
        alignment_format,
      )?;

      // Handle rotation per W3C spec "Add Rotations" algorithm
      let init_rotation = parse_rotation(init.as_ref().and_then(|i| i.rotation).unwrap_or(0.0));
      let base_rotation = source_inner.rotation;
      let base_flip = source_inner.flip;
      let init_flip = init.as_ref().and_then(|i| i.flip).unwrap_or(false);

      // Per spec: if baseFlip is false, combined = base + init; else combined = base - init
      let combined_rotation = if !base_flip {
        parse_rotation(base_rotation + init_rotation)
      } else {
        parse_rotation(base_rotation - init_rotation)
      };
      // Per spec: flip is XOR of base and init flip
      let combined_flip = base_flip != init_flip;

      // Per spec: display dimensions scale proportionally with visible rect changes
      // If not explicitly provided, scale based on ratio of new visible rect to old
      let explicit_display = parse_display_size(
        init.as_ref().and_then(|i| i.display_width),
        init.as_ref().and_then(|i| i.display_height),
      )
      .map_err(|message| throw_type_error(env.raw(), &message))?;
      let has_visible_rect = init.as_ref().is_some_and(|i| i.visible_rect.is_some());
      let (display_width, display_height) = match explicit_display {
        Some(size) => size,
        // Without a new visibleRect the source display size is kept as is
        None if !has_visible_rect => (source_inner.display_width, source_inner.display_height),
        None => {
          let scaled = |display: u32, visible: u32, source_visible: u32| {
            if source_visible > 0 {
              let scale = f64::from(visible) / f64::from(source_visible);
              (f64::from(display) * scale).round()
            } else {
              f64::from(visible)
            }
          };
          let width = scaled(
            source_inner.display_width,
            visible_width,
            source_inner.visible_width,
          );
          let height = scaled(
            source_inner.display_height,
            visible_height,
            source_inner.visible_height,
          );
          // Like Chromium's ParsedVideoFrameInit (spec step 8.5)
          if width == 0.0 {
            return Err(throw_type_error(
              env.raw(),
              "computed displayWidth must be nonzero",
            ));
          }
          if height == 0.0 {
            return Err(throw_type_error(
              env.raw(),
              "computed displayHeight must be nonzero",
            ));
          }
          // Chromium cannot wrap a frame whose natural size exceeds the media limits and
          // throws OperationError. Checking here also keeps the u32 casts below exact.
          if width > f64::from(MAX_DIMENSION)
            || height > f64::from(MAX_DIMENSION)
            || width * height > MAX_CANVAS as f64
          {
            return Ok(Err(format!(
              "Failed to create a VideoFrame: computed display size {}x{} exceeds implementation limit.",
              width, height
            )));
          }
          (width as u32, height as u32)
        }
      };

      let new_inner = VideoFrameInner {
        resource,
        timestamp_us,
        duration_us,
        visible_left,
        visible_top,
        visible_width,
        visible_height,
        display_width,
        display_height,
        rotation: combined_rotation,
        flip: combined_flip,
        color_space: source_inner.color_space.clone(),
      };

      Ok(Ok(new_inner))
    })?;
    match new_inner {
      Ok(new_inner) => Ok(VideoFrame::from_inner(new_inner)),
      Err(message) => throw_dom_exception(env, DOMExceptionName::OperationError, &message),
    }
  }

  /// Create a VideoFrame from a decoded Frame with rotation/flip (VideoDecoder output).
  ///
  /// `format` must describe `frame`'s memory (see `decoded_frame::decoded_frame_format`).
  /// If `color_space_init` is provided, uses those values. Otherwise extracts from FFmpeg frame.
  pub(crate) fn from_internal_with_orientation(
    frame: Frame,
    format: VideoPixelFormat,
    timestamp_us: i64,
    duration_us: Option<i64>,
    rotation: f64,
    flip: bool,
  ) -> Self {
    let width = frame.width();
    let height = frame.height();
    let parsed_rotation = parse_rotation(rotation);

    let display_width = width;
    let display_height = height;

    let color_space = color_space_from_frame(&frame);

    let inner = VideoFrameInner {
      resource: VideoFrameResource::Software {
        frame: frame.into_shared(),
        format,
      },
      timestamp_us,
      duration_us,
      visible_left: 0,
      visible_top: 0,
      visible_width: width,
      visible_height: height,
      display_width,
      display_height,
      rotation: parsed_rotation,
      flip,
      color_space,
    };

    Self::from_inner(inner)
  }

  /// Create a VideoFrame from a shared Arc<RwLock<Frame>> with color space control
  ///
  /// This constructor allows sharing the same frame data via Arc cloning,
  /// avoiding expensive pixel copies. Used by ImageDecoder cache. `format` must
  /// describe the frame's memory (see `decoded_frame::decoded_frame_format`).
  pub(crate) fn from_internal_arc_with_color_space(
    frame_arc: Arc<RwLock<Frame>>,
    format: VideoPixelFormat,
    timestamp_us: i64,
    duration_us: Option<i64>,
    extract_color_space: bool,
  ) -> Self {
    let frame_guard = frame_arc.read();
    let width = frame_guard.width();
    let height = frame_guard.height();

    let color_space = if extract_color_space {
      color_space_from_frame(&frame_guard)
    } else {
      VideoColorSpace::default()
    };
    drop(frame_guard);

    let inner = VideoFrameInner {
      resource: VideoFrameResource::Software {
        frame: frame_arc,
        format,
      },
      timestamp_us,
      duration_us,
      visible_left: 0,
      visible_top: 0,
      visible_width: width,
      visible_height: height,
      display_width: width,
      display_height: height,
      rotation: 0.0,
      flip: false,
      color_space,
    };

    Self::from_inner(inner)
  }

  /// Copy the planes of `data` into a new frame of the same format. `layout` comes from
  /// `resolve_layout`, and `data` is at least as large as the size it returned.
  fn copy_data_to_frame(
    frame: &mut Frame,
    data: &[u8],
    format: VideoPixelFormat,
    width: u32,
    height: u32,
    layout: &[PlaneLayout],
  ) -> Result<()> {
    for (index, PlaneLayout { offset, stride }) in layout.iter().enumerate() {
      let row_bytes = Self::get_min_plane_stride(format, width, index as u32) as usize;
      let rows = Self::get_plane_height(format, height, index as u32) as usize;
      let linesize = frame.linesize(index) as usize;
      let plane = frame.plane_data_mut(index).ok_or_else(|| {
        Error::new(
          Status::GenericFailure,
          format!("Failed to get plane {index}"),
        )
      })?;
      for row in 0..rows {
        let source = *offset as usize + row * *stride as usize;
        plane[row * linesize..][..row_bytes].copy_from_slice(&data[source..][..row_bytes]);
      }
    }
    Ok(())
  }
}
