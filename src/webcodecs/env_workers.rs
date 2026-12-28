//! The worker threads of the codecs of an env. The env stops them when it ends, and waits for them,
//! so that memory and hardware sessions are free and no driver works on while the process exits.
//!
//! No wait is without a limit, because an FFmpeg call can hang. A thread that is left alone then
//! does no harm: it owns or shares by `Arc` all that it uses, napi-rs keeps the module loaded, and
//! exit() destroys no global object that it could use. (FFmpeg and its libraries for video and
//! audio have none with a destructor.)

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::{Builder, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use napi::bindgen_prelude::*;

/// How long the end of the env waits for those in progress, all together
const END_LIMIT: Duration = Duration::from_secs(5);

struct EnvWorker {
  thread: JoinHandle<()>,
  /// Disconnected at the end of the thread
  running: Receiver<()>,
  stop: Box<dyn Fn()>,
}

impl EnvWorker {
  fn spawn(name: &str, run: impl FnOnce() + Send + 'static, stop: Box<dyn Fn()>) -> Result<Self> {
    let (ended, running) = channel::<()>();
    let thread = Builder::new().name(name.to_owned()).spawn(move || {
      let _ended = ended;
      run();
    });
    let thread = thread
      .map_err(|error| Error::from_reason(format!("Failed to start the {name} thread: {error}")))?;
    Ok(Self {
      thread,
      running,
      stop,
    })
  }

  fn id(&self) -> ThreadId {
    self.thread.thread().id()
  }

  /// Wait for the thread, which was told to end. Gives it back when it still runs at `deadline`.
  fn join(self, deadline: Instant) -> Option<Self> {
    let time = deadline.saturating_duration_since(Instant::now());
    if self.running.recv_timeout(time) == Err(RecvTimeoutError::Timeout) {
      let name = self.thread.thread().name();
      tracing::warn!(target: "webcodecs", name, "Not waiting any longer for a thread that is busy in FFmpeg");
      return Some(self);
    }
    let _ = self.thread.join();
    None
  }
}

thread_local! {
  /// By env. A thread can have more than one: each load of the module has its own.
  static WORKERS: RefCell<HashMap<usize, Vec<EnvWorker>>> = RefCell::default();
}

/// Start a worker thread. `stop` makes it end after at most the FFmpeg call in progress. JS thread
pub(crate) fn spawn(
  env: &Env,
  name: &str,
  run: impl FnOnce() + Send + 'static,
  stop: impl Fn() + 'static,
) -> Result<ThreadId> {
  let key = env.raw() as usize;
  register_env(key, || {
    env
      .add_env_cleanup_hook(key, |key| stop_all(key, END_LIMIT))
      .map(|_| ())
  })?;
  let worker = EnvWorker::spawn(name, run, Box::new(stop))?;
  let id = worker.id();
  WORKERS.with_borrow_mut(|workers| {
    let workers = workers.entry(key).or_default();
    workers.retain(|worker| !worker.thread.is_finished());
    workers.push(worker);
  });
  Ok(id)
}

/// Record `key` in `WORKERS` as soon as the cleanup hook is installed (before spawning a thread),
/// so a failed thread spawn cannot cause later retries to register duplicate cleanup hooks.
fn register_env(key: usize, add_hook: impl FnOnce() -> Result<()>) -> Result<()> {
  if !WORKERS.with_borrow(|workers| workers.contains_key(&key)) {
    add_hook()?;
    WORKERS.with_borrow_mut(|workers| {
      workers.entry(key).or_default();
    });
  }
  Ok(())
}

/// Wait for a worker thread of env `key` that was told to end, though not longer than until
/// `deadline`. JS thread
pub(crate) fn join_of(key: usize, id: ThreadId, deadline: Instant) {
  let worker = WORKERS.with_borrow_mut(|workers| {
    let workers = workers.get_mut(&key)?;
    let index = workers.iter().position(|worker| worker.id() == id)?;
    Some(workers.swap_remove(index))
  });
  let running = worker.and_then(|worker| worker.join(deadline));
  // The end of the env waits for it again.
  if let Some(worker) = running {
    WORKERS.with_borrow_mut(|workers| workers.entry(key).or_default().push(worker));
  }
}

fn stop_all(key: usize, limit: Duration) {
  let workers = WORKERS.with_borrow_mut(|workers| workers.remove(&key));
  let workers = workers.unwrap_or_default();
  for worker in &workers {
    (worker.stop)();
  }
  let deadline = Instant::now() + limit;
  for worker in workers {
    worker.join(deadline);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::Arc;
  use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
  use std::sync::mpsc::Sender;

  const NO_LIMIT: Duration = Duration::from_secs(600);

  /// A worker of the env `key`: its thread, what lets the FFmpeg call in progress return, and
  /// whether the thread was told to stop
  fn busy_worker(key: usize) -> (ThreadId, Sender<()>, Arc<AtomicBool>) {
    let (finish, call) = channel::<()>();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    let run = move || {
      let _ = call.recv();
    };
    let stop = Box::new(move || stop.store(true, SeqCst));
    let worker = EnvWorker::spawn("test", run, stop).unwrap();
    let id = worker.id();
    WORKERS.with_borrow_mut(|workers| workers.entry(key).or_default().push(worker));
    (id, finish, stopped)
  }

  fn workers(key: usize) -> usize {
    WORKERS.with_borrow(|workers| workers.get(&key).map_or(0, Vec::len))
  }

  #[test]
  fn close_waits_for_the_worker() {
    let (id, finish, _) = busy_worker(1);
    let finisher = std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(20));
      drop(finish);
    });
    join_of(1, id, Instant::now() + NO_LIMIT);
    assert_eq!(workers(1), 0);
    finisher.join().unwrap();
  }

  #[test]
  fn a_hanging_call_blocks_neither_close_nor_the_end_of_the_env() {
    let (id, finish, stopped) = busy_worker(1);
    let (_, finish_other, other_stopped) = busy_worker(1);
    let (_, _finish_env_2, env_2_stopped) = busy_worker(2);
    join_of(1, id, Instant::now());
    // The end of the env tries once more.
    assert_eq!(workers(1), 2);
    stop_all(1, Duration::from_millis(1));
    assert_eq!(workers(1), 0);
    assert!(stopped.load(SeqCst) && other_stopped.load(SeqCst));
    // Both calls were still in progress.
    assert!(finish.send(()).is_ok() && finish_other.send(()).is_ok());
    // Other envs of the thread go on.
    assert_eq!(workers(2), 1);
    assert!(!env_2_stopped.load(SeqCst));
  }

  #[test]
  fn the_end_of_the_env_waits_for_its_workers() {
    let (_, finish, _) = busy_worker(1);
    let done = Arc::new(AtomicBool::new(false));
    let done_first = done.clone();
    let finisher = std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(20));
      done_first.store(true, SeqCst);
      drop(finish);
    });
    stop_all(1, NO_LIMIT);
    assert!(done.load(SeqCst));
    finisher.join().unwrap();
  }

  #[test]
  fn a_worker_that_panics_counts_as_ended() {
    let worker = EnvWorker::spawn("test", || panic!("expected"), Box::new(|| {})).unwrap();
    assert!(worker.join(Instant::now() + NO_LIMIT).is_none());
  }

  #[test]
  fn register_env_only_adds_cleanup_hook_once_after_success() {
    let key = 42;
    let mut hooks = 0;
    assert!(
      register_env(key, || {
        hooks += 1;
        Err(Error::from_reason("hook failed"))
      })
      .is_err()
    );
    assert_eq!(hooks, 1);
    assert!(
      register_env(key, || {
        hooks += 1;
        Ok(())
      })
      .is_ok()
    );
    assert_eq!(hooks, 2);
    // Even if spawning fails right after, the next retry does not register another hook.
    assert!(
      register_env(key, || {
        hooks += 1;
        Ok(())
      })
      .is_ok()
    );
    assert_eq!(hooks, 2);
    stop_all(key, NO_LIMIT);
  }
}
