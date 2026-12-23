//! Shared EventTarget dispatch for WebCodecs codec classes.
//!
//! Each codec keeps a registry of JS listener callbacks, for the JS thread only. A dispatch calls
//! them all with one Event, so every listener observes the same event identity and
//! `event.target`/`event.currentTarget`/`this` resolve to the codec object, matching DOM
//! EventTarget semantics.

use napi::Env;
use napi::bindgen_prelude::*;
use napi::check_status;
use napi::sys;
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::after_task::after_task_with_napi;
use super::codec_object::thrown_value;
use super::error::{
  invalid_state_error, new_event, take_pending_exception, throw_as_native_error, type_error,
};
use super::webidl::{
  Dictionary, FromDictionary, boolean, dictionary_arguments, is_dictionary, string,
};

impl DispatchedEvent<'_> {
  pub(crate) fn dequeue() -> Self {
    Self {
      event_type: DEQUEUE.to_string(),
      event: None,
    }
  }
}

/// The one event that a codec fires itself
const DEQUEUE: &str = "dequeue";

/// The callback of addEventListener() and removeEventListener(): a function or an object with
/// handleEvent(), and None for null, with which both do nothing
pub struct EventListener<'env>(Option<Unknown<'env>>);

impl FromNapiValue for EventListener<'_> {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let value = unsafe { Unknown::from_raw_unchecked(env, value) };
    match value.get_type()? {
      ValueType::Undefined | ValueType::Null => Ok(Self(None)),
      ValueType::Object | ValueType::Function => Ok(Self(Some(value))),
      _ => {
        let error = type_error("The provided value is not of type 'EventListener'.");
        Err(throw_as_native_error(&Env::from_raw(env), error))
      }
    }
  }
}

/// The value of `ondequeue`. Anything but an object is null.
pub struct EventHandler<'env>(Option<Unknown<'env>>);

impl FromNapiValue for EventHandler<'_> {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let value = unsafe { Unknown::from_raw_unchecked(env, value) };
    let is_object = matches!(value.get_type()?, ValueType::Object | ValueType::Function);
    Ok(Self(is_object.then_some(value)))
  }
}

/// What dispatchEvent() takes: an Event or, unlike in browsers, only the type of one
pub struct DispatchedEvent<'env> {
  event_type: String,
  event: Option<Object<'env>>,
}

impl<'env> DispatchedEvent<'env> {
  fn convert(value: Unknown<'env>) -> Result<Self> {
    if value.get_type()? == ValueType::String {
      return Ok(Self {
        event_type: string(value)?,
        event: None,
      });
    }
    let event = instance_of_global(value, "Event")?;
    if event.get_named_property::<u32>("eventPhase")? != 0 {
      return Err(invalid_state_error(
        "The event is already being dispatched.",
      ));
    }
    Ok(Self {
      event_type: string(event.get_named_property("type")?)?,
      event: Some(event),
    })
  }

  /// What dispatchEvent() returns
  pub(crate) fn is_not_canceled(&self) -> Result<bool> {
    let Some(event) = &self.event else {
      return Ok(true);
    };
    Ok(!boolean(event.get_named_property("defaultPrevented")?)?)
  }
}

impl FromNapiValue for DispatchedEvent<'_> {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let value = unsafe { Unknown::from_raw_unchecked(env, value) };
    Self::convert(value).map_err(|error| throw_as_native_error(&Env::from_raw(env), error))
  }
}

/// An object of a class of the platform
fn instance_of_global<'env>(value: Unknown<'env>, class: &str) -> Result<Object<'env>> {
  let env = value.value().env;
  if matches!(value.get_type()?, ValueType::Object | ValueType::Function) {
    let global = Env::from_raw(env).get_global()?;
    let constructor: Unknown = global.get_named_property(class)?;
    let object = Object::from_raw(env, value.raw());
    if constructor.get_type()? == ValueType::Function && object.instanceof(constructor)? {
      return Ok(object);
    }
  }
  Err(type_error(&format!(
    "The provided value is not of type '{class}'."
  )))
}

/// What addEventListener() takes: a dictionary, or a boolean for `capture`
pub struct AddEventListenerOptions {
  capture: bool,
  once: bool,
  /// An AbortSignal, valid during the call
  signal: Option<sys::napi_value>,
}

/// What removeEventListener() takes: a dictionary, or a boolean for `capture`
pub struct EventListenerOptions {
  capture: bool,
}

impl FromDictionary<'_> for AddEventListenerOptions {
  const NAME: &'static str = "AddEventListenerOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let signal = |value| Ok(instance_of_global(value, "AbortSignal")?.raw());
    Ok(Self {
      capture: options.get("capture", boolean)?.unwrap_or(false),
      once: options.get("once", boolean)?.unwrap_or(false),
      signal: options.get("signal", signal)?,
    })
  }

  fn convert(value: Unknown) -> Result<Self> {
    if is_dictionary(&value)? {
      return Self::read(&Dictionary::new(value, Self::NAME)?);
    }
    let capture = boolean(value)?;
    Ok(Self {
      capture,
      once: false,
      signal: None,
    })
  }
}

impl FromDictionary<'_> for EventListenerOptions {
  const NAME: &'static str = "EventListenerOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let capture = options.get("capture", boolean)?.unwrap_or(false);
    Ok(Self { capture })
  }

  fn convert(value: Unknown) -> Result<Self> {
    if is_dictionary(&value)? {
      return Self::read(&Dictionary::new(value, Self::NAME)?);
    }
    let capture = boolean(value)?;
    Ok(Self { capture })
  }
}

dictionary_arguments!(AddEventListenerOptions, EventListenerOptions);

/// A registered event listener. `callback` is a WEAK napi_ref — the JS
/// callback is kept alive by the per-env anchor store (see [`AnchorStore`]),
/// so the codec→listener edge never roots the listener and a retained-event
/// cycle stays collectable.
struct EventListenerEntry {
  id: u64,
  once: bool,
  /// DOM capture flag — part of listener identity for add/remove matching.
  capture: bool,
  callback: usize,
  /// The AbortSignal of the registration, with an id of its own and held like the callback. The
  /// signal learns nothing of the listener, which would stay on it: whether it is aborted is read
  /// where that shows, before a listener is called and when one is added.
  signal: Option<(u64, usize)>,
}

/// The event listeners of a codec.
///
/// Nothing that borrows the registry may run user JS, which can call back into the same codec:
/// neither the calls of the listeners nor linking a new holder from the codec (the
/// `WeakMap.prototype.set` captured at load, which is user JS if `WeakMap` was replaced before the
/// module loaded).
#[derive(Default)]
pub(crate) struct EventListeners(RefCell<Registry>);

#[derive(Default)]
struct Registry {
  listeners: HashMap<String, Vec<EventListenerEntry>>,
  /// The codec's anchor holder (see [`AnchorStore`]).
  holder: HolderRef,
  next_listener_id: u64,
  /// The ondequeue event handler property value (weak napi_ref, kept alive by
  /// the anchor store like ordinary listeners), plus its registration-order
  /// id — an event handler participates in listener ordering, so assigning it
  /// after addEventListener must run it after earlier registrations.
  ondequeue: Option<usize>,
  ondequeue_id: u64,
}

impl EventListeners {
  /// Whether anything runs for a dequeue event
  pub(crate) fn hears_dequeue(&self) -> bool {
    let registry = self.0.borrow();
    registry.ondequeue.is_some() || registry.listeners.contains_key(DEQUEUE)
  }

  /// Borrow the registry with its holder to anchor a callback in, linked from the codec first if
  /// it is new. No holder: there is no store, so the callback falls back to a strong ref.
  fn with_holder(
    &self,
    env: &Env,
    codec: Object,
  ) -> Result<(RefMut<'_, Registry>, Option<sys::napi_value>)> {
    // A call that runs while the holder is linked finds it recorded and does not link it again.
    let anchor = self.0.borrow_mut().holder.prepare(env)?;
    if let Some(anchor) = &anchor
      && let Err(error) = link_holder(env, codec.raw(), anchor)
    {
      // It would not keep callbacks alive: the next registration makes a new one.
      self.0.borrow_mut().holder.clear(env.raw());
      return Err(error);
    }
    Ok((self.0.borrow_mut(), anchor.map(|anchor| anchor.holder)))
  }

  /// DOM addEventListener. Re-registering the identical callback with the same capture flag for
  /// the same type is a no-op per DOM spec.
  pub(crate) fn add(
    &self,
    env: &Env,
    codec: Object,
    event_type: String,
    EventListener(callback): EventListener,
    options: AddEventListenerOptions,
  ) -> Result<()> {
    let signal = options
      .signal
      .map(|signal| Object::from_raw(env.raw(), signal));
    if let Some(signal) = &signal
      && is_aborted(signal)?
    {
      return Ok(());
    }
    let Some(callback) = callback else {
      return Ok(());
    };
    self.forget_aborted(env);
    let (mut registry, holder) = self.with_holder(env, codec)?;
    if registry
      .position(env, &event_type, callback, options.capture)
      .is_some()
    {
      return Ok(());
    }
    let mut anchor = |value| {
      let id = registry.new_id();
      Ok::<_, Error>((id, anchor_callback(env, holder, id, value)?))
    };
    let signal = signal.map(|signal| anchor(signal.raw())).transpose()?;
    let (id, callback) = anchor(callback.raw())?;
    registry
      .listeners
      .entry(event_type)
      .or_default()
      .push(EventListenerEntry {
        id,
        once: options.once,
        capture: options.capture,
        callback,
        signal,
      });
    Ok(())
  }

  /// Forget the listeners that a signal ended, so that they do not pile up when no event comes.
  fn forget_aborted(&self, env: &Env) {
    // Asking a signal can run page code, which can remove any of them.
    let mut signals = Vec::new();
    for (event_type, listeners) in &self.0.borrow().listeners {
      for listener in listeners {
        if let Some(signal) = listener.signal(env) {
          signals.push((event_type.clone(), listener.id, signal));
        }
      }
    }
    for (event_type, id, signal) in signals {
      match is_aborted(&signal) {
        Ok(true) => self.0.borrow_mut().remove_id(env, &event_type, id),
        Ok(false) => {}
        Err(error) => report_exception(env, thrown_value(env, error)),
      }
    }
  }

  /// DOM removeEventListener: remove the listener whose callback strict-equals the one passed with
  /// a matching capture flag.
  pub(crate) fn remove(
    &self,
    env: &Env,
    event_type: &str,
    EventListener(callback): EventListener,
    options: EventListenerOptions,
  ) {
    let Some(callback) = callback else { return };
    let mut registry = self.0.borrow_mut();
    if let Some(index) = registry.position(env, event_type, callback, options.capture) {
      registry.remove(env, event_type, index);
    }
  }

  /// The codec's `ondequeue` setter. Replacing a handler keeps its place among the listeners; only
  /// a null -> non-null transition is a new registration (DOM event-handler semantics).
  pub(crate) fn set_ondequeue(
    &self,
    env: &Env,
    codec: Object,
    EventHandler(handler): EventHandler,
  ) -> Result<()> {
    let Some(handler) = handler else {
      let mut registry = self.0.borrow_mut();
      let holder = registry.holder.get(env);
      if let Some(old) = registry.ondequeue.take() {
        release_callback(env, holder, registry.ondequeue_id, old);
      }
      return Ok(());
    };
    let (mut registry, holder) = self.with_holder(env, codec)?;
    match registry.ondequeue.take() {
      Some(old) => release_callback(env, holder, registry.ondequeue_id, old),
      None => registry.ondequeue_id = registry.new_id(),
    }
    registry.ondequeue = Some(anchor_callback(
      env,
      holder,
      registry.ondequeue_id,
      handler.raw(),
    )?);
    Ok(())
  }

  /// The codec's `ondequeue` getter
  pub(crate) fn ondequeue(&self, env: &Env) -> Result<Option<Unknown<'static>>> {
    let handler = self.0.borrow().ondequeue;
    handler.map_or(Ok(None), |handler| upgrade_ref(env, handler))
  }

  /// The codec goes away. Runs in a finalizer, so it touches no JS object.
  pub(crate) fn delete_refs(&mut self, env: sys::napi_env) {
    let mut registry = self.0.take();
    let listeners = registry.listeners.values().flatten();
    let refs = listeners.flat_map(|listener| {
      let signal = listener.signal.map(|(_, signal)| signal);
      [Some(listener.callback), signal].into_iter().flatten()
    });
    for value in refs.chain(registry.ondequeue) {
      unsafe { sys::napi_delete_reference(env, value as sys::napi_ref) };
    }
    registry.holder.clear(env);
  }
}

impl EventListenerEntry {
  /// Runs no JS.
  fn signal(&self, env: &Env) -> Option<Object<'static>> {
    let signal = upgrade_ref(env, self.signal?.1).ok()??;
    Some(Object::from_raw(env.raw(), signal.raw()))
  }
}

/// Whether an AbortSignal is aborted. That can run page code, as the signal can be a Proxy.
fn is_aborted(signal: &Object) -> Result<bool> {
  boolean(signal.get_named_property("aborted")?)
}

/// Runs no JS.
impl Registry {
  fn new_id(&mut self) -> u64 {
    self.next_listener_id += 1;
    self.next_listener_id
  }

  fn position(
    &self,
    env: &Env,
    event_type: &str,
    callback: Unknown,
    capture: bool,
  ) -> Option<usize> {
    let listeners = self.listeners.get(event_type)?;
    listeners.iter().position(|listener| {
      listener.capture == capture
        && upgrade_ref(env, listener.callback)
          .ok()
          .flatten()
          .is_some_and(|registered| env.strict_equals(registered, callback).unwrap_or(false))
    })
  }

  fn remove(&mut self, env: &Env, event_type: &str, index: usize) {
    let holder = self.holder.get(env);
    let Some(listeners) = self.listeners.get_mut(event_type) else {
      return;
    };
    let removed = listeners.remove(index);
    if listeners.is_empty() {
      self.listeners.remove(event_type);
    }
    release_callback(env, holder, removed.id, removed.callback);
    if let Some((id, signal)) = removed.signal {
      release_callback(env, holder, id, signal);
    }
  }

  fn remove_id(&mut self, env: &Env, event_type: &str, id: u64) {
    let listeners = self.listeners.get(event_type);
    let index = listeners.and_then(|all| all.iter().position(|listener| listener.id == id));
    if let Some(index) = index {
      self.remove(env, event_type, index);
    }
  }

  /// Remove what a snapshot item stands for.
  fn forget(&mut self, env: &Env, event_type: &str, item: &DispatchItem) {
    if !item.is_ondequeue {
      self.remove_id(env, event_type, item.id);
    } else if let Some(handler) = self.ondequeue.take() {
      release_callback(env, self.holder.get(env), item.id, handler);
    }
  }

  /// The signal of a snapshot item that is not removed
  fn signal(&self, env: &Env, event_type: &str, item: &DispatchItem) -> Option<Object<'static>> {
    let mut listeners = self.listeners.get(event_type)?.iter();
    listeners
      .find(|listener| listener.id == item.id)?
      .signal(env)
  }

  /// The callback of a snapshot item, unless it was removed since. For the ondequeue slot this is
  /// the current handler: an earlier listener may have replaced it in place.
  fn current(&self, event_type: &str, item: &DispatchItem) -> Option<usize> {
    if item.is_ondequeue {
      return self.ondequeue.filter(|_| self.ondequeue_id == item.id);
    }
    let listeners = self.listeners.get(event_type)?;
    let listener = listeners.iter().find(|listener| listener.id == item.id)?;
    Some(listener.callback)
  }
}

/// A listener at the start of a dispatch
struct DispatchItem {
  id: u64,
  once: bool,
  /// True for the ondequeue handler pseudo-entry
  is_ondequeue: bool,
}

/// Dispatch one Event, `dispatched` or a new one, to ondequeue (for "dequeue" events) and all
/// registered listeners for its type. Runs on the JS thread.
///
/// A single Event is created per dispatch so every listener observes the same
/// identity; `target`/`currentTarget` are set to the codec object and `this`
/// inside each listener is the codec (DOM dispatch semantics). Listeners
/// added during dispatch do not run in this dispatch; listeners removed
/// before their turn are skipped; `once` listeners are removed before
/// invocation so a re-entrant dispatchEvent cannot observe them again.
pub(crate) fn dispatch(
  env: &Env,
  listeners: &EventListeners,
  codec_obj: Option<Object>,
  dispatched: &DispatchedEvent,
) {
  let event_type = dispatched.event_type.as_str();
  let snapshot = {
    let registry = listeners.0.borrow();
    let entries = registry.listeners.get(event_type).into_iter().flatten();
    let mut snapshot: Vec<DispatchItem> = entries
      .map(|entry| DispatchItem {
        id: entry.id,
        once: entry.once,
        is_ondequeue: false,
      })
      .collect();
    // The ondequeue handler only applies to "dequeue" events; it participates
    // in registration order with ordinary listeners.
    if event_type == DEQUEUE && registry.ondequeue.is_some() {
      snapshot.push(DispatchItem {
        id: registry.ondequeue_id,
        once: false,
        is_ondequeue: true,
      });
    }
    snapshot.sort_by_key(|i| i.id);
    snapshot
  };

  if snapshot.is_empty() {
    return;
  }

  // One Event per dispatch. The event is never dispatched through a real
  // EventTarget, so target/currentTarget/eventPhase are exposed as own
  // getters that report codec state while dispatching and forward to the
  // native prototype getters otherwise — transparent if a listener retains
  // the event and re-dispatches it through a real EventTarget.
  let event = match dispatched.event {
    Some(event) => Ok(event),
    None => new_event(env, event_type).and_then(|event| unsafe { event.cast::<Object>() }),
  };
  let Ok(mut event_obj) = event else {
    return;
  };
  let in_dispatch = Arc::new(AtomicBool::new(true));
  // The event→codec edge is a plain JS value under a global-registry Symbol
  // key — DOM keeps event.target alive after dispatch, and a GC-traceable JS
  // edge (unlike an opaque napi_ref) lets the whole codec/listener/event
  // cycle be collected once unreachable.
  if let Some(ref codec) = codec_obj {
    let _ = target_symbol(env).and_then(|key| define_value(env, event_obj.raw(), key, codec.raw()));
  }

  // The getters are real functions installed via Object.defineProperty —
  // with_getter_closure ties the Rust closure's lifetime to the EVENT (its
  // finalizer lives on the target object), so an accessor extracted via
  // getOwnPropertyDescriptor would call freed memory after the event is
  // collected. create_function_from_closure anchors the closure on the
  // function itself, which keeps extracted accessors safe.
  for name in ["target", "currentTarget"] {
    let flag = in_dispatch.clone();
    let Ok(getter_fn) = env.create_function_from_closure::<(), Unknown, _>(
      name,
      move |ctx: FunctionCallContext| -> Result<Unknown> {
        let this = ctx.this::<Object>()?;
        let ours = sym_prop(ctx.env, this.raw()).ok();
        if flag.load(Ordering::SeqCst) {
          return match ours {
            Some(v) if !is_nullish(ctx.env.raw(), v.raw()) => Ok(as_static(v)),
            _ => null_unknown(ctx.env),
          };
        }
        let native = forward_event_getter(ctx.env, this, name).ok();
        if let Some(v) = native
          && !is_nullish(ctx.env.raw(), v.raw())
        {
          return Ok(as_static(v));
        }
        // Native slot empty (never natively dispatched or dispatch finished):
        // target still resolves to the codec (event.target persists after
        // dispatch); currentTarget correctly stays null.
        if name == "target"
          && let Some(v) = ours
          && !is_nullish(ctx.env.raw(), v.raw())
        {
          return Ok(as_static(v));
        }
        match native {
          Some(v) => Ok(as_static(v)),
          None => null_unknown(ctx.env),
        }
      },
    ) else {
      continue;
    };
    let _ = define_getter(env, event_obj.raw(), name, getter_fn.raw());
  }

  {
    let flag = in_dispatch.clone();
    if let Ok(phase_fn) = env.create_function_from_closure::<(), u32, _>(
      "eventPhase",
      move |ctx: FunctionCallContext| -> Result<u32> {
        if flag.load(Ordering::SeqCst) {
          return Ok(2); // Event.AT_TARGET
        }
        let this = ctx.this::<Object>()?;
        forward_event_getter(ctx.env, this, "eventPhase")
          .and_then(|v| unsafe { u32::from_napi_value(ctx.env.raw(), v.raw()) })
          .or(Ok(0))
      },
    ) {
      let _ = define_getter(env, event_obj.raw(), "eventPhase", phase_fn.raw());
    }
  }

  // DOM: honor stopImmediatePropagation. During our dispatch the wrapper only
  // flips a flag this loop observes — deliberately NOT forwarding to the
  // native method, which would set the event's internal stop flag and poison
  // a later native dispatchEvent. After dispatch (the wrapper may be
  // extracted and retained), calls forward to the native method so the real
  // stop flag is set — matching DOM for an event dispatched natively later.
  let stop_immediate = Arc::new(AtomicBool::new(false));
  let define_method = |name: &str, method| {
    let name = env.create_string(name);
    let _ = name.and_then(|name| define_value(env, event_obj.raw(), name.raw(), method));
  };
  {
    let flag = stop_immediate.clone();
    let dispatching = in_dispatch.clone();
    if let Ok(wrapper) = env.create_function_from_closure::<(), Unknown, _>(
      "stopImmediatePropagation",
      move |ctx: FunctionCallContext| -> Result<Unknown> {
        if dispatching.load(Ordering::SeqCst) {
          flag.store(true, Ordering::SeqCst);
          let mut raw = ptr::null_mut();
          check_status!(unsafe { sys::napi_get_undefined(ctx.env.raw(), &mut raw) })?;
          return unsafe { Unknown::from_napi_value(ctx.env.raw(), raw) };
        }
        let this = ctx.this::<Unknown>()?;
        call_event_proto_method(ctx.env, this.raw(), "stopImmediatePropagation")
      },
    ) {
      define_method("stopImmediatePropagation", wrapper.raw());
    }
  }

  // DOM: composedPath returns [codec] during dispatch. Outside our dispatch
  // the captured raw codec handle may be stale (its handle scope has ended),
  // so the wrapper forwards to the native prototype method instead — which
  // returns [] for a non-dispatching event and the real path during a native
  // re-dispatch. This stays safe even if the wrapper is extracted and called
  // after the event property is deleted.
  if let Some(ref codec) = codec_obj {
    let codec_raw = codec.raw() as usize;
    let dispatching = in_dispatch.clone();
    if let Ok(wrapper) = env.create_function_from_closure::<(), Unknown, _>(
      "composedPath",
      move |ctx: FunctionCallContext| -> Result<Unknown> {
        if !dispatching.load(Ordering::SeqCst) {
          let this = ctx.this::<Unknown>()?;
          return call_event_proto_method(ctx.env, this.raw(), "composedPath");
        }
        let mut path = ctx.env.create_array(1)?;
        let codec =
          unsafe { Object::from_napi_value(ctx.env.raw(), codec_raw as sys::napi_value) }?;
        path.set_element(0, codec)?;
        unsafe { Unknown::from_napi_value(ctx.env.raw(), path.raw()) }
      },
    ) {
      define_method("composedPath", wrapper.raw());
    }
  }

  let mut thrown: Vec<sys::napi_value> = Vec::new();
  for item in &snapshot {
    // DOM: aborting a signal removes its listeners.
    let signal = listeners.0.borrow().signal(env, event_type, item);
    match signal.as_ref().map(is_aborted) {
      Some(Ok(true)) => {
        listeners.0.borrow_mut().forget(env, event_type, item);
        continue;
      }
      // Page code has replaced its getter.
      Some(Err(error)) => thrown.push(thrown_value(env, error)),
      Some(Ok(false)) | None => {}
    }
    // DOM: skip listeners removed between snapshot and invocation.
    let Some(callback) = listeners.0.borrow().current(event_type, item) else {
      continue;
    };
    // Upgrade BEFORE the once-removal below deletes the ref handle — the
    // upgraded local handle stays valid until this handle scope ends, while
    // the deleted ref would be unusable.
    let func = upgrade_ref(env, callback).ok().flatten();
    // DOM spec: remove "once" listeners before invoking so a re-entrant
    // dispatchEvent inside the listener cannot observe it again. A weak ref is
    // empty only if code that ran before this module loaded intercepted the
    // anchor store (see [`AnchorStore`]): drop that dead entry as well.
    if item.once || func.is_none() {
      listeners.0.borrow_mut().forget(env, event_type, item);
    }
    if let Some(func) = func {
      // A throwing listener leaves a pending exception on the env that
      // would poison every subsequent napi call. DOM reports listener
      // exceptions and continues dispatch, so clear it now and report each
      // one after dispatch completes.
      if let Err(error) = call_listener(env, func, item.is_ondequeue, codec_obj, event_obj) {
        thrown.push(thrown_value(env, error));
      }
    }
    if stop_immediate.load(Ordering::SeqCst) {
      break;
    }
  }

  // Dispatch complete: the getters now forward to the native prototype
  // getters, so currentTarget/eventPhase read null/NONE automatically while
  // target keeps resolving to the codec.
  in_dispatch.store(false, Ordering::SeqCst);

  // Remove the dispatch-time method wrappers so listeners retaining the event
  // fall back to the prototype methods — the wrappers' captured raw napi_values
  // are only valid within this dispatcher's handle scope.
  let _ = event_obj.delete_named_property("stopImmediatePropagation");
  let _ = event_obj.delete_named_property("composedPath");

  // DOM: every listener exception is reported (not propagated from
  // dispatchEvent). Schedule a rethrow on the microtask queue so each
  // surfaces as an uncaught error while the caller still sees a normal return.
  for exc in thrown {
    report_exception(env, exc);
  }
}

/// Call a listener: a function with the codec as `this` (undefined if it is gone), or the
/// handleEvent() of an object, which an event handler does not have.
fn call_listener(
  env: &Env,
  listener: Unknown,
  is_event_handler: bool,
  codec: Option<Object>,
  event: Object,
) -> Result<()> {
  let mut this = ptr::null_mut();
  check_status!(unsafe { sys::napi_get_undefined(env.raw(), &mut this) })?;
  if let Some(codec) = codec {
    this = codec.raw();
  }
  let mut function = listener;
  if listener.get_type()? != ValueType::Function {
    if is_event_handler {
      return Ok(());
    }
    this = listener.raw();
    function = Object::from_raw(env.raw(), this).get_named_property("handleEvent")?;
    if function.get_type()? != ValueType::Function {
      let message = "The provided value has no handleEvent() to call.";
      return Err(throw_as_native_error(env, type_error(message)));
    }
  }
  let mut result = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_call_function(
      env.raw(),
      this,
      function.raw(),
      1,
      [event.raw()].as_ptr(),
      &mut result,
    )
  })
}

/// Report one listener exception as an uncaught error via the microtask queue, with a native
/// backstop when the page scheduler does not run it. Falls back to reporting inline without
/// leaving a pending exception.
pub(crate) fn report_exception(env: &Env, exc: sys::napi_value) {
  let mut exc_ref = ptr::null_mut();
  let env_raw = env.raw();
  // A page-provided queueMicrotask can invoke the reporter synchronously, retain it, or invoke it
  // more than once. The first reporter invocation, native backstop or fallback cleanup claims
  // exc_ref; later reporters and backstops are no-ops, and fallback must not repeat that deletion.
  let consumed = Arc::new(AtomicBool::new(false));
  let reporter_consumed = consumed.clone();
  let reported =
    unsafe { sys::napi_create_reference(env_raw, exc, 1, &mut exc_ref) == sys::Status::napi_ok }
      && env
        .create_function_from_closure::<(), (), _>("reportListenerException", move |_| {
          if reporter_consumed.swap(true, Ordering::AcqRel) {
            return Ok(());
          }
          unsafe {
            let mut v = ptr::null_mut();
            sys::napi_get_reference_value(env_raw, exc_ref, &mut v);
            sys::napi_delete_reference(env_raw, exc_ref);
            if !v.is_null() {
              sys::napi_throw(env_raw, v);
            }
          }
          Ok(())
        })
        .and_then(|reporter| {
          let global = env.get_global()?;
          let qm =
            global.get_named_property::<Function<Function<(), ()>, Unknown>>("queueMicrotask")?;
          qm.call(reporter).map(|_| ())
        })
        .is_ok();
  let backstop_consumed = consumed.clone();
  let backstop_scheduled = reported
    && !exc_ref.is_null()
    && after_task_with_napi(
      env,
      Box::new(move || {
        // queueMicrotask returned normally but need not have queued its argument. Report from the
        // native task queue unless the page's reporter claimed the exception in a microtask first.
        if backstop_consumed.swap(true, Ordering::AcqRel) {
          return;
        }
        unsafe {
          let mut value = ptr::null_mut();
          sys::napi_get_reference_value(env_raw, exc_ref, &mut value);
          sys::napi_delete_reference(env_raw, exc_ref);
          if !value.is_null() {
            sys::napi_fatal_exception(env_raw, value);
          }
        }
      }),
    );
  if !reported || !backstop_scheduled {
    // Claim and release the reference before reporting either exception: napi_fatal_exception can
    // synchronously run a page's uncaught-exception handler, which can invoke a retained reporter.
    if !consumed.swap(true, Ordering::AcqRel) && !exc_ref.is_null() {
      unsafe { sys::napi_delete_reference(env_raw, exc_ref) };
    }
    // A failed queueMicrotask lookup or call can leave its own exception
    // pending. Clear and report it before the callback exception so both are
    // surfaced without poisoning the error gate.
    if let Ok(Some(scheduling_exception)) = take_pending_exception(env)
      && scheduling_exception.raw() != exc
    {
      unsafe { sys::napi_fatal_exception(env_raw, scheduling_exception.raw()) };
    }
    unsafe { sys::napi_fatal_exception(env_raw, exc) };
  }
}

/// Relax a JS value's scope lifetime to 'static. Only used for values that are
/// converted back to a raw napi_value within the same synchronous napi call.
fn as_static(v: Unknown) -> Unknown<'static> {
  unsafe { std::mem::transmute(v) }
}

fn null_unknown(env: &Env) -> Result<Unknown<'static>> {
  let raw = unsafe { Null::to_napi_value(env.raw(), Null) }?;
  Ok(as_static(unsafe {
    Unknown::from_napi_value(env.raw(), raw)
  }?))
}

/// Symbol.for() key for the JS-visible event → codec edge. A global-registry
/// symbol needs no captured handle — getters fetch it fresh per call.
const TARGET_SYM_DESC: &str = "webcodecs.codecTarget";

/// `Symbol.for(TARGET_SYM_DESC)` via raw N-API (Symbol is a function value, so typed
/// property reads reject it).
fn target_symbol(env: &Env) -> Result<sys::napi_value> {
  let env_raw = env.raw();
  unsafe {
    let global = env.get_global()?.raw();
    let sym_ctor = get_named_raw(env_raw, global, "Symbol")?;
    let sym_for = get_named_raw(env_raw, sym_ctor, "for")?;
    let key = env.create_string(TARGET_SYM_DESC)?.raw();
    let mut sym = ptr::null_mut();
    check_status!(sys::napi_call_function(
      env_raw,
      sym_ctor,
      sym_for,
      1,
      [key].as_ptr(),
      &mut sym,
    ))?;
    Ok(sym)
  }
}

/// `this[Symbol.for(TARGET_SYM_DESC)]` — the event's dispatch target, stored
/// as a plain JS value so the edge is visible to the garbage collector.
fn sym_prop(env: &Env, this: sys::napi_value) -> Result<Unknown<'static>> {
  let env_raw = env.raw();
  let sym = target_symbol(env)?;
  let mut v = ptr::null_mut();
  check_status!(unsafe { sys::napi_get_property(env_raw, this, sym, &mut v) })?;
  Ok(as_static(unsafe { Unknown::from_napi_value(env_raw, v)? }))
}

/// Upgrade a weak napi_ref to a value; `None` if it has been emptied by GC.
pub(crate) fn upgrade_ref(env: &Env, refr: usize) -> Result<Option<Unknown<'static>>> {
  let mut v = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_get_reference_value(env.raw(), refr as sys::napi_ref, &mut v)
  })?;
  if v.is_null() {
    return Ok(None);
  }
  Ok(Some(as_static(unsafe {
    Unknown::from_napi_value(env.raw(), v)?
  })))
}

/// Keep `fn_raw` alive through `holder` (see [`AnchorStore`]) and return a
/// weak napi_ref for invoking it. Without a holder (no store), falls back to a
/// strong ref so the callback stays callable, trading collectability for
/// correctness on that path. JS thread; runs no JS.
pub(crate) fn anchor_callback(
  env: &Env,
  holder: Option<sys::napi_value>,
  id: u64,
  fn_raw: sys::napi_value,
) -> Result<usize> {
  if let Some(holder) = holder {
    define_value(env, holder, anchor_key(env, id)?, fn_raw)?;
  }
  let mut r = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_create_reference(env.raw(), fn_raw, u32::from(holder.is_none()), &mut r)
  })?;
  Ok(r as usize)
}

/// Release one registered callback: delete its napi_ref handle and drop its
/// entry from the owner's holder. JS thread; runs no JS.
pub(crate) fn release_callback(env: &Env, holder: Option<sys::napi_value>, id: u64, refr: usize) {
  unsafe { sys::napi_delete_reference(env.raw(), refr as sys::napi_ref) };
  // A missing entry only keeps the callback alive until the owner is collected.
  if let Some(holder) = holder
    && let Ok(key) = anchor_key(env, id)
  {
    let mut deleted = false;
    unsafe { sys::napi_delete_property(env.raw(), holder, key, &mut deleted) };
  }
}

fn anchor_key(env: &Env, id: u64) -> Result<sys::napi_value> {
  Ok(env.create_string(id.to_string())?.raw())
}

/// Per-env store that keeps registered callbacks (codec event listeners,
/// VideoFrame close observers and the output and error callbacks of codecs)
/// alive through a GC-traceable edge from their owner object, with nothing
/// visible on that object.
///
/// It is a `WeakMap<owner, holder>`, where each holder is a plain object with
/// one own property per callback. The output and error callbacks have a map of
/// their own, because a codec links their holder when it is made and the one of
/// its listeners when it gets the first. A WeakMap entry keeps its value alive only
/// while its key is alive, so a callback that captures its owner is collected
/// with it, and the native side only keeps weak refs to the callbacks.
///
/// The WeakMap and the intrinsic `WeakMap.prototype.set` are captured when the
/// module loads in each env (main thread or worker_thread; each load of the
/// module gets its own env) and kept by native refs, so user code cannot reach
/// the store afterwards: patching the `WeakMap` global or its prototype later
/// changes nothing. Each owner keeps a weak ref to its holder ([`HolderRef`]),
/// so the store is only called once per owner, to link a new holder. Holders
/// are only touched with define/delete own-property operations on an ordinary
/// object, which run no user code. Frozen, sealed and non-extensible owners
/// work, since nothing is added to the owner itself.
///
/// Limit: code that replaces `WeakMap` or its prototype methods before this
/// module loads is handed the store. It can drop entries, which loses events
/// (a dropped callback is collected and then skipped). It runs while no lock
/// is held, so it may call back into the module. Memory safety holds:
/// callbacks are only invoked through weak refs that read as empty once
/// collected. If the store cannot be created at load (no usable `WeakMap`),
/// callbacks fall back to strong refs: no missed events, but a callback that
/// captures its owner is not collected.
#[derive(Clone, Copy)]
struct AnchorStore {
  map: sys::napi_ref,
  codec_callbacks: sys::napi_ref,
  set: sys::napi_ref,
}

thread_local! {
  /// Anchor stores of the envs on this thread (the main thread or a
  /// worker_thread, possibly with the module loaded more than once), by env
  /// pointer. An env cleanup hook removes the entry before its env goes away,
  /// so a reused pointer never finds a stale store.
  static ANCHOR_STORES: RefCell<HashMap<usize, AnchorStore>> = RefCell::new(HashMap::new());
}

/// Create this env's anchor store. Called from the module load hook
/// (`module_load::on_module_load`; napi-rs keeps one such hook per crate),
/// before any user code can call into the module.
///
/// Never fails, so it cannot stop the other load-time work: without a store,
/// callbacks fall back to strong refs. (Unit-test builds do not run the hook.)
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn install_callback_anchor_store(env: &Env) {
  let key = env.raw() as usize;
  let Ok(store) = create_anchor_store(env) else {
    // No usable WeakMap. Clear whatever the attempt threw.
    let _ = take_pending_exception(env);
    return;
  };
  // The env frees its own refs on teardown; the hook only forgets the
  // handles, so a later env at the same address never finds them.
  let forget = env.add_env_cleanup_hook(key, |key| {
    let _ = ANCHOR_STORES.try_with(|stores| stores.borrow_mut().remove(&key));
  });
  if forget.is_err() {
    for r in [store.map, store.codec_callbacks, store.set] {
      unsafe { sys::napi_delete_reference(env.raw(), r) };
    }
    return;
  }
  ANCHOR_STORES.with(|stores| stores.borrow_mut().insert(key, store));
}

#[cfg_attr(test, allow(dead_code))]
fn create_anchor_store(env: &Env) -> Result<AnchorStore> {
  let env_raw = env.raw();
  unsafe {
    let global = env.get_global()?.raw();
    let ctor = get_named_raw(env_raw, global, "WeakMap")?;
    let proto = get_named_raw(env_raw, ctor, "prototype")?;
    let set = get_named_raw(env_raw, proto, "set")?;
    for f in [ctor, set] {
      let mut t = sys::ValueType::napi_undefined;
      check_status!(sys::napi_typeof(env_raw, f, &mut t))?;
      if t != sys::ValueType::napi_function {
        return Err(Error::new(Status::FunctionExpected, "WeakMap is unusable"));
      }
    }
    let mut values = [ptr::null_mut(), ptr::null_mut(), set];
    for map in &mut values[..2] {
      check_status!(sys::napi_new_instance(env_raw, ctor, 0, ptr::null(), map))?;
    }
    let mut refs = [ptr::null_mut(); 3];
    for (slot, value) in refs.iter_mut().zip(values) {
      check_status!(sys::napi_create_reference(env_raw, value, 1, slot))?;
    }
    let [map, codec_callbacks, set] = refs;
    Ok(AnchorStore {
      map,
      codec_callbacks,
      set,
    })
  }
}

/// The map `which` picks from this env's anchor store and the `set` function,
/// fetched in the caller's handle scope. None when the module runs without a
/// store.
fn anchor_store(
  env: &Env,
  which: fn(&AnchorStore) -> sys::napi_ref,
) -> Option<[sys::napi_value; 2]> {
  let store = ANCHOR_STORES
    .try_with(|stores| stores.borrow().get(&(env.raw() as usize)).copied())
    .ok()
    .flatten()?;
  let refs = [which(&store), store.set];
  let mut values = [ptr::null_mut(); 2];
  for (value, r) in values.iter_mut().zip(refs) {
    let status = unsafe { sys::napi_get_reference_value(env.raw(), r, value) };
    if status != sys::Status::napi_ok || value.is_null() {
      return None;
    }
  }
  Some(values)
}

/// An owner's weak napi_ref to its holder (see [`AnchorStore`]), so finding
/// the holder runs no JS. JS thread only; the owner deletes the ref with
/// [`Self::clear`] when it goes away.
#[derive(Default)]
pub(crate) struct HolderRef(Option<usize>);

/// A holder to anchor callbacks in; `link` is set when the holder is new and
/// still has to be linked from its owner with [`link_holder`].
pub(crate) struct Anchor {
  pub(crate) holder: sys::napi_value,
  link: Option<[sys::napi_value; 2]>,
}

impl HolderRef {
  /// The holder, while it is alive. Runs no JS.
  pub(crate) fn get(&self, env: &Env) -> Option<sys::napi_value> {
    let r = self.0?;
    let mut value = ptr::null_mut();
    let status =
      unsafe { sys::napi_get_reference_value(env.raw(), r as sys::napi_ref, &mut value) };
    (status == sys::Status::napi_ok && !value.is_null()).then_some(value)
  }

  /// The holder to anchor in, made and recorded first if there is none. Runs
  /// no JS. None when the module runs without a store.
  pub(crate) fn prepare(&mut self, env: &Env) -> Result<Option<Anchor>> {
    self.prepare_in(env, |store| store.map)
  }

  /// [`Self::prepare`] for the output and error callbacks of a codec.
  pub(crate) fn prepare_codec_callbacks(&mut self, env: &Env) -> Result<Option<Anchor>> {
    self.prepare_in(env, |store| store.codec_callbacks)
  }

  fn prepare_in(
    &mut self,
    env: &Env,
    map: fn(&AnchorStore) -> sys::napi_ref,
  ) -> Result<Option<Anchor>> {
    let Some(store) = anchor_store(env, map) else {
      return Ok(None);
    };
    if let Some(holder) = self.get(env) {
      return Ok(Some(Anchor { holder, link: None }));
    }
    // The previous holder, if any, was collected (or never linked).
    self.clear(env.raw());
    let mut holder = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_object(env.raw(), &mut holder) })?;
    let mut r = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_reference(env.raw(), holder, 0, &mut r) })?;
    self.0 = Some(r as usize);
    Ok(Some(Anchor {
      holder,
      link: Some(store),
    }))
  }

  /// Delete the ref (JS thread).
  pub(crate) fn clear(&mut self, env: sys::napi_env) {
    if let Some(r) = self.0.take() {
      unsafe { sys::napi_delete_reference(env, r as sys::napi_ref) };
    }
  }
}

/// Link a new holder from its owner in the store. Calls the captured
/// `WeakMap.prototype.set`, which is user JS if `WeakMap` was replaced before
/// the module loaded, so the caller holds no lock: that JS may call back into
/// the module. No-op for a holder that is already linked.
pub(crate) fn link_holder(env: &Env, owner: sys::napi_value, anchor: &Anchor) -> Result<()> {
  let Some([map, set]) = anchor.link else {
    return Ok(());
  };
  let mut out = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_call_function(
      env.raw(),
      map,
      set,
      2,
      [owner, anchor.holder].as_ptr(),
      &mut out,
    )
  })
}

/// Defines (not sets) an own property of `object` that is not enumerable. On an ordinary object this
/// runs no JS, and nothing on Object.prototype can observe the value.
fn define_value(
  env: &Env,
  object: sys::napi_value,
  key: sys::napi_value,
  value: sys::napi_value,
) -> Result<()> {
  let property = sys::napi_property_descriptor {
    utf8name: ptr::null(),
    name: key,
    method: None,
    getter: None,
    setter: None,
    value,
    attributes: sys::PropertyAttributes::writable | sys::PropertyAttributes::configurable,
    data: ptr::null_mut(),
  };
  check_status!(unsafe { sys::napi_define_properties(env.raw(), object, 1, &property) })
}

fn is_nullish(env: sys::napi_env, v: sys::napi_value) -> bool {
  let mut t = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, v, &mut t) };
  matches!(
    t,
    sys::ValueType::napi_undefined | sys::ValueType::napi_null
  )
}

/// Invoke `Event.prototype`'s native getter for `name` on `this`. Values are
/// fetched fresh in the caller's handle scope, so this is safe to call at any
/// time — including from retained events long after our dispatch returned.
fn forward_event_getter<'a>(env: &'a Env, this: Object<'a>, name: &str) -> Result<Unknown<'a>> {
  let env_raw = env.raw();
  unsafe {
    let global = env.get_global()?.raw();
    let object_ctor = get_named_raw(env_raw, global, "Object")?;
    let gopd = get_named_raw(env_raw, object_ctor, "getOwnPropertyDescriptor")?;
    let event_ctor = get_named_raw(env_raw, global, "Event")?;
    let proto = get_named_raw(env_raw, event_ctor, "prototype")?;
    let name_v = env.create_string(name)?.raw();
    let mut desc = ptr::null_mut();
    check_status!(sys::napi_call_function(
      env_raw,
      object_ctor,
      gopd,
      2,
      [proto, name_v].as_ptr(),
      &mut desc,
    ))?;
    if is_nullish(env_raw, desc) {
      return Err(Error::from_reason("no such Event getter"));
    }
    let getter = get_named_raw(env_raw, desc, "get")?;
    let mut out = ptr::null_mut();
    check_status!(sys::napi_call_function(
      env_raw,
      this.raw(),
      getter,
      0,
      ptr::null(),
      &mut out,
    ))?;
    Unknown::from_napi_value(env_raw, out)
  }
}

/// Invoke the native `Event.prototype.<name>` method on `this` via raw
/// N-API — the Event constructor is a function, so typed
/// `get_named_property::<Object>` reads reject it. Safe at any time; fetches
/// everything fresh in the caller's handle scope.
fn call_event_proto_method(
  env: &Env,
  this: sys::napi_value,
  name: &str,
) -> Result<Unknown<'static>> {
  let env_raw = env.raw();
  unsafe {
    let global = env.get_global()?.raw();
    let event_ctor = get_named_raw(env_raw, global, "Event")?;
    let proto = get_named_raw(env_raw, event_ctor, "prototype")?;
    let method = get_named_raw(env_raw, proto, name)?;
    let mut out = ptr::null_mut();
    check_status!(sys::napi_call_function(
      env_raw,
      this,
      method,
      0,
      ptr::null(),
      &mut out,
    ))?;
    Ok(as_static(Unknown::from_napi_value(env_raw, out)?))
  }
}

/// Install `getter_fn` as an own getter `name` on `obj` via
/// `Object.defineProperty(obj, name, { get, configurable, enumerable })` —
/// raw N-API because the Object constructor is a function value.
fn define_getter(
  env: &Env,
  obj: sys::napi_value,
  name: &str,
  getter_fn: sys::napi_value,
) -> Result<()> {
  let env_raw = env.raw();
  unsafe {
    let global = env.get_global()?.raw();
    let object_ctor = get_named_raw(env_raw, global, "Object")?;
    let define_property = get_named_raw(env_raw, object_ctor, "defineProperty")?;
    let mut desc = ptr::null_mut();
    check_status!(sys::napi_create_object(env_raw, &mut desc))?;
    check_status!(sys::napi_set_named_property(
      env_raw,
      desc,
      c"get".as_ptr(),
      getter_fn
    ))?;
    let mut t = ptr::null_mut();
    check_status!(sys::napi_get_boolean(env_raw, true, &mut t))?;
    check_status!(sys::napi_set_named_property(
      env_raw,
      desc,
      c"configurable".as_ptr(),
      t
    ))?;
    check_status!(sys::napi_set_named_property(
      env_raw,
      desc,
      c"enumerable".as_ptr(),
      t
    ))?;
    let name_v = env.create_string(name)?.raw();
    let mut out = ptr::null_mut();
    check_status!(sys::napi_call_function(
      env_raw,
      object_ctor,
      define_property,
      3,
      [obj, name_v, desc].as_ptr(),
      &mut out,
    ))?;
    Ok(())
  }
}

fn get_named_raw(env: sys::napi_env, obj: sys::napi_value, name: &str) -> Result<sys::napi_value> {
  let cname = std::ffi::CString::new(name)?;
  let mut v = ptr::null_mut();
  check_status!(unsafe { sys::napi_get_named_property(env, obj, cname.as_ptr(), &mut v) })?;
  Ok(v)
}
