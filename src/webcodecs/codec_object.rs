//! What a codec is on the JS thread: its state as JS sees it, its callbacks and listeners, its
//! pending flushes, and what keeps it alive.
//!
//! Like a pending `fs` call, a codec with work keeps the event loop (and itself) alive until JS has
//! got all that comes of it: outputs, an error, dequeue events that somebody listens for, and flush()
//! results. An idle codec does not, whatever JS waits for.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{
  ThreadsafeFunction, ThreadsafeFunctionCallMode, UnknownReturnValue,
};
use napi::{JsError, check_status, sys};

use super::CodecState;
use super::codec_queue::{Output, Wakeups};
use super::error::{take_pending_exception, type_error};
use super::event_target::{
  DispatchedEvent, EventListeners, HolderRef, anchor_callback, dispatch, link_holder,
  release_callback, upgrade_ref,
};
use super::external_memory::{ExternalMemory, Keeper};
use super::webidl::{Dictionary, FromDictionary, dictionary_arguments};

type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

/// The dictionary that every codec constructor takes.
pub struct CodecInit {
  output: Callback,
  error: Callback,
}

impl FromDictionary<'_> for CodecInit {
  const NAME: &'static str = "CodecInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let callback = |value: Unknown| match value.get_type()? {
      ValueType::Function => {
        unsafe { value.cast::<Function<Unknown, UnknownReturnValue>>() }?.create_ref()
      }
      _ => Err(type_error("The provided value is not a function.")),
    };
    let error = init.require("error", callback)?;
    let output = init.require("output", callback)?;
    Ok(Self { output, error })
  }
}

dictionary_arguments!(CodecInit);

/// A codec's callbacks: weak refs, kept alive by the anchor store for as long as the codec lives
/// (see `event_target::AnchorStore`). So a callback that refers to its codec is collected with it.
struct Callbacks {
  holder: HolderRef,
  output: usize,
  error: usize,
}

const OUTPUT: u64 = 0;
const ERROR: u64 = 1;

/// Wakes the JS thread, from any thread. It keeps the env alive only while `CodecObject` says so.
pub(crate) type Wake = ThreadsafeFunction<(), UnknownReturnValue, (), Status, false, true>;

/// Only the JS thread uses it.
pub(crate) struct CodecObject {
  env: sys::napi_env,
  /// The codec itself. A weak ref, and strong while the codec has work: JS may drop a codec right
  /// after its last encode() or decode() and still gets the outputs.
  codec: sys::napi_ref,
  /// Changed by the codec's methods and, when an error closes the codec, right before the error
  /// callback runs. The worker never changes it.
  state: Cell<CodecState>,
  /// None once closed, so that a closed codec that is still referenced keeps nothing else alive
  callbacks: RefCell<Option<Callbacks>>,
  pub(crate) listeners: EventListeners,
  /// The queue size JS sees while the listeners of a dequeue event run: what the queue held when
  /// the event started, plus what was queued since. The worker goes on meanwhile, but what it
  /// takes then has an event of its own, whose listeners must see a smaller queue.
  size_during_event: Cell<Option<u32>>,
  /// Of the pending flushes, oldest first
  flushes: RefCell<VecDeque<sys::napi_deferred>>,
  /// Weak: its closure owns this object
  wake: OnceCell<Weak<Wake>>,
  /// `codec` is a strong ref, and `wake` keeps the env alive
  busy: Cell<bool>,
  memory: RefCell<ExternalMemory>,
}

impl CodecObject {
  /// `codec` is the object under construction. Runs no user JS, unless `WeakMap` was replaced
  /// before the module loaded.
  pub(crate) fn new(env: &Env, codec: Object, init: CodecInit) -> Result<Rc<Self>> {
    let mut weak = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_reference(env.raw(), codec.raw(), 0, &mut weak) })?;
    let object = Rc::new(Self {
      env: env.raw(),
      codec: weak,
      state: Cell::new(CodecState::Unconfigured),
      callbacks: RefCell::default(),
      listeners: EventListeners::default(),
      size_during_event: Cell::default(),
      flushes: RefCell::default(),
      wake: OnceCell::new(),
      busy: Cell::default(),
      memory: RefCell::default(),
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

  pub(crate) fn set_state(&self, state: CodecState) {
    self.state.set(state);
  }

  /// Tell V8 about how many bytes the worker keeps for this codec from now on.
  pub(crate) fn keeps(&self, bytes: u64) {
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    let mut memory = self.memory.borrow_mut();
    memory.update(self.env, Keeper::Codec, bytes);
  }

  /// JS may drop the codec. Also when it goes away the codec is still the target of its events.
  pub(crate) fn codec<'env>(&self, env: &'env Env) -> Option<Object<'env>> {
    let mut value = ptr::null_mut();
    let status = unsafe { sys::napi_get_reference_value(env.raw(), self.codec, &mut value) };
    if status != sys::Status::napi_ok || value.is_null() {
      return None;
    }
    unsafe { Object::from_napi_value(env.raw(), value) }.ok()
  }

  /// close() or an error closed the codec for good. Returns its error callback; neither callback
  /// runs any more.
  pub(crate) fn close(&self, env: &Env) -> Option<sys::napi_value> {
    self.state.set(CodecState::Closed);
    let callbacks = self.callbacks.take()?;
    let error = upgrade_ref(env, callbacks.error).ok().flatten();
    callbacks.release(env);
    Some(error?.raw())
  }

  /// Hand an output to JS.
  pub(crate) fn output(&self, env: &Env, output: Output) {
    let callback = self.callbacks.borrow().as_ref().map(|all| all.output);
    let Some(callback) = callback.and_then(|callback| upgrade_ref(env, callback).ok()?) else {
      return;
    };
    match output.into_args(env.raw()) {
      Ok(args) => {
        call(env, callback.raw(), &args);
      }
      Err(error) => report(env, thrown_value(env, error)),
    }
  }

  /// Run the dequeue event. `size`: of the queue now
  pub(crate) fn dequeue(&self, env: &Env, size: u32) {
    self.size_during_event.set(Some(size));
    self.dispatch(env, &DispatchedEvent::dequeue());
    self.size_during_event.set(None);
  }

  pub(crate) fn dispatch(&self, env: &Env, event: &DispatchedEvent) {
    dispatch(env, &self.listeners, self.codec(env), event);
  }

  /// The queue size to show JS. `size`: of the queue now
  pub(crate) fn visible_size(&self, size: u32) -> u32 {
    self.size_during_event.get().unwrap_or(size)
  }

  /// The queue got one more item, or lost all.
  pub(crate) fn resize(&self, change: impl FnOnce(u32) -> u32) {
    self
      .size_during_event
      .set(self.size_during_event.get().map(change));
  }

  pub(crate) fn add_flush(&self, flush: sys::napi_deferred) {
    self.flushes.borrow_mut().push_back(flush);
  }

  /// The oldest flush is done.
  pub(crate) fn resolve_flush(&self, env: &Env) {
    let flush = self.flushes.borrow_mut().pop_front();
    if let Some(flush) = flush {
      let mut undefined = ptr::null_mut();
      unsafe {
        sys::napi_get_undefined(env.raw(), &mut undefined);
        sys::napi_resolve_deferred(env.raw(), flush, undefined);
      }
    }
  }

  pub(crate) fn take_flushes(&self) -> VecDeque<sys::napi_deferred> {
    self.flushes.take()
  }

  /// `wake` runs a closure that owns this object.
  pub(crate) fn set_wake(&self, wake: &Arc<Wake>) {
    let _ = self.wake.set(Arc::downgrade(wake));
  }

  pub(crate) fn wake(&self, wakeups: Wakeups) {
    if let Some(wake) = self.wake.get().and_then(Weak::upgrade) {
      wake_js(&wake, wakeups);
    }
  }

  /// While the codec is busy, keep it and the env alive (see the module docs).
  pub(crate) fn keep_alive(&self, env: &Env, busy: bool) {
    if self.busy.replace(busy) == busy {
      return;
    }
    let wake = self.wake.get().and_then(Weak::upgrade);
    unsafe {
      let env = env.raw();
      if busy {
        sys::napi_reference_ref(env, self.codec, ptr::null_mut());
        wake.map(|wake| sys::napi_ref_threadsafe_function(env, wake.handle.get_raw()));
      } else {
        sys::napi_reference_unref(env, self.codec, ptr::null_mut());
        wake.map(|wake| sys::napi_unref_threadsafe_function(env, wake.handle.get_raw()));
      }
    }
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

/// Only the refs: this can run in a finalizer, which must not touch JS objects.
impl Drop for CodecObject {
  fn drop(&mut self) {
    unsafe { sys::napi_delete_reference(self.env, self.codec) };
    self.listeners.delete_refs(self.env);
    if let Some(mut callbacks) = self.callbacks.take() {
      for callback in [callbacks.output, callbacks.error] {
        unsafe { sys::napi_delete_reference(self.env, callback as sys::napi_ref) };
      }
      callbacks.holder.clear(self.env);
    }
  }
}

pub(crate) fn new_promise(env: &Env) -> Result<(sys::napi_deferred, PromiseRaw<'_, Unknown<'_>>)> {
  let mut deferred = ptr::null_mut();
  let mut promise = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_promise(env.raw(), &mut deferred, &mut promise) })?;
  Ok((deferred, PromiseRaw::new(env.raw(), promise)))
}

pub(crate) fn reject(
  env: &Env,
  promises: impl IntoIterator<Item = sys::napi_deferred>,
  error: sys::napi_value,
) {
  for promise in promises {
    unsafe { sys::napi_reject_deferred(env.raw(), promise, error) };
  }
}

/// Any thread
pub(crate) fn wake_js(wake: &Wake, Wakeups(count): Wakeups) {
  for _ in 0..count {
    wake.call((), ThreadsafeFunctionCallMode::NonBlocking);
  }
}

/// Call a callback and return what it returns. What it throws is an uncaught exception, as from any
/// other task, and the result is None.
pub(crate) fn call(
  env: &Env,
  callback: sys::napi_value,
  args: &[sys::napi_value],
) -> Option<sys::napi_value> {
  let mut this = ptr::null_mut();
  let mut result = ptr::null_mut();
  let status = unsafe {
    sys::napi_get_undefined(env.raw(), &mut this);
    sys::napi_call_function(
      env.raw(),
      this,
      callback,
      args.len(),
      args.as_ptr(),
      &mut result,
    )
  };
  match check_status!(status) {
    Ok(()) => Some(result),
    Err(error) => {
      report(env, thrown_value(env, error));
      None
    }
  }
}

/// What JS threw, or else `error` as a JS value
pub(crate) fn thrown_value(env: &Env, error: Error) -> sys::napi_value {
  match take_pending_exception(env) {
    Ok(Some(thrown)) => thrown.raw(),
    _ => unsafe { JsError::from(error).into_value(env.raw()) },
  }
}

pub(crate) fn report(env: &Env, exception: sys::napi_value) {
  unsafe { sys::napi_fatal_exception(env.raw(), exception) };
}
