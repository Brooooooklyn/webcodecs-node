//! JS functions that run a closure.
//!
//! `Env::create_function_from_closure()` of napi-rs loses the closure when Node-API refuses to make
//! the function, as it does from the moment that `worker.terminate()` is called.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use napi::bindgen_prelude::*;
use napi::{JsError, check_status, sys};

use super::demuxer_base::panic_payload_message;
use super::error::{failed, undefined, unless_env_ends};

/// One call of the function
pub(crate) struct Call<'a> {
  pub(crate) env: &'a Env,
  this: sys::napi_value,
  argument: Option<sys::napi_value>,
}

impl Call<'_> {
  pub(crate) fn this<T: FromNapiValue>(&self) -> Result<T> {
    unsafe { T::from_napi_value(self.env.raw(), self.this) }
  }

  pub(crate) fn first_arg<T: FromNapiValue>(&self) -> Result<T> {
    let argument = self.argument.ok_or_else(|| failed("No argument"))?;
    unsafe { T::from_napi_value(self.env.raw(), argument) }
  }
}

/// The closure lives as long as the function.
pub(crate) fn function<'env, T, F>(
  env: &'env Env,
  name: &str,
  run: F,
) -> Result<Function<'env, (), ()>>
where
  T: ToNapiValue,
  F: Fn(Call) -> Result<T> + 'static,
{
  let closure = Box::into_raw(Box::new(run));
  let mut function = ptr::null_mut();
  // SAFETY: the function uses the closure until `finalize` frees it.
  let made = check_status!(unsafe {
    sys::napi_create_function(
      env.raw(),
      name.as_ptr().cast(),
      name.len() as isize,
      Some(call::<T, F>),
      closure.cast(),
      &mut function,
    )
  })
  .and_then(|()| {
    check_status!(unsafe {
      sys::napi_add_finalizer(
        env.raw(),
        function,
        closure.cast(),
        Some(finalize::<F>),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    })
  });
  if let Err(error) = made {
    // SAFETY: there is no finalizer, and nobody got the function
    drop(unsafe { Box::from_raw(closure) });
    return Err(error);
  }
  unsafe { Function::from_napi_value(env.raw(), function) }
}

unsafe extern "C" fn call<T: ToNapiValue, F: Fn(Call) -> Result<T>>(
  raw_env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut count = 1;
  let mut argument = ptr::null_mut();
  let mut this = ptr::null_mut();
  let mut closure = ptr::null_mut();
  let status = unsafe {
    sys::napi_get_cb_info(
      raw_env,
      info,
      &mut count,
      &mut argument,
      &mut this,
      &mut closure,
    )
  };
  if status != sys::Status::napi_ok {
    return ptr::null_mut();
  }
  let env = Env::from_raw(raw_env);
  // SAFETY: from `function`. The function that runs keeps it.
  let run = unsafe { &*closure.cast::<F>() };
  let returned = catch_unwind(AssertUnwindSafe(|| {
    let value = run(Call {
      env: &env,
      this,
      argument: (count > 0).then_some(argument),
    })?;
    unsafe { T::to_napi_value(raw_env, value) }
  }));
  let returned = returned.unwrap_or_else(|panic| Err(failed(panic_payload_message(&*panic))));
  unless_env_ends(&env, returned, || undefined(&env)).unwrap_or_else(|error| {
    unsafe { JsError::from(error).throw_into(raw_env) };
    ptr::null_mut()
  })
}

/// The function is gone.
unsafe extern "C" fn finalize<F>(_env: sys::napi_env, closure: *mut c_void, _hint: *mut c_void) {
  // SAFETY: from `function`, and Node.js calls this once
  let closure = unsafe { Box::from_raw(closure.cast::<F>()) };
  let _ = catch_unwind(AssertUnwindSafe(|| drop(closure)));
}
