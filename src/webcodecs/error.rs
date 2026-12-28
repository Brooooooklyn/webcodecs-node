//! Errors as JS sees them.
//!
//! Most code returns an [`Error`] whose reason starts with the name of a JS error, for example
//! `"InvalidStateError: VideoFrame is closed"`: [`dom_exception`], [`type_error`] and the like make
//! it. On the JS thread [`throw_as_native_error`] throws the `DOMException` or `TypeError` it names,
//! and [`error_as_dom_exception`] makes the value for an error callback or a promise. The `throw_*`
//! helpers do both steps at once.

use std::any::Any;

use crate::codec::CodecError;
use napi::bindgen_prelude::*;

/// The DOMException names that WebCodecs uses
#[derive(Debug, Clone, Copy)]
#[allow(clippy::enum_variant_names, reason = "the names of the specification")]
pub enum DOMExceptionName {
  /// Encoding or decoding operation failed
  EncodingError,
  /// The input resource cannot be consumed by the encoder.
  OperationError,
  /// Unsupported codec or configuration
  NotSupportedError,
  /// Wrong state (e.g., operating on closed object)
  InvalidStateError,
  /// Invalid data format
  DataError,
  /// Operation was aborted
  AbortError,
  /// The data could not be read
  NotReadableError,
}

impl DOMExceptionName {
  fn as_str(self) -> &'static str {
    match self {
      DOMExceptionName::EncodingError => "EncodingError",
      DOMExceptionName::OperationError => "OperationError",
      DOMExceptionName::NotSupportedError => "NotSupportedError",
      DOMExceptionName::InvalidStateError => "InvalidStateError",
      DOMExceptionName::DataError => "DataError",
      DOMExceptionName::AbortError => "AbortError",
      DOMExceptionName::NotReadableError => "NotReadableError",
    }
  }
}

/// An error without a name, which JS gets as a plain Error
pub fn failed(message: impl Into<String>) -> Error {
  Error::from_reason(message.into())
}

/// What a panic says
pub(crate) fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
  if let Some(message) = payload.downcast_ref::<&str>() {
    (*message).to_string()
  } else if let Some(message) = payload.downcast_ref::<String>() {
    message.clone()
  } else {
    "unknown panic payload".to_string()
  }
}

pub fn codec_error(error: CodecError) -> Error {
  failed(error.to_string())
}

/// An error that names a DOMException
pub fn dom_exception(name: DOMExceptionName, message: &str) -> Error {
  Error::from_reason(format!("{}: {message}", name.as_str()))
}

pub fn not_supported_error(message: &str) -> Error {
  dom_exception(DOMExceptionName::NotSupportedError, message)
}

pub fn invalid_state_error(message: &str) -> Error {
  dom_exception(DOMExceptionName::InvalidStateError, message)
}

pub fn abort_error(message: &str) -> Error {
  dom_exception(DOMExceptionName::AbortError, message)
}

/// An error that names a TypeError
pub fn type_error(message: &str) -> Error {
  Error::from_reason(format!("TypeError: {message}"))
}

/// A DOMException from the global constructor, which page code can have replaced: that code runs here.
fn native_dom_exception(env: &Env, name: &str, message: &str) -> Result<Unknown<'static>> {
  let constructor = env
    .get_global()?
    .get_named_property_unchecked::<Function<FnArgs<(&str, &str)>>>("DOMException")?;
  constructor.new_instance((message, name).into())
}

/// Create a native JavaScript DOMException as a napi Error without throwing it.
///
/// Async completion callbacks must return the error to the promise machinery;
/// throwing inside such a callback leaves a pending exception instead of
/// rejecting the promise on some Node.js versions.
pub fn native_dom_exception_error(
  env: &Env,
  name: DOMExceptionName,
  message: &str,
) -> Result<Error> {
  Ok(Error::from(native_dom_exception(
    env,
    name.as_str(),
    message,
  )?))
}

/// Create a native JavaScript RangeError as a napi Error without throwing it.
pub fn native_range_error(env: &Env, message: &str) -> Error {
  Error::from(napi::JsRangeError::from(Error::from_reason(message)).into_unknown(*env))
}

/// A native JS TypeError. `Env::throw_type_error` and `napi_throw_type_error` take the message as a
/// C string, which fails on a NUL character: a message can quote a string of the user that has one.
pub fn native_type_error<'env>(env: &'env Env, message: &str) -> Result<Unknown<'env>> {
  let message = env.create_string(message)?;
  let mut error = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_create_type_error(env.raw(), std::ptr::null_mut(), message.raw(), &mut error)
  })?;
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), error) })
}

/// Throws a TypeError. The Err it returns stands for the pending exception.
pub fn throw_type_error<T>(env: &Env, message: &str) -> Result<T> {
  let thrown = native_type_error(env, message).and_then(|error| env.throw(error));
  if env_ends(env) {
    return Err(env_ending_error(
      env,
      thrown.err().unwrap_or_else(|| type_error(message)),
    ));
  }
  thrown?;
  Err(type_error(message))
}

/// Throws a DOMException. The Err it returns stands for the pending exception.
pub fn throw_dom_exception<T>(env: &Env, name: DOMExceptionName, message: &str) -> Result<T> {
  let thrown =
    native_dom_exception(env, name.as_str(), message).and_then(|exception| env.throw(exception));
  if env_ends(env) {
    return Err(env_ending_error(
      env,
      thrown.err().unwrap_or_else(|| dom_exception(name, message)),
    ));
  }
  thrown?;
  Err(dom_exception(name, message))
}

pub fn throw_invalid_state_error<T>(env: &Env, message: &str) -> Result<T> {
  throw_dom_exception(env, DOMExceptionName::InvalidStateError, message)
}

pub fn throw_data_error<T>(env: &Env, message: &str) -> Result<T> {
  throw_dom_exception(env, DOMExceptionName::DataError, message)
}

/// Take the pending JS exception, if there is one, so that a promise can reject with it.
pub fn take_pending_exception(env: &Env) -> Result<Option<Unknown<'_>>> {
  let mut pending = false;
  napi::check_status!(unsafe { napi::sys::napi_is_exception_pending(env.raw(), &mut pending) })?;
  if !pending {
    return Ok(None);
  }
  let mut exception = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception)
  })?;
  Ok(Some(unsafe {
    Unknown::from_raw_unchecked(env.raw(), exception)
  }))
}

/// Whether no JS can run in `env` any more, after `worker.terminate()` or `process.exit()`. Not
/// known while an exception is pending: then it says no.
pub(crate) fn env_ends(env: &Env) -> bool {
  let mut pending = false;
  let mut equal = false;
  let value = undefined(env);
  unsafe {
    napi::sys::napi_is_exception_pending(env.raw(), &mut pending);
    // Refused like every call that could run JS, which this one never does
    !pending
      && napi::sys::napi_strict_equals(env.raw(), value, value, &mut equal)
        != napi::sys::Status::napi_ok
  }
}

pub(crate) fn undefined(env: &Env) -> napi::sys::napi_value {
  let mut undefined = std::ptr::null_mut();
  unsafe { napi::sys::napi_get_undefined(env.raw(), &mut undefined) };
  undefined
}

/// `result`, or `value()` when it failed because its env ends. For methods in which JS runs whose
/// exceptions they handle, and for those that make a promise, because napi-rs calls JS for that.
///
/// `worker.terminate()` stops the JS that runs. If native code has called it, that sees a failed
/// call, and V8 stops the JS below when the native code returns. But V8 forgets this if an error
/// with a `code` is made in between, which napi-rs does for an `Err` (`napi_create_error()` of Node
/// 22 to 26 sets the `code` without a `TryCatch`). JS then goes on, and nothing can be thrown into
/// it any more: `for (;;) await call()` never ends, and neither does the worker.
pub(crate) fn unless_env_ends<T>(
  env: &Env,
  result: Result<T>,
  value: impl FnOnce() -> T,
) -> Result<T> {
  result.or_else(|error| match env_ends(env) {
    true => Ok(value()),
    false => Err(error),
  })
}

/// For a constructor in which JS runs whose exceptions it handles, or during which Node calls the
/// hooks of `async_hooks`: the object, or an error when the env ends, see [`unless_env_ends`]. A
/// constructor cannot return undefined, but napi-rs throws an error that is there already as it is,
/// without a `code`. It would also make one with a `code` when it cannot wrap the object, so this
/// looks at the env after a success too.
pub(crate) fn construct<T>(env: &Env, make: impl FnOnce() -> Result<T>) -> Result<T> {
  let made = make();
  if env_ends(env) {
    return Err(native_type_error(env, "The environment ends")?.into());
  }
  made
}

/// `error` as a JS value: the JS value it holds, as it is (a DOMException is no native Error,
/// which `JsError::into_value` would replace with a new Error), else a new Error with its message.
/// Undefined when the env ends, for the reason that [`unless_env_ends`] tells.
pub(crate) fn error_value(env: &Env, error: Error) -> napi::sys::napi_value {
  if env_ends(env) {
    return undefined(env);
  }
  // SAFETY: on the JS thread, with its env
  unsafe { ToNapiValue::to_napi_value(env.raw(), error) }.unwrap_or_else(|_| undefined(env))
}

/// A retained JS `TypeError` with no `code`, so napi-rs throws it as is and V8 does not forget
/// termination (see [`unless_env_ends`]). Falls back to `fallback` if creating it also fails.
fn env_ending_error(env: &Env, fallback: Error) -> Error {
  match native_type_error(env, "The environment ends") {
    Ok(error) => error.into(),
    Err(_) => fallback,
  }
}

/// For a synchronous method: throw the native JS error that `error`'s "Name: message" prefix
/// names (a TypeError for "TypeError", a DOMException for a DOMException name), so JS gets a real
/// `TypeError` / `DOMException` instead of a plain `Error` with the name in its message.
/// An error with a pending exception or without such a prefix is returned unchanged.
pub fn throw_as_native_error(env: &Env, error: Error) -> Error {
  let mut pending = false;
  unsafe { napi::sys::napi_is_exception_pending(env.raw(), &mut pending) };
  if pending {
    return error;
  }
  if env_ends(env) {
    return env_ending_error(env, error);
  }
  if error.status == Status::PendingException {
    return error;
  }
  let Some((name, message)) = error.reason.split_once(':') else {
    return error;
  };
  let (name, message) = (name.trim(), message.trim_start());
  let thrown = if name == "TypeError" {
    native_type_error(env, message).and_then(|error| env.throw(error))
  } else if DOM_EXCEPTION_NAMES.contains(&name) {
    native_dom_exception(env, name, message).and_then(|exception| env.throw(exception))
  } else {
    return error;
  };
  if env_ends(env) {
    return env_ending_error(env, error);
  }
  match thrown {
    Ok(()) => Error::new(Status::PendingException, error.reason),
    Err(_) => error,
  }
}

/// Standard DOMException names that may prefix codec error messages.
const DOM_EXCEPTION_NAMES: &[&str] = &[
  "AbortError",
  "ConstraintError",
  "DataCloneError",
  "DataError",
  "EncodingError",
  "HierarchyRequestError",
  "InUseAttributeError",
  "InvalidAccessError",
  "InvalidCharacterError",
  "InvalidModificationError",
  "InvalidNodeTypeError",
  "InvalidStateError",
  "NamespaceError",
  "NetworkError",
  "NoModificationAllowedError",
  "NotAllowedError",
  "NotFoundError",
  "NotReadableError",
  "NotSupportedError",
  "OperationError",
  "OptOutError",
  "QuotaExceededError",
  "ReadError",
  "SecurityError",
  "SyntaxError",
  "TimeoutError",
  "TransactionInactiveError",
  "TypeMismatchError",
  "UnknownError",
  "URLMismatchError",
  "VersionError",
  "WrongDocumentError",
];

/// The DOMException name and the message of an error for an error callback or a promise: those of its
/// `"Name: message"` reason, or else EncodingError, the specification's error for a failed codec.
fn name_and_message(reason: &str) -> (&str, &str) {
  let (name, message) = reason.split_once(':').unwrap_or((reason, ""));
  if DOM_EXCEPTION_NAMES.contains(&name.trim()) {
    (name.trim(), message.trim_start())
  } else {
    ("EncodingError", reason)
  }
}

/// The DOMException for an error callback, which gets one and no Error.
pub fn error_as_dom_exception(env: &Env, error: Error) -> Result<Unknown<'static>> {
  let (name, message) = name_and_message(&error.reason);
  native_dom_exception(env, name, message)
}

/// `error_as_dom_exception` for a promise rejection, where failing to build the value must not
/// turn into a synchronous throw. Page code can replace the global `DOMException` (with undefined,
/// a throwing getter, a non-constructor). Then this returns the exception left pending, or, when
/// there is none, a plain Error with the same name and message.
//
// Chrome builds the DOMException from the engine's own constructor, so it always rejects with a
// real DOMException. Doing that here means caching the constructor for every caller of
// `error_as_dom_exception`.
pub fn dom_exception_for_rejection(env: &Env, error: Error) -> Result<Unknown<'_>> {
  let (name, message) = name_and_message(&error.reason);
  if let Ok(exception) = native_dom_exception(env, name, message) {
    return Ok(exception);
  }
  if let Some(exception) = take_pending_exception(env)? {
    return Ok(exception);
  }
  error_with_name(env, name, message)
}

/// A plain JS Error with an own `name`. Runs no page code: the Error comes from the engine and
/// `name` is defined, not assigned.
fn error_with_name<'env>(env: &'env Env, name: &str, message: &str) -> Result<Unknown<'env>> {
  let message = env.create_string(message)?;
  let mut error = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_create_error(env.raw(), std::ptr::null_mut(), message.raw(), &mut error)
  })?;
  let name_property = napi::sys::napi_property_descriptor {
    utf8name: c"name".as_ptr(),
    name: std::ptr::null_mut(),
    method: None,
    getter: None,
    setter: None,
    value: env.create_string(name)?.raw(),
    attributes: napi::sys::PropertyAttributes::writable
      | napi::sys::PropertyAttributes::configurable,
    data: std::ptr::null_mut(),
  };
  napi::check_status!(unsafe {
    napi::sys::napi_define_properties(env.raw(), error, 1, &name_property)
  })?;
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), error) })
}

/// Create a native JavaScript Event for EventTarget dispatch (dequeue, etc.).
///
/// Listeners registered via addEventListener/ondequeue must receive an Event
/// object whose type matches the event name, per DOM/WebCodecs spec.
pub fn new_event(env: &Env, event_type: &str) -> Result<Unknown<'static>> {
  let global = env.get_global()?;
  let event_constructor =
    global.get_named_property_unchecked::<Function<FnArgs<(String,)>>>("Event")?;
  event_constructor.new_instance((event_type.to_string(),).into())
}
