//! What this package does each time it is loaded into an env.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use super::video_frame::{capture_buffer_flag_getters, try_install_dom_rect_read_only_shape};

/// Runs each time the module loads into an env (the main thread or a worker), after napi-rs has
/// defined the exported classes and before page code can use the module. napi-rs keeps one
/// `module_exports` hook per crate, and a second one silently replaces this one: add new
/// load-time work here, so that a failed step cannot skip the others.
#[napi(module_exports)]
// Only napi's load-time registration calls this, and `cargo test` builds leave it out.
#[cfg_attr(test, allow(dead_code))]
pub fn on_module_load(exports: Object, env: Env) -> Result<()> {
  // Codec event listeners and VideoFrame close observers. Cannot fail.
  super::event_target::install_callback_anchor_store(&env);
  super::buffer_source::capture_typed_array_set(&env)?;
  capture_buffer_flag_getters(&env)?;
  super::webidl::capture_iterator_symbol(&env)?;
  super::image_decoder::install_track_iterator(&env, &exports)?;
  try_install_dom_rect_read_only_shape(&env, &exports);
  Ok(())
}
