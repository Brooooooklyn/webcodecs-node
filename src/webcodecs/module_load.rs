//! What this package does each time it is loaded into an env.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use super::error::take_pending_exception;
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
  super::intrinsics::follow_env(&env)?;
  super::external_memory::follow_env(&env)?;
  follow_env_of_close_observers(&env)?;
  // Codec event listeners and VideoFrame close observers. Cannot fail.
  super::event_target::install_callback_anchor_store(&env);
  super::buffer_source::capture_typed_array_set(&env)?;
  capture_buffer_flag_getters(&env)?;
  super::webidl::capture_iterator_symbol(&env)?;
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
  Ok(())
}

/// In JS, because there an accessor that calls the one of napi-rs takes only 10 % longer.
fn shape_classes(env: &Env, exports: Object) -> Result<()> {
  let shape: Function<Object, ()> = env.run_script(include_str!("class_shape.js"))?;
  shape.call(exports)
}
