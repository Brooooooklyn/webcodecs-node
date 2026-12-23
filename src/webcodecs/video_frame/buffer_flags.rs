//! Whether a buffer of JS can change its size.

use napi::bindgen_prelude::*;

use crate::webcodecs::buffer_source::RawBufferSource;

/// The engine's own `ArrayBuffer.prototype.resizable` and `SharedArrayBuffer.prototype.growable`
/// getters, captured when the module loads into an env.
/// Calling them reads the buffer's internal state and runs no page code, like Chrome: a later
/// patch to those prototypes, or an own property on a buffer, does not change the result.
/// A getter that was missing at load time is null and reads as `false`.
///
/// Limit: Node-API has no call that reads these flags, so they are looked up through the env's
/// globals. Code that patches those prototypes, or `Object.getOwnPropertyDescriptor`, before the
/// module loads gets its own getter captured: it then runs on every copyTo and can change the
/// resizable and growable answers, so the Chrome parity checks can go wrong. Memory safety does not
/// depend on them. copyTo reads the destination's pointer and length after every JS call that
/// comes before the write, and runs no JS while it writes. Only the thread that owns an ArrayBuffer
/// can resize or detach it, and that thread is inside copyTo; a growable SharedArrayBuffer can only
/// grow.
#[derive(Clone, Copy)]
struct BufferFlagGetters {
  env: napi::sys::napi_env,
  resizable: napi::sys::napi_ref,
  growable: napi::sys::napi_ref,
}

thread_local! {
  // Each env runs on its own thread. Its cleanup hook empties the slot.
  static BUFFER_FLAG_GETTERS: std::cell::Cell<Option<BufferFlagGetters>> =
    const { std::cell::Cell::new(None) };
}

/// Captures the buffer flag getters of `env`, once per env.
pub(crate) fn capture_buffer_flag_getters(env: &Env) -> Result<()> {
  if BUFFER_FLAG_GETTERS
    .get()
    .is_some_and(|getters| getters.env == env.raw())
  {
    return Ok(());
  }
  let getters = BufferFlagGetters {
    env: env.raw(),
    resizable: prototype_getter_ref(env, c"ArrayBuffer", c"resizable")?,
    growable: prototype_getter_ref(env, c"SharedArrayBuffer", c"growable")?,
  };
  unsafe extern "C" fn forget(env: *mut std::ffi::c_void) {
    let _ = BUFFER_FLAG_GETTERS.try_with(|slot| {
      if slot.get().is_some_and(|getters| getters.env.cast() == env) {
        slot.set(None);
      }
    });
  }
  // Node deletes the references of an env when it tears the env down.
  napi::check_status!(unsafe {
    napi::sys::napi_add_env_cleanup_hook(env.raw(), Some(forget), env.raw().cast())
  })?;
  BUFFER_FLAG_GETTERS.set(Some(getters));
  Ok(())
}

/// A reference to `Object.getOwnPropertyDescriptor(globalThis[class].prototype, key).get`, or null
/// if there is none.
fn prototype_getter_ref(
  env: &Env,
  class: &std::ffi::CStr,
  key: &std::ffi::CStr,
) -> Result<napi::sys::napi_ref> {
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
    return Ok(std::ptr::null_mut());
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
    return Ok(std::ptr::null_mut());
  }
  let getter = named(descriptor, c"get")?;
  if !is_type(getter, sys::ValueType::napi_function)? {
    return Ok(std::ptr::null_mut());
  }
  let mut reference = std::ptr::null_mut();
  napi::check_status!(unsafe { sys::napi_create_reference(env, getter, 1, &mut reference) })?;
  Ok(reference)
}

/// Calls the captured getter that `pick` selects on `buffer`.
fn buffer_flag(
  env: &Env,
  buffer: napi::sys::napi_value,
  pick: impl Fn(&BufferFlagGetters) -> napi::sys::napi_ref,
) -> Result<bool> {
  let getters = match BUFFER_FLAG_GETTERS.get() {
    Some(getters) if getters.env == env.raw() => getters,
    // The load hook runs for every env, so this is only a fallback.
    _ => {
      capture_buffer_flag_getters(env)?;
      BUFFER_FLAG_GETTERS
        .get()
        .ok_or_else(|| Error::new(Status::GenericFailure, "buffer flag getters missing"))?
    }
  };
  let reference = pick(&getters);
  if reference.is_null() {
    return Ok(false);
  }
  let mut getter = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_get_reference_value(env.raw(), reference, &mut getter)
  })?;
  let mut value = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_call_function(env.raw(), buffer, getter, 0, std::ptr::null(), &mut value)
  })?;
  let mut flag = false;
  napi::check_status!(unsafe { napi::sys::napi_get_value_bool(env.raw(), value, &mut flag) })?;
  Ok(flag)
}

/// Whether `source` is on a resizable ArrayBuffer or a growable SharedArrayBuffer. Runs no page
/// code (see the limit on `BufferFlagGetters`).
pub(super) fn is_resizable(env: &Env, source: &RawBufferSource) -> Result<bool> {
  buffer_flag(env, source.buffer(), |getters| {
    if source.is_shared() {
      getters.growable
    } else {
      getters.resizable
    }
  })
}
