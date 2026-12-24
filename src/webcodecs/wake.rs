//! Wakes the JS thread, from any thread.
//!
//! This is a threadsafe function. Those of napi-rs do not see to the end of the env, when Node.js
//! closes them:
//!
//! - Node.js 24 frees one only after every owner released it, which napi-rs does not do any more
//!   then. Each codec that was still there would leak one.
//! - Node.js 22 frees it at once, and napi-rs does not notice that another thread is just releasing
//!   it. That thread would use freed memory.
//! - Each call allocates, and what is still in the queue is not freed.
//!
//! So here whoever is first gives the function back: the owner of the `Wake`, or the end of the env.
//! The other one waits for that, and then finds nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, Weak};

use napi::bindgen_prelude::*;
use napi::{check_status, sys};
use parking_lot::Mutex;

use super::codec_object::report;
use super::demuxer_base::panic_payload_message;
use super::error::{error_value, failed, take_pending_exception};

pub(crate) struct Wake(Arc<Function>);

/// None once it was given back
struct Function(Mutex<Option<sys::napi_threadsafe_function>>);

// SAFETY: any thread may call and release it. It is only used under the lock.
unsafe impl Send for Function {}
unsafe impl Sync for Function {}

/// What Node.js keeps for the function
struct Context<F> {
  run: F,
  function: Arc<Function>,
}

thread_local! {
  /// By env. A thread can have more than one: each load of the module has its own.
  static FUNCTIONS: RefCell<HashMap<usize, Vec<Weak<Function>>>> = RefCell::default();
}

impl Wake {
  /// Each call() runs `run` once, in a task of its own. `name` is for async_hooks. JS thread
  pub(crate) fn new<F: Fn(&Env) + 'static>(env: &Env, name: &str, run: F) -> Result<Self> {
    let key = env.raw() as usize;
    if !FUNCTIONS.with_borrow(|functions| functions.contains_key(&key)) {
      env.add_env_cleanup_hook(key, end)?;
      FUNCTIONS.with_borrow_mut(|functions| functions.insert(key, Vec::new()));
    }
    let name = env.create_string(name)?;
    let function = Arc::new(Function(Mutex::new(None)));
    let context = Box::into_raw(Box::new(Context {
      run,
      function: function.clone(),
    }));
    let mut raw = ptr::null_mut();
    // SAFETY: values of this env. `finalize` gets the context when nothing uses it any more.
    let status = unsafe {
      sys::napi_create_threadsafe_function(
        env.raw(),
        ptr::null_mut(),
        ptr::null_mut(),
        name.raw(),
        0,
        1,
        context.cast(),
        Some(finalize::<F>),
        context.cast(),
        Some(on_call::<F>),
        &mut raw,
      )
    };
    if let Err(error) = check_status!(status) {
      // SAFETY: nobody else has it
      drop(unsafe { Box::from_raw(context) });
      return Err(error);
    }
    *function.0.lock() = Some(raw);
    FUNCTIONS.with_borrow_mut(|functions| remember(functions.entry(key).or_default(), &function));
    let wake = Self(function);
    wake.keep_loop_alive(env, false);
    Ok(wake)
  }

  /// Any thread
  pub(crate) fn call(&self) {
    let mut function = self.0.0.lock();
    if let Some(raw) = *function {
      let mode = sys::ThreadsafeFunctionCallMode::nonblocking;
      let status = unsafe { sys::napi_call_threadsafe_function(raw, ptr::null_mut(), mode) };
      if status == sys::Status::napi_closing {
        // This gave it back.
        *function = None;
      }
    }
  }

  /// Whether it keeps the event loop alive. It does not in the beginning. JS thread
  pub(crate) fn keep_loop_alive(&self, env: &Env, alive: bool) {
    if let Some(raw) = *self.0.0.lock() {
      unsafe {
        if alive {
          sys::napi_ref_threadsafe_function(env.raw(), raw);
        } else {
          sys::napi_unref_threadsafe_function(env.raw(), raw);
        }
      }
    }
  }
}

/// Any thread
impl Drop for Wake {
  fn drop(&mut self) {
    self.0.give_back();
  }
}

impl Function {
  fn give_back(&self) {
    // Until the call is over, so that nobody frees the function meanwhile
    let mut function = self.0.lock();
    if let Some(raw) = function.take() {
      let mode = sys::ThreadsafeFunctionReleaseMode::release;
      unsafe { sys::napi_release_threadsafe_function(raw, mode) };
    }
  }
}

fn remember(functions: &mut Vec<Weak<Function>>, function: &Arc<Function>) {
  if functions.len() == functions.capacity() {
    functions.retain(|function| function.strong_count() > 0);
    functions.reserve(functions.len() + 1);
  }
  functions.push(Arc::downgrade(function));
}

/// Node.js runs this before it frees any of the functions of the env, also when it closed them
/// already: a handle of libuv is gone only after another turn of the event loop.
fn end(key: usize) {
  let functions = FUNCTIONS.with_borrow_mut(|functions| functions.remove(&key));
  for function in functions.iter().flatten().filter_map(Weak::upgrade) {
    function.give_back();
  }
}

unsafe extern "C" fn on_call<F: Fn(&Env)>(
  env: sys::napi_env,
  _function: sys::napi_value,
  context: *mut c_void,
  _data: *mut c_void,
) {
  // Without an env, this is one of the calls that are left at its end.
  if env.is_null() {
    return;
  }
  let env = Env::from_raw(env);
  // SAFETY: it is there until `finalize`
  let context = unsafe { &*context.cast::<Context<F>>() };
  let ran = catch_unwind(AssertUnwindSafe(|| (context.run)(&env)));
  // Node.js would only print a warning and drop it.
  if let Ok(Some(thrown)) = take_pending_exception(&env) {
    report(&env, thrown.raw());
  }
  if let Err(panic) = ran {
    let error = failed(panic_payload_message(&*panic));
    report(&env, error_value(&env, error));
  }
}

/// The function is gone.
unsafe extern "C" fn finalize<F>(_env: sys::napi_env, context: *mut c_void, _hint: *mut c_void) {
  // SAFETY: from `Wake::new`, and Node.js calls this once
  let context = unsafe { Box::from_raw(context.cast::<Context<F>>()) };
  *context.function.0.lock() = None;
  let _ = catch_unwind(AssertUnwindSafe(|| drop(context)));
}
