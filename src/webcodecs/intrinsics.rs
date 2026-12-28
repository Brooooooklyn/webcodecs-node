//! Values of the engine that this package needs later. It looks them up when it loads into an env,
//! so that page code which replaces them afterwards changes nothing, and keeps them until the env
//! ends.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr;

use napi::bindgen_prelude::*;
use napi::{check_status, sys};

use super::error::{env_ends, take_pending_exception};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Intrinsic {
  Uint8Array,
  /// `Uint8Array.prototype.set`
  TypedArraySet,
  /// `Symbol.iterator`
  IteratorSymbol,
  /// The getter `ArrayBuffer.prototype.resizable`
  Resizable,
  /// The getter `SharedArrayBuffer.prototype.growable`
  Growable,
  /// `WeakMap.prototype.set`
  WeakMapSet,
  /// The `WeakMap` for listeners and observers, see `event_target::anchor_store`
  ListenerAnchors,
  /// The one for the output and error callbacks of codecs and demuxers
  CallbackAnchors,
  /// Of `node:async_hooks`
  AsyncResource,
  /// `AsyncResource.prototype.runInAsyncScope`
  RunInAsyncScope,
  /// `globalThis.structuredClone`
  StructuredClone,
}

thread_local! {
  /// With the env, because a thread can have several: each load of the module has its own.
  static KEPT: RefCell<HashMap<(usize, Intrinsic), sys::napi_ref>> = RefCell::default();
}

/// Lets go of the values of `env` when it ends, and captures `structuredClone` so it resists later
/// patching. Runs when the module loads into `env`, before `keep`.
pub(crate) fn follow_env(env: &Env) -> Result<()> {
  // Before the env goes away, so a later one at the same address does not find them. Node.js does
  // not free references that it did not make itself.
  env.add_env_cleanup_hook(env.raw() as usize, |env| {
    let _ = KEPT.try_with(|kept| {
      let mut kept = kept.borrow_mut();
      for (_, reference) in kept.extract_if(|(owner, _), _| *owner == env) {
        unsafe { sys::napi_delete_reference(env as sys::napi_env, reference) };
      }
    });
  })?;
  if let Err(error) = capture_structured_clone(env) {
    if env_ends(env) {
      return Err(error);
    }
    let _ = take_pending_exception(env);
  }
  Ok(())
}

fn capture_structured_clone(env: &Env) -> Result<()> {
  let raw_env = env.raw();
  let mut global = ptr::null_mut();
  check_status!(unsafe { sys::napi_get_global(raw_env, &mut global) })?;
  let mut clone = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_get_named_property(raw_env, global, c"structuredClone".as_ptr(), &mut clone)
  })?;
  let mut kind = 0;
  check_status!(unsafe { sys::napi_typeof(raw_env, clone, &mut kind) })?;
  if kind == sys::ValueType::napi_function {
    keep(env, Intrinsic::StructuredClone, clone)?;
  }
  Ok(())
}

/// Keeps `value`. JS thread, once for each env
pub(crate) fn keep(env: &Env, intrinsic: Intrinsic, value: sys::napi_value) -> Result<()> {
  let mut reference = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_reference(env.raw(), value, 1, &mut reference) })?;
  let key = (env.raw() as usize, intrinsic);
  KEPT.with_borrow_mut(|kept| kept.insert(key, reference));
  Ok(())
}

/// The value in the caller's handle scope. `None` when there was none at the load. Runs no JS.
pub(crate) fn get(env: sys::napi_env, intrinsic: Intrinsic) -> Option<sys::napi_value> {
  let key = (env as usize, intrinsic);
  let reference = KEPT.try_with(|kept| kept.borrow().get(&key).copied());
  let reference = reference.ok().flatten()?;
  let mut value = ptr::null_mut();
  let status = unsafe { sys::napi_get_reference_value(env, reference, &mut value) };
  (status == sys::Status::napi_ok && !value.is_null()).then_some(value)
}
