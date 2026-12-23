//! VideoFrame - WebCodecs API implementation
//!
//! Represents a frame of video data that can be displayed or encoded.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/VideoFrame

mod buffer_flags;
mod close_observers;
mod color_space;
mod construct;
mod copy_to;
mod dom_rect;
mod geometry;
mod init;
mod layout;
mod pixel_format;
mod resource;
mod rgba16_float;

pub(crate) use buffer_flags::capture_buffer_flag_getters;
pub use close_observers::register_video_frame_close_observer;
pub(crate) use color_space::color_range;
pub use color_space::{
  VideoColorPrimaries, VideoColorSpace, VideoColorSpaceInit, VideoMatrixCoefficients,
  VideoTransferCharacteristics,
};
pub use copy_to::VideoFrameCopyToOptions;
pub(crate) use dom_rect::try_install_dom_rect_read_only_shape;
pub use dom_rect::{DOMRectInit, DOMRectReadOnly, VideoFrameRect};
pub use init::VideoFrameInit;
pub use layout::PlaneLayout;
pub use pixel_format::VideoPixelFormat;
pub use rgba16_float::{copy_video_frame_rgba16_float, create_video_frame_from_rgba16_float};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::RwLock;

use crate::codec::Frame;
use crate::webcodecs::error::{
  invalid_state_error, throw_as_native_error, throw_invalid_state_error,
};
use crate::webcodecs::event_target;
use crate::webcodecs::webidl::promise;

use close_observers::CLOSE_OBSERVERS;
use geometry::{MAX_CANVAS, MAX_DIMENSION, natural_size_for_display_aspect};
use resource::VideoFrameResource;

static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

/// VideoFrameMetadata - metadata associated with a VideoFrame (W3C spec)
/// Members defined in VideoFrame Metadata Registry - currently empty per spec
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct VideoFrameMetadata {}

/// Internal state for VideoFrame
struct VideoFrameInner {
  resource: VideoFrameResource,
  timestamp_us: i64,
  duration_us: Option<i64>,
  /// Visible rectangle internal slots per W3C spec
  visible_left: u32,
  visible_top: u32,
  visible_width: u32,
  visible_height: u32,
  /// Natural (unrotated) display size, like Chromium's natural_size().
  /// The displayWidth/displayHeight getters swap it for rotation 90/270.
  /// The spec text stores the display size already rotated instead.
  display_width: u32,
  display_height: u32,
  /// Rotation in degrees clockwise (0, 90, 180, 270)
  rotation: f64,
  /// Horizontal flip
  flip: bool,
  color_space: VideoColorSpace,
}

/// VideoFrame - represents a frame of video
///
/// This is a WebCodecs-compliant VideoFrame implementation backed by FFmpeg.
#[napi]
pub struct VideoFrame {
  observer_id: u64,
  inner: Arc<Mutex<Option<VideoFrameInner>>>,
  /// Frame metadata lives outside the detachable resource per WebCodecs.
  timestamp_us: i64,
  duration_us: Option<i64>,
}

#[napi]
impl VideoFrame {
  fn from_inner(inner: VideoFrameInner) -> Self {
    Self {
      observer_id: NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed),
      timestamp_us: inner.timestamp_us,
      duration_us: inner.duration_us,
      inner: Arc::new(Mutex::new(Some(inner))),
    }
  }

  /// Create a new VideoFrame from buffer data, another VideoFrame, or a Canvas (W3C WebCodecs spec)
  ///
  /// Constructor forms per W3C spec:
  /// 1. `new VideoFrame(data, init)` - from BufferSource with VideoFrameBufferInit
  /// 2. `new VideoFrame(source, init?)` - from another VideoFrame with optional VideoFrameInit
  /// 3. `new VideoFrame(canvas, init)` - from @napi-rs/canvas Canvas (requires timestamp in init)
  #[napi(
    constructor,
    ts_args_type = "source: VideoFrame | AllowSharedBufferSource | CanvasLike, init?: VideoFrameBufferInit | VideoFrameInit"
  )]
  pub fn new(env: Env, source: Unknown, init: Unknown) -> Result<Self> {
    Self::from_source(env, source, init).map_err(|error| throw_as_native_error(&env, error))
  }

  /// Get the pixel format
  #[napi(getter)]
  pub fn format(&self) -> Result<Option<VideoPixelFormat>> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(inner.resource.format()),
      _ => Ok(None),
    }
  }

  /// Get the coded width in pixels (returns 0 when closed per W3C spec)
  #[napi(getter)]
  pub fn coded_width(&self) -> Result<u32> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(inner.resource.dimensions().0),
      _ => Ok(0),
    }
  }

  /// Get the coded height in pixels (returns 0 when closed per W3C spec)
  #[napi(getter)]
  pub fn coded_height(&self) -> Result<u32> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(inner.resource.dimensions().1),
      _ => Ok(0),
    }
  }

  /// Get the display width in pixels (returns 0 when closed per W3C spec)
  #[napi(getter)]
  pub fn display_width(&self) -> Result<u32> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(if inner.rotation == 90.0 || inner.rotation == 270.0 {
        inner.display_height
      } else {
        inner.display_width
      }),
      _ => Ok(0),
    }
  }

  /// Get the display height in pixels (returns 0 when closed per W3C spec)
  #[napi(getter)]
  pub fn display_height(&self) -> Result<u32> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(if inner.rotation == 90.0 || inner.rotation == 270.0 {
        inner.display_width
      } else {
        inner.display_height
      }),
      _ => Ok(0),
    }
  }

  /// Get the coded rect (the region containing valid pixel data)
  /// Returns DOMRectReadOnly per W3C WebCodecs spec
  /// Returns null after the resource is closed.
  #[napi(getter)]
  pub fn coded_rect(&self) -> Result<Option<DOMRectReadOnly>> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => {
        let (width, height) = inner.resource.dimensions();
        Ok(Some(DOMRectReadOnly {
          x: 0.0,
          y: 0.0,
          width: width as f64,
          height: height as f64,
        }))
      }
      _ => Ok(None),
    }
  }

  /// Get the visible rect (the region of coded data that should be displayed)
  /// Returns DOMRectReadOnly per W3C WebCodecs spec
  /// Returns null after the resource is closed.
  #[napi(getter)]
  pub fn visible_rect(&self) -> Result<Option<DOMRectReadOnly>> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(Some(DOMRectReadOnly {
        x: inner.visible_left as f64,
        y: inner.visible_top as f64,
        width: inner.visible_width as f64,
        height: inner.visible_height as f64,
      })),
      _ => Ok(None),
    }
  }

  /// Get the presentation timestamp in microseconds
  /// Per W3C spec: "The timestamp getter steps are to return [[timestamp]]"
  /// The timestamp is preserved even after close() - only resource reference is cleared
  #[napi(getter)]
  pub fn timestamp(&self) -> Result<i64> {
    Ok(self.timestamp_us)
  }

  /// Get the duration in microseconds
  /// Per W3C spec: "The duration getter steps are to return [[duration]]"
  /// The duration is preserved even after close() - only resource reference is cleared
  #[napi(getter)]
  pub fn duration(&self) -> Result<Option<i64>> {
    Ok(self.duration_us)
  }

  /// Get the color space parameters
  #[napi(getter)]
  pub fn color_space(&self) -> Result<VideoColorSpace> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(match guard.as_ref() {
      Some(inner) => inner.color_space.clone(),
      None => VideoColorSpace::new(None),
    })
  }

  /// Get whether this VideoFrame has been closed (W3C WebCodecs spec)
  #[napi(getter)]
  pub fn closed(&self) -> Result<bool> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    Ok(guard.is_none())
  }

  /// Get the number of planes in this VideoFrame (W3C WebCodecs spec)
  /// The number depends on the pixel format:
  /// - RGBA, RGBX, BGRA, BGRX: 1 plane
  /// - NV12, NV21: 2 planes
  /// - I420, I422, I444: 3 planes
  /// - I420A, I422A, I444A: 4 planes
  #[napi(getter)]
  pub fn number_of_planes(&self, env: Env) -> Result<u32> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => Ok(
        inner
          .resource
          .format()
          .map(Self::get_number_of_planes)
          .unwrap_or(1),
      ),
      _ => throw_invalid_state_error(&env, "VideoFrame is closed"),
    }
  }

  /// Get the rotation in degrees clockwise (0, 90, 180, 270) - W3C WebCodecs spec
  /// Returns 0 after close (Close VideoFrame resets [[rotation]]).
  #[napi(getter)]
  pub fn rotation(&self) -> Result<f64> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(guard.as_ref().map_or(0.0, |inner| inner.rotation))
  }

  /// Get whether horizontal flip is applied - W3C WebCodecs spec
  /// Returns false after close (Close VideoFrame resets [[flip]]).
  #[napi(getter)]
  pub fn flip(&self) -> Result<bool> {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(guard.as_ref().is_some_and(|inner| inner.flip))
  }

  /// Get the metadata associated with this VideoFrame - W3C WebCodecs spec
  /// Currently returns an empty metadata object as members are defined in the registry
  #[napi]
  pub fn metadata(&self, env: Env) -> Result<VideoFrameMetadata> {
    self
      .with_inner(|_inner| Ok(VideoFrameMetadata {}))
      .map_err(|error| throw_as_native_error(&env, error))
  }

  /// Calculate the allocation size needed for copyTo
  #[napi(ts_args_type = "options?: VideoFrameCopyToOptions | undefined | null")]
  pub fn allocation_size(&self, env: Env, options: Unknown) -> Result<u32> {
    self
      .allocation_size_of(&env, options)
      .map_err(|error| throw_as_native_error(&env, error))
  }

  /// Copy frame data to an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView
  ///
  /// Returns a Promise that resolves with an array of PlaneLayout objects.
  /// Options can specify target format and rect for cropped copy.
  /// Like Chrome, the bytes are written before this call returns.
  //
  // JS can detach, transfer or shrink `destination` from an options getter or right after the
  // call. So the destination is looked up only after the getters have run, and it is never
  // written once JS can run again (no later write, no write from another thread).
  #[napi(
    ts_args_type = "destination: AllowSharedBufferSource, options?: VideoFrameCopyToOptions | undefined | null",
    ts_return_type = "Promise<PlaneLayout[]>"
  )]
  pub fn copy_to<'env>(
    &self,
    env: &'env Env,
    destination: Unknown,
    options: Unknown,
  ) -> Result<PromiseRaw<'env, Vec<PlaneLayout>>> {
    promise(env, || {
      PromiseRaw::resolve(env, self.copy_into(env, destination, options)?)
    })
  }

  /// Clone this VideoFrame
  ///
  /// This creates a new VideoFrame that shares the underlying pixel data with the original.
  /// Both frames will reference the same Arc<RwLock<Frame>>, so no pixel data is copied.
  #[napi(js_name = "clone")]
  pub fn clone_frame(&self, env: Env) -> Result<VideoFrame> {
    // Check closed state and throw native DOMException
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    let inner = match guard.as_ref() {
      Some(inner) => inner,
      _ => return throw_invalid_state_error(&env, "VideoFrame is closed"),
    };

    // Clone the Arc - shares the same underlying Frame (no pixel data copy)
    let new_inner = VideoFrameInner {
      resource: inner.resource.clone(),
      timestamp_us: inner.timestamp_us,
      duration_us: inner.duration_us,
      visible_left: inner.visible_left,
      visible_top: inner.visible_top,
      visible_width: inner.visible_width,
      visible_height: inner.visible_height,
      display_width: inner.display_width,
      display_height: inner.display_height,
      rotation: inner.rotation,
      flip: inner.flip,
      color_space: inner.color_space.clone(),
    };

    Ok(VideoFrame::from_inner(new_inner))
  }

  /// Close and release resources
  /// Per W3C spec "Close VideoFrame" algorithm:
  /// 1. Assign null to frame's [[resource reference]]
  /// 2. Assign true to frame's [[Detached]]
  /// Note: timestamp and duration remain accessible after close; rotation becomes 0,
  /// flip false, codedRect and visibleRect null, every colorSpace field becomes null,
  /// and callbacks registered with registerVideoFrameCloseObserver run synchronously.
  #[napi(ts_args_type = "")]
  pub fn close(&self, env: Env) -> Result<()> {
    let mut guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    // Detach and drop the resource immediately. Timestamp and duration are stored
    // separately so their getters remain available after detachment.
    *guard = None;
    drop(guard);
    // Expire consumers synchronously on explicit close. Garbage collection
    // releases observer references without expiring independently owned images.
    let observers =
      CLOSE_OBSERVERS.with(|registry| registry.borrow_mut().remove(&self.observer_id));
    let (holder, callbacks) = match observers {
      Some(mut entry) => {
        let holder = entry.holder.get(&env);
        entry.holder.clear(env.raw());
        (holder, std::mem::take(&mut entry.callbacks))
      }
      None => (None, Vec::new()),
    };
    let mut thrown = Vec::new();
    for (id, reference) in callbacks {
      let callback = event_target::upgrade_ref(&env, reference)?;
      event_target::release_callback(&env, holder, id, reference);
      let Some(callback) = callback else { continue };
      let mut result = std::ptr::null_mut();
      let mut receiver = std::ptr::null_mut();
      unsafe { napi::sys::napi_get_undefined(env.raw(), &mut receiver) };
      let status = unsafe {
        napi::sys::napi_call_function(
          env.raw(),
          receiver,
          callback.raw(),
          0,
          std::ptr::null(),
          &mut result,
        )
      };
      if status != napi::sys::Status::napi_ok {
        let mut exception = std::ptr::null_mut();
        if unsafe { napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception) }
          == napi::sys::Status::napi_ok
          && !exception.is_null()
        {
          thrown.push(exception);
        }
      }
    }
    for exception in thrown {
      event_target::report_exception(&env, exception);
    }
    Ok(())
  }

  // ========================================================================
  // Internal helpers (crate-visible only)
  // ========================================================================

  /// Get a clone of the Arc<RwLock<Frame>> for sharing with other components.
  ///
  /// This is the preferred way to pass frame data to encoders/other consumers
  /// that need to share the frame without deep copying.
  pub(crate) fn frame_arc(&self) -> Result<Arc<RwLock<Frame>>> {
    self.with_inner(|inner| Ok(inner.resource.software()?.0.clone()))
  }

  /// Applies a VideoDecoderConfig displayAspectWidth:displayAspectHeight to a decoded frame
  /// (spec "Create a VideoFrame" step 8): grows the display width or height to the ratio.
  ///
  /// Fails when the grown size exceeds the media limits; Chromium's decoder reports an
  /// EncodingError then.
  pub(crate) fn apply_display_aspect(&self, aspect_width: u32, aspect_height: u32) -> Result<()> {
    let mut guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    let Some(inner) = guard.as_mut() else {
      return Ok(());
    };
    let Some((width, height)) = natural_size_for_display_aspect(
      inner.visible_width,
      inner.visible_height,
      aspect_width,
      aspect_height,
    ) else {
      return Ok(());
    };
    if width > f64::from(MAX_DIMENSION)
      || height > f64::from(MAX_DIMENSION)
      || width * height > MAX_CANVAS as f64
    {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "Display size {}x{} for display aspect {}:{} exceeds implementation limit",
          width, height, aspect_width, aspect_height
        ),
      ));
    }
    inner.display_width = width as u32;
    inner.display_height = height as u32;
    Ok(())
  }

  /// Borrow internal frame for read access (crate internal use)
  ///
  /// Acquires a read lock on the internal frame and calls the closure with it.
  #[allow(dead_code)]
  pub(crate) fn with_frame<F, R>(&self, f: F) -> Result<R>
  where
    F: FnOnce(&Frame) -> R,
  {
    self.with_inner(|inner| {
      let frame_guard = inner.resource.software()?.0.read();
      Ok(f(&frame_guard))
    })
  }

  fn with_inner<F, R>(&self, f: F) -> Result<R>
  where
    F: FnOnce(&VideoFrameInner) -> Result<R>,
  {
    let guard = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match guard.as_ref() {
      Some(inner) => f(inner),
      _ => Err(invalid_state_error("VideoFrame is closed")),
    }
  }
}
