//! Places in the work of a decoder where the unit tests run code of their own: they make a reset()
//! or a close() land there, while the work runs. Nothing without them.

#[cfg(test)]
use std::cell::RefCell;

#[cfg(test)]
type Hook = RefCell<Option<Box<dyn FnMut()>>>;

#[cfg(test)]
thread_local! {
  /// Once `jpeg_frame` has decoded, before it records what it found
  pub(super) static AFTER_JPEG_DECODE: Hook = const { RefCell::new(None) };
  /// Before each frame that a decode() decodes, before it looks for a close() or a reset()
  pub(super) static BEFORE_FRAME: Hook = const { RefCell::new(None) };
}

#[cfg(test)]
fn run(hook: &RefCell<Option<Box<dyn FnMut()>>>) {
  if let Some(hook) = hook.borrow_mut().as_mut() {
    hook();
  }
}

pub(super) fn after_jpeg_decode() {
  #[cfg(test)]
  AFTER_JPEG_DECODE.with(run);
}

pub(super) fn before_frame() {
  #[cfg(test)]
  BEFORE_FRAME.with(run);
}
