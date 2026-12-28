//! The threads of JPEG XL pictures
//!
//! libjxl leaves the threads to its user: FFmpeg gives it those of libjxl's own thread pool
//! (`JxlThreadParallelRunner`, thread_parallel_runner.h). That pool throws a C++ exception when the
//! system has no thread left, as in a container that limits them, and nobody catches it: the
//! process ends. So FFmpeg gets this pool instead, which works with the threads that it gets, and
//! these can be none but the caller's.
//!
//! build.rs does not link libjxl's pool (jxl_threads). The functions that FFmpeg calls are at the end
//! of accessors.c.

use parking_lot::{Condvar, Mutex};
use std::ffi::{c_int, c_void};
use std::io;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{Builder, JoinHandle, available_parallelism};

/// JXL_PARALLEL_RET_SUCCESS and JXL_PARALLEL_RET_RUNNER_ERROR (parallel_runner.h)
const SUCCESS: c_int = 0;
const RUNNER_ERROR: c_int = -1;

/// JxlParallelRunInit: is told how many threads there can be, before the first task
type Init = unsafe extern "C" fn(opaque: *mut c_void, threads: usize) -> c_int;
/// JxlParallelRunFunction: one task, and the number of the thread that runs it
type Function = unsafe extern "C" fn(opaque: *mut c_void, task: u32, thread: usize);

/// What the threads work on
#[derive(Clone, Copy)]
struct Job {
  opaque: *mut c_void,
  function: Function,
  start: u32,
  end: u32,
  /// Actual number of threads working on this job (caller + spawned workers)
  threads: usize,
}

// SAFETY: libjxl lets every thread call `function` with `opaque`, until the run ends
unsafe impl Send for Job {}

#[derive(Default)]
struct State {
  job: Option<Job>,
  /// Counts the jobs, so that each thread takes a job once
  number: u64,
  /// The threads that did not finish the job yet
  working: usize,
  ended: bool,
}

#[derive(Default)]
struct Shared {
  state: Mutex<State>,
  /// There is a job, or the end
  start: Condvar,
  /// `working` is 0
  finished: Condvar,
  /// The first task of the job that no thread has
  next: AtomicU32,
}

impl Shared {
  /// Work on the job until it has no task left
  fn work(&self, job: Job, thread: usize) {
    let mut next = self.next.load(Ordering::Relaxed);
    while next < job.end {
      // Large pieces first, for few changes of `next`, and small ones at the end, so that all
      // threads finish at about the same time
      let piece = ((job.end - next) as usize / (job.threads * 4)).max(1) as u32;
      let end = next + piece;
      let taken = self
        .next
        .compare_exchange_weak(next, end, Ordering::Relaxed, Ordering::Relaxed);
      if let Err(changed) = taken {
        next = changed;
        continue;
      }
      for task in next..end {
        // SAFETY: `run` got the function for these tasks, and waits for the end of this
        unsafe { (job.function)(job.opaque, task, thread) };
      }
      next = self.next.load(Ordering::Relaxed);
    }
  }

  /// What a thread of the pool does
  fn serve(&self, thread: usize) {
    let mut seen = 0;
    loop {
      let job = {
        let mut state = self.state.lock();
        loop {
          if state.ended {
            return;
          }
          if let Some(job) = state.job.filter(|_| state.number != seen) {
            seen = state.number;
            break job;
          }
          self.start.wait(&mut state);
        }
      };
      self.work(job, thread);
      let mut state = self.state.lock();
      state.working -= 1;
      if state.working == 0 {
        self.finished.notify_one();
      }
    }
  }
}

type Spawn = fn(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>;

fn spawn(work: Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>> {
  Builder::new().name("jxl".into()).spawn(work)
}

/// The threads of one decoder. The caller of `run` is one of them, with the number 0.
struct Pool {
  shared: Arc<Shared>,
  /// How many threads may work, with the caller
  most: usize,
  spawn: Spawn,
  /// Started by the first run with more than one task
  others: Mutex<Option<Vec<JoinHandle<()>>>>,
  running: AtomicBool,
}

impl Pool {
  fn new(most: usize, spawn: Spawn) -> Self {
    Self {
      shared: Arc::default(),
      most: most.max(1),
      spawn,
      others: Mutex::new(None),
      running: AtomicBool::new(false),
    }
  }

  /// Starts the other threads, or fewer when the system has no more, and returns how many threads
  /// there are with the caller
  fn start(&self) -> usize {
    let mut others = self.others.lock();
    let others = others.get_or_insert_with(|| {
      let most = self.most;
      (1..most)
        .map_while(|thread| {
          let shared = self.shared.clone();
          (self.spawn)(Box::new(move || shared.serve(thread)))
            .inspect_err(|error| {
              tracing::debug!(target: "webcodecs", "JPEG XL: {thread} of {most} threads: {error}");
            })
            .ok()
        })
        .collect()
    });
    others.len() + 1
  }

  /// JxlParallelRunner
  ///
  /// # Safety
  /// `init` and `function` have to be functions for `opaque`, as parallel_runner.h describes them.
  unsafe fn run(
    &self,
    opaque: *mut c_void,
    init: Init,
    function: Function,
    start: u32,
    end: u32,
  ) -> c_int {
    if start > end {
      return RUNNER_ERROR;
    }
    if start == end {
      return SUCCESS;
    }
    // A task must not start another run
    if self.running.swap(true, Ordering::Acquire) {
      return RUNNER_ERROR;
    }
    let threads = if end - start == 1 { 1 } else { self.start() };
    // SAFETY: the caller's
    let ready = unsafe { init(opaque, threads) };
    if ready == SUCCESS {
      let job = Job {
        opaque,
        function,
        start,
        end,
        threads,
      };
      self.run_on(job);
    }
    self.running.store(false, Ordering::Release);
    ready
  }

  fn run_on(&self, job: Job) {
    let shared = &*self.shared;
    shared.next.store(job.start, Ordering::Relaxed);
    if job.threads > 1 {
      let mut state = shared.state.lock();
      state.job = Some(job);
      state.number += 1;
      state.working = job.threads - 1;
      drop(state);
      shared.start.notify_all();
    }
    shared.work(job, 0);
    if job.threads > 1 {
      let mut state = shared.state.lock();
      while state.working > 0 {
        shared.finished.wait(&mut state);
      }
      state.job = None;
    }
  }
}

impl Drop for Pool {
  fn drop(&mut self) {
    self.shared.state.lock().ended = true;
    self.shared.start.notify_all();
    for thread in self.others.get_mut().take().into_iter().flatten() {
      // It does not panic
      let _ = thread.join();
    }
  }
}

/// JxlThreadParallelRunner
///
/// # Safety
/// `pool` has to be null or from `webcodecs_jxl_threads_create`, and the rest as libjxl gives it.
#[unsafe(no_mangle)]
unsafe extern "C" fn webcodecs_jxl_threads_run(
  pool: *mut c_void,
  opaque: *mut c_void,
  init: Init,
  function: Function,
  start: u32,
  end: u32,
) -> c_int {
  // SAFETY: the caller's
  unsafe {
    match pool.cast::<Pool>().as_ref() {
      Some(pool) => pool.run(opaque, init, function, start, end),
      None => RUNNER_ERROR,
    }
  }
}

/// JxlThreadParallelRunnerCreate. 0 threads are the caller alone.
#[unsafe(no_mangle)]
extern "C" fn webcodecs_jxl_threads_create(threads: usize) -> *mut c_void {
  let cores = available_parallelism().map_or(1, NonZero::get);
  Box::into_raw(Box::new(Pool::new(threads.min(cores), spawn))).cast()
}

/// JxlThreadParallelRunnerDestroy
///
/// # Safety
/// `pool` has to be null or from `webcodecs_jxl_threads_create`, and is gone after this.
#[unsafe(no_mangle)]
unsafe extern "C" fn webcodecs_jxl_threads_destroy(pool: *mut c_void) {
  if !pool.is_null() {
    // SAFETY: the caller's
    drop(unsafe { Box::from_raw(pool.cast::<Pool>()) });
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::Cell;
  use std::ptr;
  use std::sync::atomic::AtomicUsize;
  use std::thread::{ThreadId, current};

  /// What `init` and the tasks of a run saw
  struct Seen {
    pool: Option<*const Pool>,
    threads: AtomicUsize,
    /// How often each task ran
    tasks: Vec<AtomicUsize>,
    /// Who worked, by number
    workers: Mutex<Vec<(usize, ThreadId)>>,
    nested: AtomicBool,
  }

  impl Seen {
    fn new(tasks: usize) -> Self {
      Self {
        pool: None,
        threads: AtomicUsize::new(0),
        tasks: (0..tasks).map(|_| AtomicUsize::new(0)).collect(),
        workers: Mutex::default(),
        nested: AtomicBool::new(false),
      }
    }

    fn check(&self, start: usize) {
      for (task, count) in self.tasks.iter().enumerate() {
        let expected = usize::from(task >= start);
        assert_eq!(count.load(Ordering::Relaxed), expected, "task {task}");
      }
    }
  }

  unsafe extern "C" fn init(opaque: *mut c_void, threads: usize) -> c_int {
    let seen = unsafe { &*opaque.cast::<Seen>() };
    assert_eq!(seen.threads.swap(threads, Ordering::Relaxed), 0);
    SUCCESS
  }

  unsafe extern "C" fn refuse(_opaque: *mut c_void, _threads: usize) -> c_int {
    7
  }

  unsafe extern "C" fn task(opaque: *mut c_void, task: u32, thread: usize) {
    let seen = unsafe { &*opaque.cast::<Seen>() };
    assert!(thread < seen.threads.load(Ordering::Relaxed));
    seen.tasks[task as usize].fetch_add(1, Ordering::Relaxed);
    let mut workers = seen.workers.lock();
    let worker = (thread, current().id());
    if !workers.contains(&worker) {
      workers.push(worker);
    }
    drop(workers);
    if let Some(pool) = seen.pool {
      let inner = unsafe { (*pool).run(opaque, init, self::task, 0, 1) };
      seen.nested.store(inner == RUNNER_ERROR, Ordering::Relaxed);
    }
  }

  fn run(pool: &Pool, seen: &Seen, start: u32) -> c_int {
    let end = seen.tasks.len() as u32;
    unsafe {
      pool.run(
        ptr::from_ref(seen).cast_mut().cast(),
        init,
        task,
        start,
        end,
      )
    }
  }

  #[test]
  fn every_task_runs_once() {
    for most in [0, 1, 2, 3, 8] {
      let pool = Pool::new(most, spawn);
      for round in 0..200 {
        let tasks = [0, 1, 2, 3, 7, 64, 1000][round % 7];
        let start = if tasks > 5 { 5 } else { 0 };
        let seen = Seen::new(tasks);
        assert_eq!(run(&pool, &seen, start as u32), SUCCESS);
        seen.check(start);
        let expected = match tasks {
          0 => 0,
          1 => 1,
          _ => most.max(1),
        };
        assert_eq!(seen.threads.load(Ordering::Relaxed), expected);
        // No two threads have the same number
        let mut numbers: Vec<_> = seen.workers.lock().iter().map(|(n, _)| *n).collect();
        numbers.sort();
        let count = numbers.len();
        numbers.dedup();
        assert_eq!(numbers.len(), count);
      }
    }
  }

  thread_local! {
    static LEFT: Cell<usize> = const { Cell::new(0) };
  }

  #[test]
  fn it_works_with_the_threads_that_it_gets() {
    fn spawn_few(work: Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>> {
      let left = LEFT.get();
      if left == 0 {
        return Err(io::ErrorKind::WouldBlock.into());
      }
      LEFT.set(left - 1);
      spawn(work)
    }
    for left in [0, 1, 2] {
      LEFT.set(left);
      let pool = Pool::new(8, spawn_few);
      for _ in 0..20 {
        let seen = Seen::new(100);
        assert_eq!(run(&pool, &seen, 0), SUCCESS);
        seen.check(0);
        assert_eq!(seen.threads.load(Ordering::Relaxed), left + 1);
      }
      // Verify the Job passed to workers carries the actual thread count (`others.len() + 1`),
      // not `most` (8).
      if left > 0 {
        unsafe extern "C" fn check_job_threads(opaque: *mut c_void, _task: u32, _thread: usize) {
          let (pool, expected) = unsafe { &*opaque.cast::<(&Pool, usize)>() };
          assert_eq!(pool.shared.state.lock().job.unwrap().threads, *expected);
        }
        unsafe extern "C" fn ok_init(_opaque: *mut c_void, _threads: usize) -> c_int {
          SUCCESS
        }
        let expected = (&pool, left + 1);
        let status = unsafe {
          pool.run(
            ptr::from_ref(&expected).cast_mut().cast(),
            ok_init,
            check_job_threads,
            0,
            32,
          )
        };
        assert_eq!(status, SUCCESS);
      }
    }
  }

  #[test]
  fn it_refuses_what_libjxl_must_not_ask_for() {
    let pool = Pool::new(4, spawn);
    let mut seen = Seen::new(1);
    let opaque = ptr::from_ref(&seen).cast_mut().cast();
    assert_eq!(unsafe { pool.run(opaque, init, task, 2, 1) }, RUNNER_ERROR);
    assert_eq!(unsafe { pool.run(opaque, refuse, task, 0, 1) }, 7);
    seen.check(1);
    // A run inside of a run
    seen.pool = Some(&pool);
    assert_eq!(run(&pool, &seen, 0), SUCCESS);
    seen.check(0);
    assert!(seen.nested.load(Ordering::Relaxed));
    // and the pool goes on
    let seen = Seen::new(10);
    assert_eq!(run(&pool, &seen, 0), SUCCESS);
    seen.check(0);
  }

  #[test]
  fn threads_start_with_the_first_run_that_needs_them() {
    let pool = Pool::new(3, spawn);
    assert_eq!(run(&pool, &Seen::new(1), 0), SUCCESS);
    assert!(pool.others.lock().is_none());
    assert_eq!(run(&pool, &Seen::new(2), 0), SUCCESS);
    assert_eq!(pool.others.lock().as_ref().unwrap().len(), 2);
  }
}
