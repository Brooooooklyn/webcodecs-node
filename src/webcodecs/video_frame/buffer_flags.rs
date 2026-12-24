//! Whether a buffer of JS can change its size.

use napi::bindgen_prelude::*;

use crate::webcodecs::buffer_source::RawBufferSource;
use crate::webcodecs::intrinsics::{self, Intrinsic};

/// Captures the engine's own `ArrayBuffer.prototype.resizable` and
/// `SharedArrayBuffer.prototype.growable` getters when the module loads into an env.
/// Calling them reads the buffer's internal state and runs no page code, like Chrome: a later
/// patch to those prototypes, or an own property on a buffer, does not change the result.
/// A getter that was missing at load time reads as `false`.
///
/// Limit: Node-API has no call that reads these flags, so they are looked up through the env's
/// globals. Code that patches those prototypes, or `Object.getOwnPropertyDescriptor`, before the
/// module loads gets its own getter captured: it then runs on every copyTo and can change the
/// resizable and growable answers, so the Chrome parity checks can go wrong. Memory safety does not
/// depend on them. copyTo reads the destination's pointer and length after every JS call that
/// comes before the write, and runs no JS while it writes. Only the thread that owns an ArrayBuffer
/// can resize or detach it, and that thread is inside copyTo; a growable SharedArrayBuffer can only
/// grow.
pub(crate) fn capture_buffer_flag_getters(env: &Env) -> Result<()> {
  for (class, key, intrinsic) in [
    (c"ArrayBuffer", c"resizable", Intrinsic::Resizable),
    (c"SharedArrayBuffer", c"growable", Intrinsic::Growable),
  ] {
    if let Some(getter) = prototype_getter(env, class, key)? {
      intrinsics::keep(env, intrinsic, getter)?;
    }
  }
  Ok(())
}

/// `Object.getOwnPropertyDescriptor(globalThis[class].prototype, key).get`, if there is one.
fn prototype_getter(
  env: &Env,
  class: &std::ffi::CStr,
  key: &std::ffi::CStr,
) -> Result<Option<napi::sys::napi_value>> {
  use napi::sys;
  let env = env.raw();
  let named = |object: sys::napi_value, name: &std::ffi::CStr| -> Result<sys::napi_value> {
    let mut value = std::ptr::null_mut();
    napi::check_status!(unsafe {
      sys::napi_get_named_property(env, object, name.as_ptr(), &mut value)
    })?;
    Ok(value)
  };
  let is_type = |value: sys::napi_value, expected: sys::napi_valuetype| -> Result<bool> {
    let mut actual = 0;
    napi::check_status!(unsafe { sys::napi_typeof(env, value, &mut actual) })?;
    Ok(actual == expected)
  };

  let mut global = std::ptr::null_mut();
  napi::check_status!(unsafe { sys::napi_get_global(env, &mut global) })?;
  let constructor = named(global, class)?;
  if !is_type(constructor, sys::ValueType::napi_function)? {
    return Ok(None);
  }
  let prototype = named(constructor, c"prototype")?;
  let object = named(global, c"Object")?;
  let get_own_property_descriptor = named(object, c"getOwnPropertyDescriptor")?;
  let mut key_value = std::ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_create_string_utf8(
      env,
      key.as_ptr(),
      key.count_bytes() as isize,
      &mut key_value,
    )
  })?;
  let mut descriptor = std::ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_call_function(
      env,
      object,
      get_own_property_descriptor,
      2,
      [prototype, key_value].as_ptr(),
      &mut descriptor,
    )
  })?;
  if !is_type(descriptor, sys::ValueType::napi_object)? {
    return Ok(None);
  }
  let getter = named(descriptor, c"get")?;
  if !is_type(getter, sys::ValueType::napi_function)? {
    return Ok(None);
  }
  Ok(Some(getter))
}

/// Whether `source` is on a resizable ArrayBuffer or a growable SharedArrayBuffer. Runs no page
/// code (see the limit on `capture_buffer_flag_getters`).
pub(super) fn is_resizable(env: &Env, source: &RawBufferSource) -> Result<bool> {
  let env = env.raw();
  let flag = match source.is_shared() {
    true => Intrinsic::Growable,
    false => Intrinsic::Resizable,
  };
  let Some(getter) = intrinsics::get(env, flag) else {
    return Ok(false);
  };
  let mut value = std::ptr::null_mut();
  napi::check_status!(unsafe {
    let buffer = source.buffer();
    napi::sys::napi_call_function(env, buffer, getter, 0, std::ptr::null(), &mut value)
  })?;
  let mut flag = false;
  napi::check_status!(unsafe { napi::sys::napi_get_value_bool(env, value, &mut flag) })?;
  Ok(flag)
}
