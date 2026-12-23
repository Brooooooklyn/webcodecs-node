//! Places in the work of a decoder where the unit tests run code of their own. Nothing without them.

#[cfg(test)]
use std::cell::RefCell;

#[cfg(test)]
thread_local! {
  /// See `after_jpeg_decode`
  pub(super) static AFTER_JPEG_DECODE: RefCell<Option<Box<dyn FnMut()>>> =
    const { RefCell::new(None) };
  /// See `before_store_frames`
  pub(super) static BEFORE_STORE_FRAMES: RefCell<Option<Box<dyn FnMut()>>> =
    const { RefCell::new(None) };
  /// See `before_decode_read`
  pub(super) static BEFORE_DECODE_READ: RefCell<Option<Box<dyn FnMut()>>> =
    const { RefCell::new(None) };
  /// See `before_layered_draw`
  pub(super) static BEFORE_LAYERED_DRAW: RefCell<Option<Box<dyn FnMut()>>> =
    const { RefCell::new(None) };
  /// See `before_layered_frame`
  pub(super) static BEFORE_LAYERED_FRAME: RefCell<Option<Box<dyn FnMut()>>> =
    const { RefCell::new(None) };
}

/// Runs once `jpeg_frame` has decoded, before it records what it found: the tests make a reset()
/// or a close() land there, while the work runs.
#[cfg(test)]
pub(super) fn after_jpeg_decode() {
  AFTER_JPEG_DECODE.with(|hook| {
    if let Some(hook) = hook.borrow_mut().as_mut() {
      hook();
    }
  });
}

#[cfg(not(test))]
pub(super) fn after_jpeg_decode() {}

/// Runs before a frame cache commit: the tests make a reset() land there so the commit is stale.
#[cfg(test)]
pub(super) fn before_store_frames() {
  BEFORE_STORE_FRAMES.with(|hook| {
    if let Some(hook) = hook.borrow_mut().as_mut() {
      hook();
    }
  });
}

/// Runs just before a read of a PNG or a WebP draws its frames (from a buffer, once it has stored
/// the track): the tests look at the decoder there, and make a decode() land there.
#[cfg(test)]
pub(super) fn before_layered_draw() {
  BEFORE_LAYERED_DRAW.with(|hook| {
    if let Some(hook) = hook.borrow_mut().as_mut() {
      hook();
    }
  });
}

#[cfg(not(test))]
pub(super) fn before_store_frames() {}

#[cfg(not(test))]
pub(super) fn before_layered_draw() {}

/// Runs in `draw_frames` before each frame it decodes, before it looks for a close() or a
/// reset(): the tests make one land there, while the frames are drawn.
#[cfg(test)]
pub(super) fn before_layered_frame() {
  BEFORE_LAYERED_FRAME.with(|hook| {
    if let Some(hook) = hook.borrow_mut().as_mut() {
      hook();
    }
  });
}

#[cfg(not(test))]
pub(super) fn before_layered_frame() {}

/// Runs in `decode_cached_frame` after its first look, just before a decode() reads the data
/// itself: the tests make a read start its draw there.
#[cfg(test)]
pub(super) fn before_decode_read() {
  BEFORE_DECODE_READ.with(|hook| {
    if let Some(hook) = hook.borrow_mut().as_mut() {
      hook();
    }
  });
}

#[cfg(not(test))]
pub(super) fn before_decode_read() {}
