//! The worker threads of the codecs of an env. The env stops them when it ends, and waits: FFmpeg
//! must not run on while the process exits, because its codec libraries are C++ and exit()
//! destroys their global objects.

use std::cell::RefCell;
use std::collections::HashMap;
use std::thread::{Builder, JoinHandle, ThreadId};

use napi::bindgen_prelude::*;

struct EnvWorker {
  thread: JoinHandle<()>,
  /// Makes the thread end after at most the FFmpeg call in progress
  stop: Box<dyn Fn()>,
}

thread_local! {
  /// By env. A thread can have more than one: each load of the module has its own.
  static WORKERS: RefCell<HashMap<usize, Vec<EnvWorker>>> = RefCell::default();
}

/// Start a worker thread. JS thread
pub(crate) fn spawn(
  env: &Env,
  name: &str,
  run: impl FnOnce() + Send + 'static,
  stop: impl Fn() + 'static,
) -> Result<ThreadId> {
  let key = env.raw() as usize;
  if !WORKERS.with_borrow(|workers| workers.contains_key(&key)) {
    env.add_env_cleanup_hook(key, stop_all)?;
  }
  let thread = Builder::new()
    .name(name.to_owned())
    .spawn(run)
    .map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to start the {name} thread: {error}"),
      )
    })?;
  let id = thread.thread().id();
  WORKERS.with_borrow_mut(|workers| {
    let workers = workers.entry(key).or_default();
    workers.retain(|worker| !worker.thread.is_finished());
    workers.push(EnvWorker {
      thread,
      stop: Box::new(stop),
    });
  });
  Ok(id)
}

/// Wait for a worker thread that was told to end. JS thread
pub(crate) fn join(env: &Env, id: ThreadId) {
  let worker = WORKERS.with_borrow_mut(|workers| {
    let workers = workers.get_mut(&(env.raw() as usize))?;
    let index = workers
      .iter()
      .position(|worker| worker.thread.thread().id() == id)?;
    Some(workers.swap_remove(index))
  });
  if let Some(worker) = worker {
    let _ = worker.thread.join();
  }
}

fn stop_all(key: usize) {
  let workers = WORKERS.with_borrow_mut(|workers| workers.remove(&key));
  let workers = workers.unwrap_or_default();
  for worker in &workers {
    (worker.stop)();
  }
  for worker in workers {
    let _ = worker.thread.join();
  }
}
