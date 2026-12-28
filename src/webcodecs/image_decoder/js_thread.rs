//! How the work of a decoder on other threads gets back to the JS thread, and what keeps the event
//! loop alive for it.
//!
//! A decoder does so only while it has something to do itself (`ImageDecoderInner::busy`). One that
//! waits for more of its stream does not: a real source, a socket or a file, does that.

use super::state::{ImageDecoderInner, update_loop};
use super::tracks::update_list;
use crate::webcodecs::wake::Wake;
use futures::future::FutureExt;
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

type Job = Box<dyn FnOnce(&Env) + Send>;

/// The jobs on their way to the JS thread, in order. None once their env has ended.
type Jobs = Mutex<Option<VecDeque<Job>>>;

pub(super) struct JsThread {
  jobs: Arc<Jobs>,
  /// Runs one job, in a task of its own
  wake: Wake,
}

/// What runs the jobs. It goes away with its env: the jobs left then hold the decoder, which holds
/// them.
struct Runner(Arc<Jobs>);

impl Drop for Runner {
  fn drop(&mut self) {
    let left = self.0.lock().take();
    drop(left);
  }
}

impl JsThread {
  pub(super) fn new(env: &Env) -> Result<Arc<Self>> {
    let jobs = Arc::new(Jobs::new(Some(VecDeque::new())));
    let runner = Runner(jobs.clone());
    let wake = Wake::new(env, move |env| {
      let job = runner.0.lock().as_mut().and_then(VecDeque::pop_front);
      if let Some(job) = job {
        job(env);
      }
    })?;
    Ok(Arc::new(Self { jobs, wake }))
  }

  /// From any thread
  pub(super) fn run(&self, job: Job) {
    if let Some(jobs) = self.jobs.lock().as_mut() {
      jobs.push_back(job);
    } else {
      return;
    }
    self.wake.call();
  }

  /// On the JS thread
  pub(super) fn keep_loop_alive(&self, busy: bool) {
    self.wake.keep_loop_alive(busy);
  }
}

impl ImageDecoderInner {
  /// From any thread: tell JS what came of the work so far, after the jobs before. Not in unit
  /// tests, which have no JS thread.
  pub(super) fn update_js(&self) {
    if let Some((js, inner)) = self.js.as_ref().zip(self.this.upgrade()) {
      let update_fn = self.ops.0.update;
      js.run(Box::new(move |env| update_fn(env.raw(), &inner)));
    }
  }
}

pub(super) fn update_raw(env: napi::sys::napi_env, inner: &Arc<Mutex<ImageDecoderInner>>) {
  let env = Env::from_raw(env);
  update_list(&env, inner);
  update_loop(inner);
}

/// Run `work` on the async runtime, and then `done` with its result on the JS thread. A panic in the
/// work is an error.
pub(super) fn spawn_work<T: Send + 'static>(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  work: impl Future<Output = Result<T>> + Send + 'static,
  done: impl FnOnce(&Env, Result<T>) + Send + 'static,
) {
  let inner = inner.clone();
  spawn(async move {
    let result = AssertUnwindSafe(work).catch_unwind().await;
    let result = result.unwrap_or_else(|_| Err(Error::from_reason("The decoder panicked")));
    let (js, update_fn) = {
      let guard = inner.lock();
      (guard.js.clone(), guard.ops.0.update)
    };
    // Not under the lock: once the env has ended, this drops `done`, which can take it
    // (`DecodeTurn`)
    if let Some(js) = js {
      js.run(Box::new(move |env| {
        done(env, result);
        update_fn(env.raw(), &inner);
      }));
    }
  });
}
