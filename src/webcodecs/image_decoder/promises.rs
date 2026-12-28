//! The promises of an ImageDecoder that are settled on the JS thread: `completed` and the decode() calls

use crate::webcodecs::error::{
  DOMExceptionName, abort_error, dom_exception_for_rejection, error_value,
  native_dom_exception_error, native_range_error, take_pending_exception,
};
use napi::bindgen_prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Chrome's message for what a close() rejects. A failure closes with "Aborted by close." (see
/// `StreamEnd`): its two labels look swapped.
pub(super) const ABORTED_BY_CLOSE: &str = "Aborted by failure.";

pub(super) fn native_image_decode_error(env: &Env, error: Error) -> Result<Error> {
  if let Some(message) = error.reason.strip_prefix("RangeError:") {
    return Ok(native_range_error(env, message.trim()));
  }
  if let Some(message) = error.reason.strip_prefix("InvalidStateError:") {
    return native_dom_exception_error(env, DOMExceptionName::InvalidStateError, message.trim());
  }
  if let Some(message) = error.reason.strip_prefix("AbortError:") {
    return native_dom_exception_error(env, DOMExceptionName::AbortError, message.trim());
  }
  if let Some(message) = error.reason.strip_prefix("NotSupportedError:") {
    return native_dom_exception_error(env, DOMExceptionName::NotSupportedError, message.trim());
  }

  native_dom_exception_error(env, DOMExceptionName::EncodingError, &error.reason)
}

thread_local! {
  /// The decode() calls whose promise is not settled yet, by decoder (`ImageDecoder::id`), in
  /// call order, like Chrome's `pending_decodes_`. A decoder has an entry only while it has such
  /// calls.
  static DECODE_CALLS: RefCell<HashMap<u64, Vec<DecodeCall>>> = RefCell::new(HashMap::new());
}

/// A promise that a decoder has once
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Promised {
  /// `completed`
  Completed,
  /// `tracks.ready`
  Ready,
}

struct PendingPromise {
  env: usize,
  deferred: napi::sys::napi_deferred,
}

thread_local! {
  /// Those that are not settled yet, by decoder (`ImageDecoder::id`). For the napi_deferred the same
  /// rule holds as for a `DecodeCall`.
  static PROMISES: RefCell<HashMap<(u64, Promised), PendingPromise>> =
    RefCell::new(HashMap::new());
  /// Envs on this thread that have `cleanup_promises` registered.
  static WATCHED_ENVS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

/// Register `cleanup_promises` once per env so deferreds belonging to a torn-down env are cleared
/// before that `napi_env` is freed.
fn watch_env(env: &Env) -> Result<()> {
  let key = env.raw() as usize;
  WATCHED_ENVS
    .try_with(|envs| {
      let mut envs = envs.borrow_mut();
      if envs.contains(&key) {
        return Ok(());
      }
      // SAFETY: on the env's JS thread; the hook's data is the env pointer, used only as the key
      let status = unsafe {
        napi::sys::napi_add_env_cleanup_hook(env.raw(), Some(cleanup_promises), env.raw().cast())
      };
      napi::check_status!(
        status,
        "Failed to register ImageDecoder promise cleanup hook"
      )?;
      envs.insert(key);
      Ok(())
    })
    .unwrap_or(Ok(()))
}

/// Env teardown hook: discard every unsettled `PROMISES` and `DECODE_CALLS` entry owned by `env`
/// before Node frees that `napi_env`.
unsafe extern "C" fn cleanup_promises(env: *mut std::ffi::c_void) {
  let key = env as usize;
  let _ = WATCHED_ENVS.try_with(|envs| {
    let mut envs = envs.borrow_mut();
    envs.remove(&key);
    envs.shrink_to_fit();
  });
  let _ = PROMISES.try_with(|all| {
    let mut all = all.borrow_mut();
    all.retain(|_, pending| pending.env != key);
    all.shrink_to_fit();
  });
  let _ = DECODE_CALLS.try_with(|calls| {
    let mut calls = calls.borrow_mut();
    calls.retain(|_, pending| {
      pending.retain(|call| call.env != key);
      !pending.is_empty()
    });
    calls.shrink_to_fit();
  });
}

/// On the JS thread: a promise of a decoder. Like Chrome, a rejection of it is never reported as
/// unhandled.
pub(super) fn create_promise(
  env: &Env,
  id: u64,
  promised: Promised,
) -> Result<napi::sys::napi_value> {
  watch_env(env)?;
  let (deferred, promise) = create_call_promise(env)?;
  let _ = PROMISES.try_with(|all| {
    all.borrow_mut().insert(
      (id, promised),
      PendingPromise {
        env: env.raw() as usize,
        deferred,
      },
    )
  });
  PromiseRaw::<()>::new(env.raw(), promise).catch(|_: CallbackContext<Unknown>| Ok(()))?;
  Ok(promise)
}

/// Whether `PROMISES` holds an unsettled promise for `(id, promised)` owned by `env`.
pub(super) fn has_promise_for_env(env: &Env, id: u64, promised: Promised) -> bool {
  let key = env.raw() as usize;
  PROMISES
    .try_with(|all| {
      all
        .borrow()
        .get(&(id, promised))
        .is_some_and(|pending| pending.env == key)
    })
    .unwrap_or(false)
}

/// On the JS thread, when the constructor of a decoder fails: nobody would settle its promises.
pub(super) fn give_up_promises(env: &Env, id: u64) {
  // Node-API settles nothing while an exception is pending.
  let thrown = take_pending_exception(env).ok().flatten();
  for promised in [Promised::Completed, Promised::Ready] {
    settle_promise(env, id, promised, Ok(()));
  }
  if let Some(thrown) = thrown {
    // SAFETY: on the JS thread, with a value of its env
    unsafe { napi::sys::napi_throw(env.raw(), thrown.raw()) };
  }
}

/// On the JS thread: settle a promise of a decoder, unless it is settled or owned by another env.
pub(super) fn settle_promise(
  env: &Env,
  id: u64,
  promised: Promised,
  result: std::result::Result<(), napi::sys::napi_value>,
) {
  let key = env.raw() as usize;
  let deferred = PROMISES
    .try_with(|all| {
      let mut all = all.borrow_mut();
      if all
        .get(&(id, promised))
        .is_none_or(|pending| pending.env != key)
      {
        return None;
      }
      all.remove(&(id, promised)).map(|pending| pending.deferred)
    })
    .ok()
    .flatten();
  if let Some(deferred) = deferred {
    // SAFETY: on the JS thread, with the owning env
    let value = result.and_then(|()| {
      unsafe { ToNapiValue::to_napi_value(env.raw(), ()) }.map_err(|error| error_value(env, error))
    });
    settle_call(env, deferred, value);
  }
}

/// A decode() call whose promise is not settled yet: its ticket (see `DecodeTurn`), owning
/// `napi_env`, and the promise's napi_deferred. Like Chrome, which settles these on the main
/// thread, also inside reset() and close() (ImageDecoderExternal::reset), so a call they reject is
/// rejected before they return; napi-rs settles its own deferreds only in a later callback.
///
/// Safety rule for `deferred`: decode() makes it with `create_call_promise`, on the JS thread,
/// and keeps it only in that thread's `DECODE_CALLS` tagged with its owning `env`. Whoever takes
/// it out of the map checks that `env` matches the current `Env` and settles it at once with
/// `settle_call`, on the same thread and with that owning env: decode()'s work callback
/// (`take_call`), reset() or close() (`take_calls`). So it is settled once, and never used after.
/// The decode work and its callback capture only the decoder's id and the ticket: the callback may
/// be dropped on another thread (at env teardown) and owns nothing of JS. A raw pointer is neither
/// Send nor Sync, so the compiler keeps a DecodeCall on its thread. At env teardown,
/// `cleanup_promises` removes every entry belonging to that env before it is freed.
pub(super) struct DecodeCall {
  pub(super) ticket: u64,
  pub(super) env: usize,
  pub(super) deferred: napi::sys::napi_deferred,
}

/// On the JS thread: a decode() call's promise and its napi_deferred (see `DecodeCall`)
pub(super) fn create_call_promise(
  env: &Env,
) -> Result<(napi::sys::napi_deferred, napi::sys::napi_value)> {
  let mut deferred = std::ptr::null_mut();
  let mut promise = std::ptr::null_mut();
  // SAFETY: on the JS thread, with its env; both out pointers are valid
  napi::check_status!(
    unsafe { napi::sys::napi_create_promise(env.raw(), &mut deferred, &mut promise) },
    "Failed to create the promise of decode()"
  )?;
  Ok((deferred, promise))
}

pub(super) fn push_call(env: &Env, id: u64, ticket: u64, deferred: napi::sys::napi_deferred) {
  if watch_env(env).is_err() {
    return;
  }
  let _ = DECODE_CALLS.try_with(|calls| {
    calls.borrow_mut().entry(id).or_default().push(DecodeCall {
      ticket,
      env: env.raw() as usize,
      deferred,
    })
  });
}

/// Take the promise of a decoder's decode() call out of `DECODE_CALLS`, to settle it now on `env`.
/// None when a reset() or a close() took it first, or when it belongs to another env.
pub(super) fn take_call(env: &Env, id: u64, ticket: u64) -> Option<napi::sys::napi_deferred> {
  let key = env.raw() as usize;
  DECODE_CALLS
    .try_with(|calls| {
      let mut calls = calls.borrow_mut();
      let pending = calls.get_mut(&id)?;
      let pos = pending
        .iter()
        .position(|call| call.ticket == ticket && call.env == key)?;
      let call = pending.remove(pos);
      if pending.is_empty() {
        calls.remove(&id);
      }
      Some(call.deferred)
    })
    .ok()
    .flatten()
}

/// Take the promises of a decoder's decode() calls owned by `env` whose ticket is below `made` out
/// of `DECODE_CALLS`, in call order, to settle them now.
pub(super) fn take_calls(env: &Env, id: u64, made: u64) -> Vec<DecodeCall> {
  let key = env.raw() as usize;
  DECODE_CALLS
    .try_with(|calls| {
      let mut calls = calls.borrow_mut();
      let Some(pending) = calls.get_mut(&id) else {
        return Vec::new();
      };
      // Single linear pass preserving call order for both taken and retained calls
      let mut taken = Vec::new();
      let mut kept = Vec::new();
      for call in pending.drain(..) {
        if call.ticket < made && call.env == key {
          taken.push(call);
        } else {
          kept.push(call);
        }
      }
      *pending = kept;
      if pending.is_empty() {
        calls.remove(&id);
      }
      taken
    })
    .unwrap_or_default()
}

/// Whether a decoder's decode() call owned by `env` is still in `DECODE_CALLS`
pub(super) fn has_call(env: &Env, id: u64, ticket: u64) -> bool {
  let key = env.raw() as usize;
  DECODE_CALLS
    .try_with(|calls| {
      calls.borrow().get(&id).is_some_and(|pending| {
        pending
          .iter()
          .any(|call| call.ticket == ticket && call.env == key)
      })
    })
    .unwrap_or(false)
}

/// On the JS thread: settle a decode() call with `value`, made while the call was still in
/// `DECODE_CALLS`, unless page code that ran while `value` was made settled it first. A rejection
/// is made through the global DOMException, which page code can replace: a decode() made there
/// finds this call still pending, and waits for its turn rather than reject before it, and a
/// reset() or close() made there takes this call and rejects it first.
pub(super) fn settle_listed_call(
  env: &Env,
  id: u64,
  ticket: u64,
  value: std::result::Result<napi::sys::napi_value, napi::sys::napi_value>,
) {
  if let Some(deferred) = take_call(env, id, ticket) {
    settle_call(env, deferred, value);
  }
}

/// Whether a decoder has decode() calls whose promise is not settled yet
pub(super) fn has_calls(id: u64) -> bool {
  DECODE_CALLS
    .try_with(|calls| calls.borrow().contains_key(&id))
    .unwrap_or(false)
}

/// Whether a decoder has decode() calls owned by `env` with ticket below `made`
pub(super) fn has_calls_for_env_raw(env: usize, id: u64, made: u64) -> bool {
  DECODE_CALLS
    .try_with(|calls| {
      calls.borrow().get(&id).is_some_and(|pending| {
        pending
          .iter()
          .any(|call| call.ticket < made && call.env == env)
      })
    })
    .unwrap_or(false)
}

/// On the JS thread: settle a decode() call's promise, taken out of `DECODE_CALLS` (or never put
/// there) just before. Ok resolves with the value, Err rejects with it.
pub(super) fn settle_call(
  env: &Env,
  deferred: napi::sys::napi_deferred,
  value: std::result::Result<napi::sys::napi_value, napi::sys::napi_value>,
) {
  // SAFETY: see `DecodeCall`: `deferred` was made with this env, on this thread, and is not
  // settled yet. Settling it frees it, and nothing holds it any more.
  let status = unsafe {
    match value {
      Ok(value) => napi::sys::napi_resolve_deferred(env.raw(), deferred, value),
      Err(value) => napi::sys::napi_reject_deferred(env.raw(), deferred, value),
    }
  };
  // napi settles nothing while an exception is pending: reject with it rather than leave the
  // promise pending for ever
  if status == napi::sys::Status::napi_pending_exception
    && let Ok(Some(exception)) = take_pending_exception(env)
  {
    // SAFETY: as above; the deferred was not settled
    unsafe { napi::sys::napi_reject_deferred(env.raw(), deferred, exception.raw()) };
  }
}

/// What a decode() call rejects with for `error`: the JS error it names
/// (`native_image_decode_error`), or, when page code broke that (a replaced global DOMException),
/// the exception it left pending
pub(super) fn decode_rejection(env: &Env, error: Error) -> napi::sys::napi_value {
  match native_image_decode_error(env, error) {
    Ok(error) => error_value(env, error),
    Err(error) => match take_pending_exception(env) {
      Ok(Some(exception)) => exception.raw(),
      _ => error_value(env, error),
    },
  }
}

/// The DOMException that `error` names. Page code can run here (a replaced global DOMException).
pub(super) fn rejection_value(env: &Env, error: Error) -> napi::sys::napi_value {
  let plain = Error::from_reason(error.reason.clone());
  dom_exception_for_rejection(env, error)
    .map(|error| error.raw())
    .unwrap_or_else(|_| error_value(env, plain))
}

pub(super) fn abort_value(env: &Env, message: &str) -> napi::sys::napi_value {
  rejection_value(env, abort_error(message))
}

/// On the JS thread, in reset() or close(): reject the decoder's decode() calls made before it
/// (whose ticket is below `made`, `ImageDecoderInner::next_decode` then) and not settled yet, in
/// call order, with one AbortError, like Chrome. Made once the decoder's lock is let go: page code
/// can run while the error is made (a replaced global DOMException) and call the decoder. So the
/// calls are taken only after the error is made: a close() made there rejects them first, with
/// the calls made there, in call order, and leaves none here. A decode() made there that no
/// close() rejects is a call made after this one, and stays.
pub(super) fn reject_calls(env: &Env, id: u64, made: u64, message: &str) {
  if !has_calls_for_env_raw(env.raw() as usize, id, made) {
    return;
  }
  let error = abort_value(env, message);
  for call in take_calls(env, id, made) {
    settle_call(env, call.deferred, Err(error));
  }
}

pub(super) fn clear_pending_exception(env: &Env) {
  let mut exception = std::ptr::null_mut();
  unsafe {
    napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception);
  }
}
