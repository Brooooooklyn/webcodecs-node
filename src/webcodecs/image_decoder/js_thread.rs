//! How the work of a decoder on other threads gets back to the JS thread, and what keeps the event
//! loop alive for it.
//!
//! A decoder does so only while it has something to do itself (`ImageDecoderInner::busy`). One that
//! waits for more of its stream does not: a real source, a socket or a file, does that.

use super::state::{ImageDecoderInner, update_loop};
use super::tracks::update_list;
use crate::webcodecs::codec_object::Wake;
use futures::future::FutureExt;
use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::{ThreadsafeFunctionCallMode, UnknownReturnValue};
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
    let run = env.create_function_from_closure::<(), (), _>("imageDecoderWork", move |ctx| {
      let job = runner.0.lock().as_mut().and_then(VecDeque::pop_front);
      if let Some(job) = job {
        job(ctx.env);
      }
      Ok(())
    })?;
    let wake =
      unsafe { Function::<(), UnknownReturnValue>::from_napi_value(env.raw(), run.raw()) }?
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    Ok(Arc::new(Self { jobs, wake }))
  }

  /// From any thread, also in a callback of the event loop that may not call JS
  fn run(&self, job: Job) {
    if let Some(jobs) = self.jobs.lock().as_mut() {
      jobs.push_back(job);
    } else {
      return;
    }
    self.wake.call((), ThreadsafeFunctionCallMode::NonBlocking);
  }

  /// On the JS thread
  pub(super) fn keep_loop_alive(&self, env: &Env, alive: bool) {
    let wake = self.wake.handle.get_raw();
    unsafe {
      if alive {
        sys::napi_ref_threadsafe_function(env.raw(), wake);
      } else {
        sys::napi_unref_threadsafe_function(env.raw(), wake);
      }
    }
  }
}

impl ImageDecoderInner {
  /// From any thread: tell JS what came of the work so far, after the jobs before. Not in unit
  /// tests, which have no JS thread.
  pub(super) fn update_js(&self) {
    if let Some((js, inner)) = self.js.as_ref().zip(self.this.upgrade()) {
      js.run(Box::new(move |env| update(env, &inner)));
    }
  }
}

fn update(env: &Env, inner: &Arc<Mutex<ImageDecoderInner>>) {
  update_list(env, inner);
  update_loop(env, inner);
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
    let js = inner.lock().js.clone();
    // Not under the lock: once the env has ended, this drops `done`, which can take it
    // (`DecodeTurn`)
    if let Some(js) = js {
      js.run(Box::new(move |env| {
        done(env, result);
        update(env, &inner);
      }));
    }
  });
}
