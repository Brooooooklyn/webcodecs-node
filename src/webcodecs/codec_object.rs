//! What a codec is on the JS thread: its state as JS sees it, its callbacks, and what keeps it
//! alive.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::sync::Arc;
use std::thread::ThreadId;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi::{check_status, sys};

use super::CodecState;
use super::event_target::{HolderRef, anchor_callback, link_holder, release_callback, upgrade_ref};

type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

/// The dictionary that every codec constructor takes.
pub struct CodecInit {
  output: Callback,
  error: Callback,
}

impl FromNapiValue for CodecInit {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let env = Env::from_raw(env);
    let init = unsafe { Object::from_napi_value(env.raw(), value)? };
    let callback = |name: &str| -> Result<Callback> {
      let Ok(function) = init.get_named_property::<Function<Unknown, UnknownReturnValue>>(name)
      else {
        let message = format!("{name} callback is required");
        env.throw_type_error(&message, None)?;
        return Err(Error::new(Status::InvalidArg, message));
      };
      function.create_ref()
    };
    Ok(Self {
      output: callback("output")?,
      error: callback("error")?,
    })
  }
}

/// A codec's callbacks: weak refs, kept alive by the anchor store for as long as the codec lives
/// (see `event_target::AnchorStore`). So a callback that refers to its codec is collected with it.
struct Callbacks {
  holder: HolderRef,
  output: usize,
  error: usize,
}

const OUTPUT: u64 = 0;
const ERROR: u64 = 1;

/// Shared by the codec class, the gate its callbacks run through (see `codec_epoch`) and the
/// flushes that wait. Only the JS thread uses it.
pub(crate) struct CodecObject {
  env: sys::napi_env,
  js_thread: ThreadId,
  /// The codec itself. A weak ref, and strong while the codec has work: JS may drop a codec right
  /// after its last encode() or decode() and still gets the outputs.
  codec: sys::napi_ref,
  /// Changed by the codec's methods and, when an error closes the codec, right before the error
  /// callback runs. The worker never changes it.
  state: Cell<CodecState>,
  /// None once closed, so that a closed codec that is still referenced keeps nothing else alive
  callbacks: RefCell<Option<Callbacks>>,
  /// Commands since the constructor or reset()
  commands: Cell<u64>,
  /// `codec` is held for commands the worker has not finished
  busy: Cell<bool>,
}

// SAFETY: only the JS thread uses the cells and the refs. Another thread can at most drop the last
// reference, when the env goes away before a flush settles, and `drop` then leaves the refs to the
// env.
unsafe impl Send for CodecObject {}
unsafe impl Sync for CodecObject {}

impl CodecObject {
  /// `codec` is the object under construction. Runs no user JS, unless `WeakMap` was replaced
  /// before the module loaded.
  pub(crate) fn new(env: &Env, codec: Object, init: CodecInit) -> Result<Arc<Self>> {
    let mut weak = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_reference(env.raw(), codec.raw(), 0, &mut weak) })?;
    let object = Arc::new(Self {
      env: env.raw(),
      js_thread: std::thread::current().id(),
      codec: weak,
      state: Cell::new(CodecState::Unconfigured),
      callbacks: RefCell::new(None),
      commands: Cell::new(0),
      busy: Cell::new(false),
    });
    let mut holder = HolderRef::default();
    let anchor = holder.prepare_codec_callbacks(env)?;
    let anchored = |id, callback: &Callback| {
      let callback = callback.borrow_back(env)?.raw();
      anchor_callback(
        env,
        anchor.as_ref().map(|anchor| anchor.holder),
        id,
        callback,
      )
    };
    let callbacks = Callbacks {
      output: anchored(OUTPUT, &init.output)?,
      error: anchored(ERROR, &init.error)?,
      holder,
    };
    object.callbacks.replace(Some(callbacks));
    if let Some(anchor) = &anchor {
      link_holder(env, codec.raw(), anchor)?;
    }
    Ok(object)
  }

  pub(crate) fn state(&self) -> CodecState {
    self.state.get()
  }

  pub(crate) fn configured(&self) {
    self.state.set(CodecState::Configured);
  }

  /// reset() dropped all work.
  pub(crate) fn reset(&self, env: &Env) {
    self.state.set(CodecState::Unconfigured);
    self.commands.set(0);
    self.finished(env, 0);
  }

  /// close() or an error closed the codec for good: no callback runs any more, and all work is
  /// dropped.
  pub(crate) fn close(&self, env: &Env) {
    self.reset(env);
    self.state.set(CodecState::Closed);
    if let Some(callbacks) = self.callbacks.take() {
      callbacks.release(env);
    }
  }

  pub(crate) fn output_callback(&self, env: &Env) -> Option<sys::napi_value> {
    let output = self.callbacks.borrow().as_ref()?.output;
    Some(upgrade_ref(env, output).ok()??.raw())
  }

  pub(crate) fn error_callback(&self, env: &Env) -> Option<sys::napi_value> {
    let error = self.callbacks.borrow().as_ref()?.error;
    Some(upgrade_ref(env, error).ok()??.raw())
  }

  /// A command goes to the worker.
  pub(crate) fn command(&self, env: &Env) {
    self.commands.set(self.commands.get() + 1);
    self.hold(env);
  }

  /// Keep the codec alive until the worker reports [`Self::commands`] finished.
  pub(crate) fn hold(&self, env: &Env) {
    if !self.busy.replace(true) {
      self.reference(env.raw());
    }
  }

  pub(crate) fn commands(&self) -> u64 {
    self.commands.get()
  }

  /// The worker finished this many commands, and everything they produced reached JS.
  pub(crate) fn finished(&self, env: &Env, commands: u64) {
    if commands == self.commands.get() && self.busy.replace(false) {
      self.unreference(env.raw());
    }
  }

  fn reference(&self, env: sys::napi_env) {
    unsafe { sys::napi_reference_ref(env, self.codec, ptr::null_mut()) };
  }

  fn unreference(&self, env: sys::napi_env) {
    unsafe { sys::napi_reference_unref(env, self.codec, ptr::null_mut()) };
  }

  fn on_js_thread(&self) -> bool {
    std::thread::current().id() == self.js_thread
  }
}

impl Callbacks {
  fn release(mut self, env: &Env) {
    let holder = self.holder.get(env);
    release_callback(env, holder, OUTPUT, self.output);
    release_callback(env, holder, ERROR, self.error);
    self.holder.clear(env.raw());
  }
}

impl Drop for CodecObject {
  fn drop(&mut self) {
    if !self.on_js_thread() {
      return;
    }
    // Only the refs: this can run in a finalizer, which must not touch JS objects.
    unsafe { sys::napi_delete_reference(self.env, self.codec) };
    if let Some(mut callbacks) = self.callbacks.take() {
      for callback in [callbacks.output, callbacks.error] {
        unsafe { sys::napi_delete_reference(self.env, callback as sys::napi_ref) };
      }
      callbacks.holder.clear(self.env);
    }
  }
}

/// Keeps a codec alive while a flush waits.
pub(crate) struct FlushHold(Arc<CodecObject>);

impl FlushHold {
  pub(crate) fn new(codec: &Arc<CodecObject>) -> Self {
    codec.reference(codec.env);
    Self(codec.clone())
  }
}

impl std::ops::Deref for FlushHold {
  type Target = CodecObject;

  fn deref(&self) -> &CodecObject {
    &self.0
  }
}

impl Drop for FlushHold {
  fn drop(&mut self) {
    // Dropped on another thread only when the env goes away
    if self.0.on_js_thread() {
      self.0.unreference(self.0.env);
    }
  }
}
