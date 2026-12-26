//! An owner for a reference to a JS value.
//!
//! Node.js does not delete references at the end of an env that a package made itself, and one that
//! is deleted twice is a use of freed memory. So nobody else in this package keeps a `napi_ref`,
//! except `intrinsics`, whose references no destructor of the thread may delete, and the
//! `FunctionRef`s of napi-rs.

use std::ptr;

use napi::bindgen_prelude::*;
use napi::{check_status, sys};

/// It does not go to another thread, and has to be dropped before the env ends. That runs no JS, so
/// a finalizer can do it.
pub(crate) struct JsRef {
  env: sys::napi_env,
  reference: sys::napi_ref,
}

impl JsRef {
  /// Does not keep the value alive.
  pub(crate) fn weak(env: &Env, value: sys::napi_value) -> Result<Self> {
    Self::new(env, value, 0)
  }

  pub(crate) fn strong(env: &Env, value: sys::napi_value) -> Result<Self> {
    Self::new(env, value, 1)
  }

  fn new(env: &Env, value: sys::napi_value, count: u32) -> Result<Self> {
    let env = env.raw();
    let mut reference = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_reference(env, value, count, &mut reference) })?;
    Ok(Self { env, reference })
  }

  /// The value in the caller's handle scope. None once it is collected. Runs no JS.
  pub(crate) fn get(&self) -> Option<sys::napi_value> {
    let mut value = ptr::null_mut();
    // SAFETY: `self` has the reference, and the env is there
    let status = unsafe { sys::napi_get_reference_value(self.env, self.reference, &mut value) };
    (status == sys::Status::napi_ok && !value.is_null()).then_some(value)
  }

  /// Keep the value alive until as many calls of `let_go`.
  pub(crate) fn hold(&self) {
    unsafe { sys::napi_reference_ref(self.env, self.reference, ptr::null_mut()) };
  }

  pub(crate) fn let_go(&self) {
    unsafe { sys::napi_reference_unref(self.env, self.reference, ptr::null_mut()) };
  }
}

impl Drop for JsRef {
  fn drop(&mut self) {
    // SAFETY: from `new`, and nobody else has it
    unsafe { sys::napi_delete_reference(self.env, self.reference) };
  }
}
