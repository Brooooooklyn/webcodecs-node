//! Callbacks that native image packages register for the close() of a frame.

use std::cell::RefCell;
use std::collections::HashMap;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;

use crate::webcodecs::error::throw_invalid_state_error;
use crate::webcodecs::event_target;
use crate::webcodecs::webidl::Instance;

use super::VideoFrame;

// Callbacks are weak native references kept alive by the per-env anchor store in
// event_target.rs. This keeps a callback that captures its frame collectible with that frame.
struct FrameCloseObservers {
  env: napi::sys::napi_env,
  next_id: u64,
  // (listener map key, napi_ref) pairs
  callbacks: Vec<(u64, usize)>,
  // The frame's anchor holder.
  holder: event_target::HolderRef,
}

impl FrameCloseObservers {
  fn new(env: napi::sys::napi_env, next_id: u64) -> Self {
    Self {
      env,
      next_id,
      callbacks: Vec::new(),
      holder: Default::default(),
    }
  }

  /// Delete every napi_ref this entry owns (JS thread).
  fn delete_refs(mut self) {
    for (_, reference) in self.callbacks.drain(..) {
      unsafe { napi::sys::napi_delete_reference(self.env, reference as napi::sys::napi_ref) };
    }
    self.holder.clear(self.env);
  }
}

thread_local! {
  static CLOSE_OBSERVERS: RefCell<HashMap<u64, FrameCloseObservers>> = RefCell::new(HashMap::new());
}

/// Runs the callbacks of a frame that was closed.
pub(super) fn notify(env: &Env, observer_id: u64) -> Result<()> {
  // Expire consumers synchronously on explicit close. Garbage collection
  // releases observer references without expiring independently owned images.
  let observers = CLOSE_OBSERVERS.with(|registry| registry.borrow_mut().remove(&observer_id));
  let (holder, callbacks) = match observers {
    Some(mut entry) => {
      let holder = entry.holder.get(env);
      entry.holder.clear(env.raw());
      (holder, std::mem::take(&mut entry.callbacks))
    }
    None => (None, Vec::new()),
  };
  let mut thrown = Vec::new();
  for (id, reference) in callbacks {
    let callback = event_target::upgrade_ref(env, reference)?;
    event_target::release_callback(env, holder, id, reference);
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
    event_target::report_exception(env, exception);
  }
  Ok(())
}

impl Drop for VideoFrame {
  fn drop(&mut self) {
    // A frame wrapper can be collected while its external texture still owns
    // an image. Removing its callbacks must not perform an explicit close.
    let _ = CLOSE_OBSERVERS.try_with(|registry| {
      let observers = registry.borrow_mut().remove(&self.observer_id);
      if let Some(observers) = observers {
        observers.delete_refs();
      }
    });
  }
}

/// Native image consumers subscribe to explicit close without changing the browser interface.
#[napi(
  catch_unwind,
  js_name = "registerVideoFrameCloseObserver",
  ts_args_type = "frame: VideoFrame, callback: () => void"
)]
// Only napi's registration refers to it, and `cargo test` builds leave that out.
#[cfg_attr(test, allow(dead_code))]
pub fn register_video_frame_close_observer(
  env: Env,
  frame: Instance<VideoFrame>,
  callback: FunctionRef<(), UnknownReturnValue>,
) -> Result<()> {
  if frame.closed()? {
    return throw_invalid_state_error(&env, "VideoFrame is closed");
  }
  let callback = callback.borrow_back(&env)?;
  // Reserve the id and find or make the frame's holder under a short borrow.
  // Linking a new holder can run JS when code that ran before this module
  // loaded replaced WeakMap methods, and that JS may close or register on
  // frames, so no borrow is held across it.
  let (id, anchor) = CLOSE_OBSERVERS.with(|registry| {
    let mut registry = registry.borrow_mut();
    let observers = registry
      .entry(frame.observer_id)
      .or_insert_with(|| FrameCloseObservers::new(env.raw(), 0));
    let id = observers.next_id;
    observers.next_id += 1;
    (id, observers.holder.prepare(&env))
  });
  let anchor = anchor?;
  if let Some(ref anchor) = anchor
    && let Err(error) = event_target::link_holder(&env, frame.0.value, anchor)
  {
    // An unlinked holder keeps nothing alive: forget it so the next
    // registration makes a new one.
    CLOSE_OBSERVERS.with(|registry| {
      if let Some(observers) = registry.borrow_mut().get_mut(&frame.observer_id) {
        observers.holder.clear(env.raw());
      }
    });
    return Err(error);
  }
  let holder = anchor.map(|anchor| anchor.holder);
  let reference = event_target::anchor_callback(&env, holder, id, callback.raw())?;
  // JS that ran while linking may have closed the frame.
  if frame.closed()? {
    event_target::release_callback(&env, holder, id, reference);
    return throw_invalid_state_error(&env, "VideoFrame is closed");
  }
  CLOSE_OBSERVERS.with(|registry| {
    registry
      .borrow_mut()
      .entry(frame.observer_id)
      .or_insert_with(|| FrameCloseObservers::new(env.raw(), id + 1))
      .callbacks
      .push((id, reference));
  });
  Ok(())
}
