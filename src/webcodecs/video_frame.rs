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
pub(crate) use close_observers::follow_env_of_close_observers;
pub use color_space::{
  VideoColorPrimaries, VideoColorSpace, VideoColorSpaceInit, VideoMatrixCoefficients,
  VideoTransferCharacteristics,
};
pub(crate) use color_space::{color_range, color_space_from_frame};
pub(crate) use dom_rect::install_dom_rect_read_only_shape;
pub use dom_rect::{DOMRectInit, DOMRectReadOnly};
pub use layout::PlaneLayout;
pub use pixel_format::VideoPixelFormat;

use std::sync::Arc;

use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::Mutex;

use crate::codec::Frame;
use crate::webcodecs::error::{invalid_state_error, throw_as_native_error};
use crate::webcodecs::external_memory::KeepsMemory;
use crate::webcodecs::webidl::{check_new, promise};

use close_observers::CloseObservers;
use geometry::{Rect, is_display_size_within_limits, natural_size_for_display_aspect};
pub(crate) use geometry::{is_display_aspect_within_limits, parse_rotation};
use resource::VideoFrameResource;

/// VideoFrameMetadata - metadata associated with a VideoFrame (W3C spec)
/// Members defined in VideoFrame Metadata Registry - currently empty per spec
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct VideoFrameMetadata {}

/// What a VideoFrame has until it is closed.
#[derive(Clone)]
struct VideoFrameInner {
  resource: VideoFrameResource,
  visible: Rect,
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

impl VideoFrameInner {
  /// The size that displayWidth and displayHeight give.
  fn rotated_display_size(&self) -> (u32, u32) {
    if self.rotation == 90.0 || self.rotation == 270.0 {
      (self.display_height, self.display_width)
    } else {
      (self.display_width, self.display_height)
    }
  }
}

/// VideoFrame - represents a frame of video
///
/// This is a WebCodecs-compliant VideoFrame implementation backed by FFmpeg.
#[napi]
pub struct VideoFrame {
  close_observers: CloseObservers,
  /// `None` once the frame is closed.
  inner: Mutex<Option<VideoFrameInner>>,
  /// Frame metadata lives outside the detachable resource per WebCodecs.
  timestamp_us: i64,
  duration_us: Option<i64>,
}

impl KeepsMemory for VideoFrame {
  fn report_memory(&self) {
    self.if_open(|inner| inner.resource.report_memory());
  }
}

#[napi]
impl VideoFrame {
  fn from_inner(timestamp_us: i64, duration_us: Option<i64>, inner: VideoFrameInner) -> Self {
    Self {
      close_observers: CloseObservers::default(),
      timestamp_us,
      duration_us,
      inner: Mutex::new(Some(inner)),
    }
  }

  /// Create a new VideoFrame from buffer data, another VideoFrame, or a Canvas (W3C WebCodecs spec)
  ///
  /// Constructor forms per W3C spec:
  /// 1. `new VideoFrame(data, init)` - from BufferSource with VideoFrameBufferInit
  /// 2. `new VideoFrame(source, init?)` - from another VideoFrame with optional VideoFrameInit
  /// 3. `new VideoFrame(canvas, init)` - from @napi-rs/canvas Canvas (requires timestamp in init)
  #[napi(
    catch_unwind,
    constructor,
    ts_args_type = "source: VideoFrame | AllowSharedBufferSource | CanvasLike, init?: VideoFrameBufferInit | VideoFrameInit"
  )]
  pub fn new(env: Env, this: This, source: Unknown, init: Unknown) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    let frame =
      Self::from_source(env, source, init).map_err(|error| throw_as_native_error(&env, error))?;
    frame.report_memory();
    Ok(frame)
  }

  /// Get the pixel format
  #[napi(catch_unwind, getter)]
  pub fn format(&self) -> Option<VideoPixelFormat> {
    self.if_open(|inner| inner.resource.format()).flatten()
  }

  /// Get the coded width in pixels (returns 0 when closed per W3C spec)
  #[napi(catch_unwind, getter)]
  pub fn coded_width(&self) -> u32 {
    let size = self.if_open(|inner| inner.resource.dimensions());
    size.map_or(0, |(width, _)| width)
  }

  /// Get the coded height in pixels (returns 0 when closed per W3C spec)
  #[napi(catch_unwind, getter)]
  pub fn coded_height(&self) -> u32 {
    let size = self.if_open(|inner| inner.resource.dimensions());
    size.map_or(0, |(_, height)| height)
  }

  /// Get the display width in pixels (returns 0 when closed per W3C spec)
  #[napi(catch_unwind, getter)]
  pub fn display_width(&self) -> u32 {
    let size = self.if_open(VideoFrameInner::rotated_display_size);
    size.map_or(0, |(width, _)| width)
  }

  /// Get the display height in pixels (returns 0 when closed per W3C spec)
  #[napi(catch_unwind, getter)]
  pub fn display_height(&self) -> u32 {
    let size = self.if_open(VideoFrameInner::rotated_display_size);
    size.map_or(0, |(_, height)| height)
  }

  /// Get the coded rect (the region containing valid pixel data)
  /// Returns DOMRectReadOnly per W3C WebCodecs spec
  /// Returns null after the resource is closed.
  #[napi(catch_unwind, getter)]
  pub fn coded_rect(&self) -> Option<DOMRectReadOnly> {
    self.if_open(|inner| Rect::of_size(inner.resource.dimensions()).into())
  }

  /// Get the visible rect (the region of coded data that should be displayed)
  /// Returns DOMRectReadOnly per W3C WebCodecs spec
  /// Returns null after the resource is closed.
  #[napi(catch_unwind, getter)]
  pub fn visible_rect(&self) -> Option<DOMRectReadOnly> {
    self.if_open(|inner| inner.visible.into())
  }

  /// Get the presentation timestamp in microseconds
  /// Per W3C spec: "The timestamp getter steps are to return [[timestamp]]"
  /// The timestamp is preserved even after close() - only resource reference is cleared
  #[napi(catch_unwind, getter)]
  pub fn timestamp(&self) -> i64 {
    self.timestamp_us
  }

  /// Get the duration in microseconds
  /// Per W3C spec: "The duration getter steps are to return [[duration]]"
  /// The duration is preserved even after close() - only resource reference is cleared
  #[napi(catch_unwind, getter)]
  pub fn duration(&self) -> Option<i64> {
    self.duration_us
  }

  /// Get the color space parameters
  #[napi(catch_unwind, getter)]
  pub fn color_space(&self) -> VideoColorSpace {
    let color_space = self.if_open(|inner| inner.color_space.clone());
    color_space.unwrap_or_default()
  }

  /// Get whether this VideoFrame has been closed (package extension; not part of the W3C WebCodecs spec)
  #[napi(catch_unwind, getter)]
  pub fn closed(&self) -> bool {
    self.inner.lock().is_none()
  }

  /// Get the number of planes in this VideoFrame (package extension; not part of the W3C WebCodecs spec)
  /// The number depends on the pixel format:
  /// - RGBA, RGBX, BGRA, BGRX (and opaque RGBA16Float): 1 plane
  /// - NV12, NV21: 2 planes
  /// - I420, I422, I444, I420P10, I422P10, I444P10, I420P12, I422P12, I444P12: 3 planes
  /// - I420A, I422A, I444A, I420AP10, I422AP10, I444AP10: 4 planes
  #[napi(catch_unwind, getter)]
  pub fn number_of_planes(&self, env: Env) -> Result<u32> {
    self
      .with_inner(|inner| Ok(inner.resource.format().map_or(1, layout::plane_count)))
      .map_err(|error| throw_as_native_error(&env, error))
  }

  /// Get the rotation in degrees clockwise (0, 90, 180, 270) - W3C WebCodecs spec
  /// Returns 0 after close (Close VideoFrame resets [[rotation]]).
  #[napi(catch_unwind, getter)]
  pub fn rotation(&self) -> f64 {
    self.if_open(|inner| inner.rotation).unwrap_or(0.0)
  }

  /// Get whether horizontal flip is applied - W3C WebCodecs spec
  /// Returns false after close (Close VideoFrame resets [[flip]]).
  #[napi(catch_unwind, getter)]
  pub fn flip(&self) -> bool {
    self.if_open(|inner| inner.flip).unwrap_or(false)
  }

  /// Get the metadata associated with this VideoFrame - W3C WebCodecs spec
  /// Currently returns an empty metadata object as members are defined in the registry
  #[napi(catch_unwind)]
  pub fn metadata(&self, env: Env) -> Result<VideoFrameMetadata> {
    self
      .with_inner(|_inner| Ok(VideoFrameMetadata {}))
      .map_err(|error| throw_as_native_error(&env, error))
  }

  /// Calculate the allocation size needed for copyTo
  #[napi(
    catch_unwind,
    ts_args_type = "options?: VideoFrameCopyToOptions | undefined | null"
  )]
  pub fn allocation_size(&self, env: Env, options: Unknown) -> Result<u32> {
    self
      .allocation_size_of(options)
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
    catch_unwind,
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
  /// The new VideoFrame shares the pixels with this one, so nothing is copied. Each of the two
  /// needs its own close().
  #[napi(catch_unwind, js_name = "clone")]
  pub fn clone_frame(&self, env: Env) -> Result<VideoFrame> {
    let inner = self.with_inner(|inner| Ok(inner.clone()));
    inner
      .map(|inner| Self::from_inner(self.timestamp_us, self.duration_us, inner))
      .map_err(|error| throw_as_native_error(&env, error))
  }

  /// Close and release resources
  /// Per W3C spec "Close VideoFrame" algorithm:
  /// 1. Assign null to frame's [[resource reference]]
  /// 2. Assign true to frame's [[Detached]]
  /// Note: timestamp and duration remain accessible after close; rotation becomes 0,
  /// flip false, codedRect and visibleRect null, every colorSpace field becomes null,
  /// and callbacks registered with registerVideoFrameCloseObserver run synchronously.
  #[napi(catch_unwind)]
  pub fn close(&self) {
    *self.inner.lock() = None;
    self.close_observers.notify();
  }

  // ========================================================================
  // Internal helpers (crate-visible only)
  // ========================================================================

  /// The samples, shared and not copied
  pub(crate) fn frame_arc(&self) -> Result<Arc<Frame>> {
    self.with_inner(|inner| Ok(inner.resource.software()?.clone()))
  }

  /// Applies a VideoDecoderConfig displayAspectWidth:displayAspectHeight to a decoded frame
  /// (spec "Create a VideoFrame" step 8): grows the display width or height to the ratio.
  ///
  /// Fails when the grown size exceeds the media limits; Chromium's decoder reports an
  /// EncodingError then.
  pub(crate) fn apply_display_aspect(&self, aspect_width: u32, aspect_height: u32) -> Result<()> {
    let mut guard = self.inner.lock();
    let Some(inner) = guard.as_mut() else {
      return Ok(());
    };
    let Some((width, height)) = natural_size_for_display_aspect(
      inner.visible.width,
      inner.visible.height,
      aspect_width,
      aspect_height,
    ) else {
      return Ok(());
    };
    if !is_display_size_within_limits(width, height) {
      return Err(Error::from_reason(format!(
        "Display size {width}x{height} for display aspect {aspect_width}:{aspect_height} exceeds implementation limit"
      )));
    }
    inner.display_width = width as u32;
    inner.display_height = height as u32;
    Ok(())
  }

  /// What `read` gets from the frame. `None` when it is closed.
  fn if_open<R>(&self, read: impl FnOnce(&VideoFrameInner) -> R) -> Option<R> {
    self.inner.lock().as_ref().map(read)
  }

  /// Like `if_open`, for what is an InvalidStateError on a closed frame.
  fn with_inner<R>(&self, read: impl FnOnce(&VideoFrameInner) -> Result<R>) -> Result<R> {
    let closed = || Err(invalid_state_error("VideoFrame is closed"));
    self.if_open(read).unwrap_or_else(closed)
  }
}
