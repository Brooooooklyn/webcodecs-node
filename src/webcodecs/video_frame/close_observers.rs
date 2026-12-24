//! Callbacks that native image packages register for the close() of a frame.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;

use crate::webcodecs::error::throw_invalid_state_error;
use crate::webcodecs::event_target;
use crate::webcodecs::webidl::Instance;

use super::VideoFrame;

/// The observers of one frame that were registered in one env.
///
/// Callbacks are weak native references kept alive by the per-env anchor store in
/// event_target.rs. This keeps a callback that captures its frame collectible with that frame.
struct FrameCloseObservers {
  env: napi::sys::napi_env,
  next_id: u64,
  // (listener map key, napi_ref) pairs
  callbacks: Vec<(u64, usize)>,
  // The frame's anchor holder.
  holder: event_target::HolderRef,
}

impl FrameCloseObservers {
  fn new(env: napi::sys::napi_env) -> Self {
    Self {
      env,
      next_id: 0,
      callbacks: Vec::new(),
      holder: Default::default(),
    }
  }

  fn notify(mut self) -> Result<()> {
    let env = Env::from_raw(self.env);
    let holder = self.holder.get(&env);
    self.holder.clear(self.env);
    call_observers(&env, holder, self.callbacks)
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
  /// By [`CloseObservers::key`]. There can be several envs on a thread, one for each time that this
  /// module was loaded, and a frame can have observers from all of them and outlive any of them.
  static CLOSE_OBSERVERS: RefCell<HashMap<u64, Vec<FrameCloseObservers>>> =
    RefCell::new(HashMap::new());
}

/// Which modules know observers of a frame, and under which key. A second file of this package in the
/// process, say in the `node_modules` of an image package, takes the frames of the first, but has
/// a `CLOSE_OBSERVERS` of its own.
#[derive(Default)]
pub(super) struct CloseObservers(RefCell<Vec<(u64, &'static Module)>>);

struct Module {
  notify: fn(u64) -> Result<()>,
  forget: fn(u64),
}

static THIS_MODULE: Module = Module {
  notify: notify_all,
  forget: forget_all,
};

impl CloseObservers {
  /// Of the frame, for the observers in this module
  fn key(&self) -> u64 {
    static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
    let mut modules = self.0.borrow_mut();
    let known = modules
      .iter()
      .find(|(_, module)| std::ptr::eq(*module, &THIS_MODULE));
    if let Some((key, _)) = known {
      return *key;
    }
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    modules.push((key, &THIS_MODULE));
    key
  }

  /// Runs the callbacks of the frame, which was closed.
  pub(super) fn notify(&self) -> Result<()> {
    // Expire consumers synchronously on explicit close. Garbage collection
    // releases observer references without expiring independently owned images.
    let modules = self.0.borrow().clone();
    modules
      .into_iter()
      .try_for_each(|(key, module)| (module.notify)(key))
  }
}

impl Drop for CloseObservers {
  fn drop(&mut self) {
    // A frame wrapper can be collected while its external texture still owns
    // an image. Removing its callbacks must not perform an explicit close.
    for (key, module) in self.0.take() {
      (module.forget)(key);
    }
  }
}

fn notify_all(key: u64) -> Result<()> {
  let observers = CLOSE_OBSERVERS.with_borrow_mut(|registry| registry.remove(&key));
  observers
    .unwrap_or_default()
    .into_iter()
    .try_for_each(FrameCloseObservers::notify)
}

fn forget_all(key: u64) {
  let _ = CLOSE_OBSERVERS.try_with(|registry| {
    let observers = registry.borrow_mut().remove(&key);
    for observers in observers.into_iter().flatten() {
      observers.delete_refs();
    }
  });
}

/// Forgets the observers of an env before it ends. Runs when the module loads into it.
pub(crate) fn follow_env_of_close_observers(env: &Env) -> Result<()> {
  env.add_env_cleanup_hook(env.raw() as usize, |env| {
    let _ = CLOSE_OBSERVERS.try_with(|registry| {
      registry.borrow_mut().retain(|_, observers| {
        for ended in observers.extract_if(.., |observers| observers.env as usize == env) {
          ended.delete_refs();
        }
        !observers.is_empty()
      });
    });
  })?;
  Ok(())
}

/// Calls `f` with the observers of `env` for a frame.
fn with_observers<T>(env: &Env, key: u64, f: impl FnOnce(&mut FrameCloseObservers) -> T) -> T {
  CLOSE_OBSERVERS.with_borrow_mut(|registry| {
    let all = registry.entry(key).or_default();
    let env = env.raw();
    let index = all.iter().position(|observers| observers.env == env);
    let index = index.unwrap_or_else(|| {
      all.push(FrameCloseObservers::new(env));
      all.len() - 1
    });
    f(&mut all[index])
  })
}

fn call_observers(
  env: &Env,
  holder: Option<napi::sys::napi_value>,
  callbacks: Vec<(u64, usize)>,
) -> Result<()> {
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
  if frame.closed() {
    return throw_invalid_state_error(&env, "VideoFrame is closed");
  }
  let callback = callback.borrow_back(&env)?;
  // Reserve the id and find or make the frame's holder under a short borrow.
  // Linking a new holder can run JS when code that ran before this module
  // loaded replaced WeakMap methods, and that JS may close or register on
  // frames, so no borrow is held across it.
  let key = frame.close_observers.key();
  let (id, anchor) = with_observers(&env, key, |observers| {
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
    with_observers(&env, key, |observers| {
      observers.holder.clear(env.raw());
    });
    return Err(error);
  }
  let holder = anchor.map(|anchor| anchor.holder);
  let reference = event_target::anchor_callback(&env, holder, id, callback.raw())?;
  // JS that ran while linking may have closed the frame.
  if frame.closed() {
    event_target::release_callback(&env, holder, id, reference);
    return throw_invalid_state_error(&env, "VideoFrame is closed");
  }
  with_observers(&env, key, |observers| {
    observers.callbacks.push((id, reference));
  });
  Ok(())
}
