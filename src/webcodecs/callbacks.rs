//! The callbacks of a codec or a demuxer: weak refs, kept alive by the anchor store for as long as
//! their owner lives (see `event_target::anchor_store`). So a callback that refers to its codec is
//! collected with it.

use std::cell::RefCell;

use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::UnknownReturnValue;

use super::async_scope::{AsyncScope, call_in, run_in};
use super::codec_object::{report, thrown_value};
use super::error::undefined;
use super::event_target::{HolderRef, anchor_callback, link_holder, release_callback};
use super::js_ref::JsRef;

pub(crate) type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

pub(crate) struct Callbacks {
  holder: HolderRef,
  /// With their ids. Empty after [`release`](Self::release), so that a closed owner which is still
  /// referenced does not keep them alive
  refs: RefCell<Vec<(u64, JsRef)>>,
  scope: Option<AsyncScope>,
}

/// The id of the [`AsyncScope`] among the callbacks
const SCOPE: u64 = u64::MAX;

impl Callbacks {
  /// Runs no user JS, unless there are async hooks or `WeakMap` was replaced before the module
  /// loaded. `class`: of the owner
  pub(crate) fn new<'a>(
    env: &Env,
    owner: &Object,
    class: &str,
    callbacks: impl IntoIterator<Item = (u64, &'a Callback)>,
  ) -> Result<Self> {
    let mut holder = HolderRef::default();
    let anchor = holder.prepare_codec_callbacks(env)?;
    let anchored_in = anchor.as_ref().map(|anchor| anchor.holder);
    let mut refs = Vec::new();
    for (id, callback) in callbacks {
      let callback = callback.borrow_back(env)?.raw();
      refs.push((id, anchor_callback(env, env, anchored_in, id, callback)?));
    }
    let mut scope = None;
    if let Some(anchor) = &anchor {
      scope = AsyncScope::new(env, anchor.holder, SCOPE, class)?;
      link_holder(env, owner.raw(), anchor)?;
    }
    Ok(Self {
      holder,
      refs: RefCell::new(refs),
      scope,
    })
  }

  pub(crate) fn get(&self, id: u64) -> Option<sys::napi_value> {
    let refs = self.refs.borrow();
    let (_, callback) = refs.iter().find(|callback| callback.0 == id)?;
    callback.get()
  }

  /// Call a callback and return what it returns. What it throws is an uncaught exception, as from
  /// any other task, and the result is None.
  pub(crate) fn call(
    &self,
    env: &Env,
    callback: sys::napi_value,
    args: &[sys::napi_value],
  ) -> Option<sys::napi_value> {
    let result = call_in(self.scope(), env, undefined(env), callback, args);
    result
      .map_err(|error| self.report(env, thrown_value(env, error)))
      .ok()
  }

  /// An uncaught exception in the context of the callbacks, so that it gets to the `domain` of the
  /// owner, and the handlers of 'uncaughtException' see its `AsyncLocalStorage` stores.
  pub(crate) fn report(&self, env: &Env, exception: sys::napi_value) {
    run_in(self.scope(), env, move |env| report(env, exception));
  }

  pub(crate) fn scope(&self) -> Option<&AsyncScope> {
    self.scope.as_ref()
  }

  /// None of them runs any more.
  pub(crate) fn release(&self, env: &Env) {
    let holder = self.holder.get();
    for (id, callback) in self.refs.take() {
      release_callback(env, holder, id, callback);
    }
  }
}
