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
    QUIET.try_with(Cell::get).unwrap_or(0) > 0
  }
}

impl Drop for QuietLog {
  fn drop(&mut self) {
    let _ = QUIET.try_with(|quiet| quiet.set(quiet.get().saturating_sub(1)));
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn quiet_log_nests_on_current_thread() {
    assert!(!QuietLog::is_active());
    {
      let _outer = QuietLog::start();
      assert!(QuietLog::is_active());
      {
        let _inner = QuietLog::start();
        assert!(QuietLog::is_active());
      }
      assert!(QuietLog::is_active());
    }
    assert!(!QuietLog::is_active());
  }
}
