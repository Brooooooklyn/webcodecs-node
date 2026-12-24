//! Wakes the JS thread, from any thread.
//!
//! This is a threadsafe function. Those of napi-rs do not see to the end of the env, when Node.js
//! closes them:
//!
//! - Node.js 24 frees one only after every owner released it, which napi-rs does not do any more
//!   then. Each codec that was still there would leak one.
//! - Node.js 22 frees it at once, and napi-rs does not notice that another thread is just releasing
//!   it. That thread would use freed memory.
//!
//! So the end of the env waits for the threads that are releasing one, and releases all the others.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Weak};

use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::{
  ThreadsafeFunction, ThreadsafeFunctionCallMode, ThreadsafeFunctionHandle, UnknownReturnValue,
};
use parking_lot::RwLock;

pub(crate) struct Wake {
  function: ManuallyDrop<ThreadsafeFunction<(), UnknownReturnValue, (), Status, false, true>>,
  release: Arc<RwLock<()>>,
}

#[derive(Default)]
struct EnvWakes {
  /// Shared by the threads that release a function, and exclusive for the end of the env
  release: Arc<RwLock<()>>,
  functions: Vec<Weak<ThreadsafeFunctionHandle>>,
}

thread_local! {
  /// By env. A thread can have more than one: each load of the module has its own.
  static WAKES: RefCell<HashMap<usize, EnvWakes>> = RefCell::default();
}

impl Wake {
  /// Each call() runs `run` once, in a task of its own. JS sees `name` in stack traces. JS thread
  pub(crate) fn new(env: &Env, name: &str, run: impl Fn(&Env) + 'static) -> Result<Self> {
    let run = env.create_function_from_closure::<(), (), _>(name, move |context| {
      run(context.env);
      Ok(())
    })?;
    let key = env.raw() as usize;
    if !WAKES.with_borrow(|wakes| wakes.contains_key(&key)) {
      env.add_env_cleanup_hook(key, end)?;
      WAKES.with_borrow_mut(|wakes| wakes.insert(key, EnvWakes::default()));
    }
    let function =
      unsafe { Function::<(), UnknownReturnValue>::from_napi_value(env.raw(), run.raw()) }?
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    let release = WAKES.with_borrow_mut(|wakes| {
      let wakes = wakes.entry(key).or_default();
      wakes.add(&function.handle);
      wakes.release.clone()
    });
    Ok(Self {
      function: ManuallyDrop::new(function),
      release,
    })
  }

  /// Any thread
  pub(crate) fn call(&self) {
    let mode = ThreadsafeFunctionCallMode::NonBlocking;
    self.function.call((), mode);
  }

  /// Whether it keeps the event loop alive. It does not in the beginning. JS thread
  pub(crate) fn keep_loop_alive(&self, env: &Env, alive: bool) {
    let handle = &self.function.handle;
    handle.with_read_aborted(|ended| match (ended, alive) {
      (true, _) => sys::Status::napi_ok,
      (_, true) => unsafe { sys::napi_ref_threadsafe_function(env.raw(), handle.get_raw()) },
      (_, false) => unsafe { sys::napi_unref_threadsafe_function(env.raw(), handle.get_raw()) },
    });
  }
}

/// Any thread
impl Drop for Wake {
  fn drop(&mut self) {
    let _shared = self.release.read();
    unsafe { ManuallyDrop::drop(&mut self.function) };
  }
}

impl EnvWakes {
  fn add(&mut self, function: &Arc<ThreadsafeFunctionHandle>) {
    if self.functions.len() == self.functions.capacity() {
      self
        .functions
        .retain(|function| function.strong_count() > 0);
      self.functions.reserve(self.functions.len() + 1);
    }
    self.functions.push(Arc::downgrade(function));
  }
}

/// Node.js runs this before it frees any of the functions of the env, also when it closed them
/// already: a handle of libuv is gone only after another turn of the event loop.
fn end(key: usize) {
  let wakes = WAKES.with_borrow_mut(|wakes| wakes.remove(&key));
  let Some(EnvWakes { release, functions }) = wakes else {
    return;
  };
  let _exclusive = release.write();
  for function in functions.iter().filter_map(Weak::upgrade) {
    function.with_write_aborted(|mut ended| {
      if !std::mem::replace(&mut *ended, true) {
        let mode = sys::ThreadsafeFunctionReleaseMode::release;
        unsafe { sys::napi_release_threadsafe_function(function.get_raw(), mode) };
      }
    });
  }
}
