//! The callbacks of a codec or a demuxer: weak refs, kept alive by the anchor store for as long as
//! their owner lives (see `event_target::anchor_store`). So a callback that refers to its codec is
//! collected with it.

use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::UnknownReturnValue;

use super::event_target::{HolderRef, anchor_callback, link_holder, release_callback, upgrade_ref};

pub(crate) type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

/// Only the JS thread uses it.
pub(crate) struct Callbacks {
  env: sys::napi_env,
  holder: HolderRef,
  /// With their ids
  refs: Vec<(u64, usize)>,
}

impl Callbacks {
  /// Runs no user JS, unless `WeakMap` was replaced before the module loaded.
  pub(crate) fn new<'a>(
    env: &Env,
    owner: &Object,
    callbacks: impl IntoIterator<Item = (u64, &'a Callback)>,
  ) -> Result<Self> {
    // It owns each ref at once: every call can fail when the env ends.
    let mut all = Self {
      env: env.raw(),
      holder: HolderRef::default(),
      refs: Vec::new(),
    };
    let anchor = all.holder.prepare_codec_callbacks(env)?;
    let holder = anchor.as_ref().map(|anchor| anchor.holder);
    for (id, callback) in callbacks {
      let callback = callback.borrow_back(env)?.raw();
      let callback = anchor_callback(env, holder, id, callback)?;
      all.refs.push((id, callback));
    }
    if let Some(anchor) = &anchor {
      link_holder(env, owner.raw(), anchor)?;
    }
    Ok(all)
  }

  pub(crate) fn get(&self, env: &Env, id: u64) -> Option<sys::napi_value> {
    let callback = self.refs.iter().find(|callback| callback.0 == id)?.1;
    Some(upgrade_ref(env, callback).ok()??.raw())
  }

  /// None of them runs any more.
  pub(crate) fn release(mut self, env: &Env) {
    let holder = self.holder.get(env);
    for (id, callback) in self.refs.drain(..) {
      release_callback(env, holder, id, callback);
    }
  }
}

/// Only the refs: this can run in a finalizer, which must not touch JS objects.
impl Drop for Callbacks {
  fn drop(&mut self) {
    for (_, callback) in &self.refs {
      unsafe { sys::napi_delete_reference(self.env, *callback as sys::napi_ref) };
    }
    self.holder.clear(self.env);
  }
}
