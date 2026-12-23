//! How loud FFmpeg's messages are.

use std::cell::Cell;
use std::marker::PhantomData;

thread_local! {
  static QUIET: Cell<u32> = const { Cell::new(0) };
}

/// While one exists, what FFmpeg says on this thread is logged at debug level at most: for calls
/// that are expected to fail, such as opening a device the machine may not have.
pub struct QuietLog(PhantomData<*const ()>);

impl QuietLog {
  pub fn start() -> Self {
    QUIET.set(QUIET.get() + 1);
    Self(PhantomData)
  }

  pub fn is_active() -> bool {
    QUIET.get() > 0
  }
}

impl Drop for QuietLog {
  fn drop(&mut self) {
    QUIET.set(QUIET.get() - 1);
  }
}
