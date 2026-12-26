//! What this package does each time it is loaded into an env.

use napi::bindgen_prelude::*;
use napi_derive::{module_init, napi};

use super::error::{take_pending_exception, unless_env_ends};
use super::video_frame::{
  capture_buffer_flag_getters, follow_env_of_close_observers, install_dom_rect_read_only_shape,
};

/// Runs each time the module loads into an env (the main thread or a worker), after napi-rs has
/// defined the exported classes and before page code can use the module. napi-rs keeps one
/// `module_exports` hook per crate, and a second one silently replaces this one: add new
/// load-time work here, so that a failed step cannot skip the others.
#[napi(module_exports)]
// Only napi's load-time registration calls this, and `cargo test` builds leave it out.
#[cfg_attr(test, allow(dead_code))]
pub fn on_module_load(exports: Object, env: Env) -> Result<()> {
  unless_env_ends(&env, prepare_env(exports, env), || ())
}

// `on_module_load()` is its only caller.
#[cfg_attr(test, allow(dead_code))]
fn prepare_env(mut exports: Object, env: Env) -> Result<()> {
  exports.delete_named_property(KEEP_ENV.trim_end_matches('\0'))?;
  super::intrinsics::follow_env(&env)?;
  super::external_memory::follow_env(&env)?;
  follow_env_of_close_observers(&env)?;
  // Codec event listeners and VideoFrame close observers. Cannot fail.
  super::event_target::install_callback_anchor_store(&env);
  super::buffer_source::capture_typed_array_set(&env)?;
  capture_buffer_flag_getters(&env)?;
  super::webidl::capture_iterator_symbol(&env)?;
  if super::async_scope::capture_async_resource(&env).is_err() {
    // The callbacks do without a context.
    take_pending_exception(&env)?;
  }
  // Without these two the package still works, but for the async iterators of the demuxers.
  for shaped in [
    install_dom_rect_read_only_shape(&env, &exports),
    shape_classes(&env, exports),
  ] {
    if let Err(error) = shaped {
      tracing::warn!(target: "webcodecs", %error, "The classes are not all as in browsers");
      take_pending_exception(&env)?;
    }
  }
  super::wake::follow_env(&env)
}

/// In JS, because there an accessor that calls the one of napi-rs takes only 10 % longer.
fn shape_classes(env: &Env, exports: Object) -> Result<()> {
  let shape: Function<Object, ()> = env.run_script(include_str!("class_shape.js"))?;
  shape.call(exports)
}

/// Node.js 22 to 26 can free an env too early (the callback in `node_napi_env__::EnqueueFinalizer()`
/// of node_api.cc gives up the last reference to the env and then uses it). It happens when V8
/// collects an object of ours while Node.js waits for the last handles of an env that ends, for which
/// V8 often has a task ready. An async cleanup hook has a reference as well. The first one runs before
/// that wait and adds the second one, which runs after it, so that this reference is the last one.
///
/// napi-rs calls this before it makes the classes, also when the worker has been terminated by then.
/// It does not call [`on_module_load`] in that case, but there are functions of ours in the env, which
/// are objects too.
///
/// Deno has no such bug, but another one: a hook that removes itself, as Node-API asks for, is freed a
/// second time there, and the process aborts.
unsafe fn keep_env_for_late_finalizers(env: napi::sys::napi_env) -> Result<napi::sys::napi_value> {
  let env = Env::from_raw(env);
  if !is_deno(&env) {
    let _ = env.add_async_cleanup_hook(env.raw() as usize, |env| {
      let _ = Env::from_raw(env as _).add_async_cleanup_hook((), |()| {});
    });
  }
  Ok(super::error::undefined(&env))
}

/// Runs no JS, which a terminated worker could not.
pub(crate) fn is_deno(env: &Env) -> bool {
  let version = env.get_node_version();
  version.is_ok_and(|version| version.release == "Deno")
}

/// The export that napi-rs makes of the result, until [`on_module_load`] deletes it
const KEEP_ENV: &str = "keepEnv\0";

#[module_init]
fn register_keep_env() {
  register_module_export(None, KEEP_ENV, keep_env_for_late_finalizers);
}
