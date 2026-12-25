//! The async context in which an object was made. Its callbacks run in it, as those of the objects
//! of Node.js do: `AsyncLocalStorage` has the same stores there, and `async_hooks` see the class.
//!
//! An `AsyncResource` holds it, and the anchor store that. No reference of ours does, because a store
//! can refer to the object.

use std::ptr;

use napi::bindgen_prelude::*;
use napi::{check_status, sys};

use super::event_target::anchor_callback;
use super::intrinsics::{self, Intrinsic};
use super::js_ref::JsRef;

/// Runs when the module loads.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn capture_async_resource(env: &Env) -> Result<()> {
  let process: Object = env.get_global()?.get_named_property("process")?;
  let get: Function<&str, Object> = process.get_named_property("getBuiltinModule")?;
  let hooks = get.apply(process, "node:async_hooks")?;
  let class: Function<(), Unknown> = hooks.get_named_property("AsyncResource")?;
  let prototype: Object = class.get_named_property("prototype")?;
  let run: Function<(), Unknown> = prototype.get_named_property("runInAsyncScope")?;
  intrinsics::keep(env, Intrinsic::RunInAsyncScope, run.raw())?;
  intrinsics::keep(env, Intrinsic::AsyncResource, class.raw())
}

pub(crate) struct AsyncScope(JsRef);

impl AsyncScope {
  /// `holder` keeps it alive. None where the host has no `AsyncResource`. Hooks of the page can run.
  pub(crate) fn new(
    env: &Env,
    holder: sys::napi_value,
    id: u64,
    class: &str,
  ) -> Result<Option<Self>> {
    let Some(resource) = intrinsics::get(env.raw(), Intrinsic::AsyncResource) else {
      return Ok(None);
    };
    let class = env.create_string(class)?;
    let mut instance = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_new_instance(env.raw(), resource, 1, &class.raw(), &mut instance)
    })?;
    anchor_callback(env, Some(holder), id, instance).map(|scope| Some(Self(scope)))
  }

  /// Call `function` in it.
  fn call(
    &self,
    env: &Env,
    this: sys::napi_value,
    function: sys::napi_value,
    args: &[sys::napi_value],
  ) -> Option<Result<sys::napi_value>> {
    let scope = self.0.get()?;
    let run = intrinsics::get(env.raw(), Intrinsic::RunInAsyncScope)?;
    let args = [&[function, this], args].concat();
    Some(call_function(env, scope, run, &args))
  }
}

/// Call `function`, in `scope` if there is one.
pub(crate) fn call_in(
  scope: Option<&AsyncScope>,
  env: &Env,
  this: sys::napi_value,
  function: sys::napi_value,
  args: &[sys::napi_value],
) -> Result<sys::napi_value> {
  scope
    .and_then(|scope| scope.call(env, this, function, args))
    .unwrap_or_else(|| call_function(env, this, function, args))
}

fn call_function(
  env: &Env,
  this: sys::napi_value,
  function: sys::napi_value,
  args: &[sys::napi_value],
) -> Result<sys::napi_value> {
  let mut result = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_call_function(
      env.raw(),
      this,
      function,
      args.len(),
      args.as_ptr(),
      &mut result,
    )
  })?;
  Ok(result)
}
