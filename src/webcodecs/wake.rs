//! Wakes the JS thread, from any thread.
//!
//! All codecs, demuxers and decoders of an env share one threadsafe function, made when the module
//! loads. With one for each of them:
//!
//! - It would keep the `AsyncLocalStorage` stores that were set when it was made. A store that
//!   refers to the codec could then never be collected, nor the codec.
//! - Node.js calls each up to 1000 times before the event loop goes on. Timers and I/O would stand
//!   still as long as the threads keep up with JS. Here others get their turn after [`TURN`].
//!
//! Those who have something to do take turns, one step each. Else a decoder with thousands of small
//! outputs would hold up all others.
//!
//! Those of napi-rs do not see to the end of the env, when Node.js closes them: Node.js 24 frees one
//! only after every owner released it, which napi-rs does not do any more then. Node.js 22 frees it
//! at once, and napi-rs does not notice that another thread is just using it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use napi::bindgen_prelude::*;
use napi::{check_status, sys};
use parking_lot::Mutex;

use super::codec_object::report;
use super::error::{error_value, failed, panic_payload_message, take_pending_exception};

/// How long callbacks run one after the other before the event loop goes on
const TURN: Duration = Duration::from_millis(10);

pub(crate) struct Wake {
  env: usize,
  work: Arc<Work>,
  steps: Arc<Steps>,
  /// Of the file that made it. The accessors of a second file of this package take the codec too, but
  /// have a `LOOPS` of their own.
  keep_loop_alive: fn(usize, u64, bool),
}

/// What is left to do for a [`Wake`]. Only changes under the lock of the queue, which it is in while
/// there is anything.
struct Work {
  id: u64,
  /// How often to run the closure
  runs: AtomicUsize,
  /// And whether to drop it then
  forget: AtomicBool,
}

enum Step {
  /// Run the closure of the [`Wake`] with this id
  Run(u64),
  /// Drop it
  Forget(u64),
}

/// What the JS thread has to do for the wakeups of an env
struct Steps(Mutex<StepQueue>);

struct StepQueue {
  /// In the order of their turns
  ready: VecDeque<Arc<Work>>,
  /// None once the env ends, when Node.js frees them
  functions: [Option<sys::napi_threadsafe_function>; 2],
  /// [`RUN`] was called and has not taken its step yet
  called: bool,
}

/// Takes one step, in a task of its own for JS
const RUN: usize = 0;
/// Runs after all calls of `RUN` that Node.js makes in a turn of the event loop
const TURN_OVER: usize = 1;

// SAFETY: any thread may call and release the functions. They are only used under the lock.
unsafe impl Send for StepQueue {}

/// What only the JS thread uses
struct EnvLoop {
  steps: Arc<Steps>,
  targets: HashMap<u64, Target>,
  /// How many of them keep the event loop alive
  busy: usize,
  /// When the first step of this turn began
  began: Option<Instant>,
  /// The next step waits for the next turn
  late: bool,
}

type Closure = Rc<dyn Fn(&Env)>;

struct Target {
  run: Closure,
  busy: bool,
}

thread_local! {
  /// By env. A thread can have more than one: each load of the module has its own.
  /// process.exit() ends the main thread without the end of its env. Then nobody drops the closures.
  static LOOPS: ManuallyDrop<RefCell<HashMap<usize, EnvLoop>>> = ManuallyDrop::default();
}

/// Runs when the module loads into an env. Before the hooks that were added earlier, the end of the
/// env drops the closures.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn follow_env(env: &Env) -> Result<()> {
  let key = env.raw() as usize;
  let steps = Arc::new(Steps(Mutex::new(StepQueue {
    ready: VecDeque::new(),
    functions: [None; 2],
    called: false,
  })));
  let this = EnvLoop {
    steps: steps.clone(),
    targets: HashMap::new(),
    busy: 0,
    began: None,
    late: false,
  };
  with_loops(|loops| loops.insert(key, this));
  let made = make_function(env, "webcodecs", run_step).and_then(|run| {
    steps.0.lock().functions[RUN] = Some(run);
    let turn_over = make_function(env, "webcodecsTurn", end_turn)?;
    steps.0.lock().functions[TURN_OVER] = Some(turn_over);
    // Node.js runs this before it frees the functions, also when it closed them already: a handle
    // of libuv is gone only after another turn of the event loop.
    env.add_env_cleanup_hook(key, end).map(|_| ())
  });
  made.inspect_err(|_| end(key))
}

fn with_loops<T>(run: impl FnOnce(&mut HashMap<usize, EnvLoop>) -> T) -> T {
  LOOPS.with(|loops| run(&mut loops.borrow_mut()))
}

fn end(key: usize) {
  let this = with_loops(|loops| {
    let this = loops.remove(&key);
    loops.shrink_to_fit();
    this
  });
  if let Some(this) = &this {
    let mut queue = this.steps.0.lock();
    queue.ready.clear();
    for function in queue.functions.iter_mut().filter_map(Option::take) {
      let mode = sys::ThreadsafeFunctionReleaseMode::release;
      unsafe { sys::napi_release_threadsafe_function(function, mode) };
    }
  }
}

#[cfg_attr(test, allow(dead_code))]
fn make_function(
  env: &Env,
  name: &str,
  on_call: unsafe extern "C" fn(sys::napi_env, sys::napi_value, *mut c_void, *mut c_void),
) -> Result<sys::napi_threadsafe_function> {
  let name = env.create_string(name)?;
  let mut function = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_create_threadsafe_function(
      env.raw(),
      ptr::null_mut(),
      ptr::null_mut(),
      name.raw(),
      0,
      1,
      ptr::null_mut(),
      None,
      ptr::null_mut(),
      Some(on_call),
      &mut function,
    )
  })?;
  unsafe { sys::napi_unref_threadsafe_function(env.raw(), function) };
  Ok(function)
}

impl Wake {
  /// Each call() runs `run` once, in a task of its own. JS thread
  pub(crate) fn new(env: &Env, run: impl Fn(&Env) + 'static) -> Result<Self> {
    // Not used again, so that no late step meets another closure
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Relaxed);
    let run: Closure = Rc::new(run);
    let env = env.raw() as usize;
    with_loops(|loops| {
      let this = loops.get_mut(&env);
      let this = this.ok_or_else(|| failed("The environment ends"))?;
      this.targets.insert(id, Target { run, busy: false });
      let work = Arc::new(Work {
        id,
        runs: AtomicUsize::new(0),
        forget: AtomicBool::new(false),
      });
      Ok(Self {
        env,
        work,
        steps: this.steps.clone(),
        keep_loop_alive,
      })
    })
  }

  /// Any thread
  pub(crate) fn call(&self) {
    self.steps.add(&self.work, |work| {
      work.runs.fetch_add(1, Relaxed);
    });
  }

  /// Whether it keeps the event loop alive. It does not in the beginning. JS thread
  pub(crate) fn keep_loop_alive(&self, busy: bool) {
    (self.keep_loop_alive)(self.env, self.work.id, busy);
  }
}

fn keep_loop_alive(env: usize, id: u64, busy: bool) {
  with_loops(|loops| {
    if let Some(this) = loops.get_mut(&env)
      && let Some(target) = this.targets.get_mut(&id)
      && target.busy != busy
    {
      target.busy = busy;
      this.count_busy(env, busy);
    }
  });
}

/// Runs `work` once the current task and its microtasks are over, and keeps the event loop alive until
/// then. Fake timers, which replace setImmediate() and its like, do not hold it back.
pub(crate) fn after_task(env: &Env, work: impl FnOnce(&Env) + 'static) -> Result<()> {
  let work = Cell::new(Some(work));
  let wake = Wake::new(env, move |env| {
    if let Some(work) = work.take() {
      work(env);
    }
  })?;
  wake.keep_loop_alive(true);
  // `wake` is forgotten in the step after this one.
  wake.call();
  Ok(())
}

/// Any thread. The closure is dropped on the JS thread, and not in a finalizer.
impl Drop for Wake {
  fn drop(&mut self) {
    self
      .steps
      .add(&self.work, |work| work.forget.store(true, Relaxed));
  }
}

impl Steps {
  fn add(&self, work: &Arc<Work>, more: impl FnOnce(&Work)) {
    let mut queue = self.0.lock();
    if queue.functions[RUN].is_some() {
      if !work.is_left() {
        queue.ready.push_back(work.clone());
      }
      more(work);
      if !queue.called {
        queue.call(RUN);
      }
    }
  }
}

impl Work {
  fn is_left(&self) -> bool {
    self.runs.load(Relaxed) > 0 || self.forget.load(Relaxed)
  }

  fn take(&self) -> Step {
    match self.runs.load(Relaxed) {
      0 => {
        self.forget.store(false, Relaxed);
        Step::Forget(self.id)
      }
      runs => {
        self.runs.store(runs - 1, Relaxed);
        Step::Run(self.id)
      }
    }
  }
}

impl StepQueue {
  /// The lock is held meanwhile, so the env does not end before this is over.
  fn call(&mut self, index: usize) {
    if let Some(function) = self.functions[index] {
      self.called |= index == RUN;
      let mode = sys::ThreadsafeFunctionCallMode::nonblocking;
      let status = unsafe { sys::napi_call_threadsafe_function(function, ptr::null_mut(), mode) };
      if status == sys::Status::napi_closing {
        // This gave it back.
        self.functions[index] = None;
      }
    }
  }

  fn next(&mut self) -> Option<Step> {
    self.called = false;
    let work = self.ready.pop_front()?;
    let step = work.take();
    if work.is_left() {
      self.ready.push_back(work);
    }
    // A call of the function does one step. When JS runs the event loop itself in that step, the next
    // call has to wait all the same: Node.js does not call a threadsafe function within itself.
    if !self.ready.is_empty() {
      self.call(RUN);
    }
    Some(step)
  }

  fn keep_alive(&self, env: usize, index: usize, alive: bool) {
    if let Some(function) = self.functions[index] {
      let env = env as sys::napi_env;
      unsafe {
        if alive {
          sys::napi_ref_threadsafe_function(env, function);
        } else {
          sys::napi_unref_threadsafe_function(env, function);
        }
      }
    }
  }
}

impl EnvLoop {
  fn count_busy(&mut self, env: usize, busy: bool) {
    let before = self.busy;
    self.busy = if busy { before + 1 } else { before - 1 };
    if before == 0 || self.busy == 0 {
      self.steps.0.lock().keep_alive(env, RUN, busy);
    }
  }

  /// The next closure, and whether to run it or only to drop it. The caller does that, because
  /// both can come back here.
  fn next(&mut self, env: usize) -> Option<(Closure, bool)> {
    let mut queue = self.steps.0.lock();
    match self.began {
      None => {
        self.began = Some(Instant::now());
        queue.call(TURN_OVER);
      }
      Some(began) if began.elapsed() >= TURN => {
        // `end_turn` calls `RUN` again. The process does not end before.
        self.late = true;
        queue.keep_alive(env, TURN_OVER, true);
        return None;
      }
      Some(_) => {}
    }
    let step = queue.next()?;
    drop(queue);
    match step {
      Step::Run(id) => Some((self.targets.get(&id)?.run.clone(), true)),
      Step::Forget(id) => {
        let target = self.targets.remove(&id)?;
        if target.busy {
          self.count_busy(env, false);
        }
        Some((target.run, false))
      }
    }
  }
}

unsafe extern "C" fn run_step(
  env: sys::napi_env,
  _function: sys::napi_value,
  _context: *mut c_void,
  _data: *mut c_void,
) {
  let key = env as usize;
  // None without an env, too: then this is one of the calls that are left at its end.
  let next = with_loops(|loops| loops.get_mut(&key)?.next(key));
  let Some((closure, wanted)) = next else {
    return;
  };
  let env = Env::from_raw(env);
  let ran = catch_unwind(AssertUnwindSafe(|| {
    if wanted {
      closure(&env);
    }
    drop(closure);
  }));
  // Node.js would only print a warning and drop it.
  if let Ok(Some(thrown)) = take_pending_exception(&env) {
    report(&env, thrown.raw());
  }
  if let Err(panic) = ran {
    let error = failed(panic_payload_message(&*panic));
    report(&env, error_value(&env, error));
  }
}

unsafe extern "C" fn end_turn(
  env: sys::napi_env,
  _function: sys::napi_value,
  _context: *mut c_void,
  _data: *mut c_void,
) {
  let key = env as usize;
  with_loops(|loops| {
    let Some(this) = loops.get_mut(&key) else {
      return;
    };
    this.began = None;
    if std::mem::take(&mut this.late) {
      let mut queue = this.steps.0.lock();
      queue.keep_alive(key, TURN_OVER, false);
      queue.call(RUN);
    }
  });
}
