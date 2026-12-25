//! The callbacks of a codec or a demuxer: weak refs, kept alive by the anchor store for as long as
//! their owner lives (see `event_target::anchor_store`). So a callback that refers to its codec is
//! collected with it.

use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::UnknownReturnValue;

use super::event_target::{HolderRef, anchor_callback, link_holder, release_callback};
use super::js_ref::JsRef;

pub(crate) type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

#[derive(Default)]
pub(crate) struct Callbacks {
  holder: HolderRef,
  /// With their ids
  refs: Vec<(u64, JsRef)>,
}

impl Callbacks {
  /// Runs no user JS, unless `WeakMap` was replaced before the module loaded.
  pub(crate) fn new<'a>(
    env: &Env,
    owner: &Object,
    callbacks: impl IntoIterator<Item = (u64, &'a Callback)>,
  ) -> Result<Self> {
    let mut all = Self::default();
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

  pub(crate) fn get(&self, id: u64) -> Option<sys::napi_value> {
    let (_, callback) = self.refs.iter().find(|callback| callback.0 == id)?;
    callback.get()
  }

  /// None of them runs any more.
  pub(crate) fn release(self, env: &Env) {
    let holder = self.holder.get();
    for (id, callback) in self.refs {
      release_callback(env, holder, id, callback);
    }
  }
}
