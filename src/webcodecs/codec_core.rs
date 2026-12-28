//! What VideoEncoder, VideoDecoder, AudioEncoder and AudioDecoder share: the queue of control
//! messages, the worker thread that runs them, flush(), reset() and close().
//!
//! Each class adds its checks and a [`CodecWork`], which drives FFmpeg. That lives on the worker
//! thread and not in the shared state, so the JS thread never waits for FFmpeg. close() and
//! reset() can run during any FFmpeg call; `CodecQueue` then takes nothing more from the worker.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use napi::bindgen_prelude::*;

use super::CodecState;
use super::codec_object::{CodecInit, CodecObject, new_promise, reject, thrown_value, wake_js};
use super::codec_queue::{CodecQueue, Item, Output, Wakeups};
use super::env_workers;
use super::error::{
  abort_error, construct, dom_exception_for_rejection, env_ends, error_as_dom_exception,
  error_value, failed, invalid_state_error, panic_payload_message, take_pending_exception,
  throw_invalid_state_error, unless_env_ends,
};
use super::event_target::{
  AddEventListenerOptions, DispatchedEvent, EventHandler, EventListener, EventListenerOptions,
};
use super::wake::Wake;
use super::webidl::no_promise_when_env_ends;
use crate::codec::{CodecError, Sink};

/// How long close() waits for the FFmpeg call in progress, while JS stands still, and how long the
/// worker after a reset() does. A call that hangs is left alone.
const CALL_LIMIT: Duration = Duration::from_secs(1);

/// The FFmpeg side of a codec, unconfigured by default. Every method hands over what is finished
/// as it goes, also when it fails. An error message starts with the name of its DOMException, or
/// means an EncodingError.
pub(crate) trait CodecWork: Default + 'static {
  /// The class, for the log
  const NAME: &'static str;
  /// What configure() made of its config
  type Config: Send + 'static;
  /// An encode() or decode() call
  type Input: Send + 'static;

  /// About how many bytes a codec with this config keeps, for the garbage collector
  fn memory(config: &Self::Config) -> u64;

  /// Whether the config needs something that the state from before a reset() still holds
  fn is_exclusive(_config: &Self::Config) -> bool {
    false
  }

  /// Finishes all earlier input with the old config and takes the new one, or fails: see
  /// [`unsupported`] and [`not_opened`].
  fn configure(
    &mut self,
    config: std::result::Result<Self::Config, String>,
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String>;

  fn process(
    &mut self,
    input: Self::Input,
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String>;

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> std::result::Result<(), String>;
}

/// A NotSupportedError for [`CodecWork::configure`].
pub(crate) fn unsupported(reason: impl std::fmt::Display) -> String {
  format!("NotSupportedError: {reason}")
}

/// The error of [`CodecWork::configure`] for a codec that does not open. `explain` tells what is
/// wrong with the config. Too few threads or too little memory is not the fault of the config, and an
/// application that hears "not supported" does not try again.
pub(crate) fn not_opened(error: CodecError, explain: impl FnOnce(CodecError) -> String) -> String {
  if error.is_shortage() {
    return format!("OperationError: Failed to open the codec: {error}");
  }
  unsupported(explain(error))
}

enum Command<W: CodecWork> {
  Configure(Box<std::result::Result<W::Config, String>>),
  Process(W::Input),
  Flush,
}

type Queue<W> = Arc<CodecQueue<Command<W>>>;

#[derive(Clone, Copy)]
struct SpawnedWorker {
  generation: u64,
  id: ThreadId,
  env: usize,
  /// Of the module copy that spawned the worker, so `close()` from a duplicate `.node` copy in the
  /// same process still joins it in the spawning copy's `WORKERS` map.
  join: fn(usize, ThreadId, Instant),
}

/// The JS side of a codec. Its state is what the specification makes it: configure() sets it to
/// "configured" also for a config that turns out not to be supported, and an error closes the
/// codec when its callback runs, not when the worker finds it.
pub(crate) struct Codec<W: CodecWork> {
  js: JsSide<W>,
  wake: Arc<Wake>,
  /// Started by the first command, and again by the first one after reset(). Until then, the old one
  worker: Cell<Option<SpawnedWorker>>,
}

impl<W: CodecWork> Codec<W> {
  /// `this` is the object under construction.
  pub(crate) fn new(env: &Env, this: This, init: CodecInit) -> Result<Self> {
    construct(env, || Self::make(env, this, init))
  }

  fn make(env: &Env, this: This, init: CodecInit) -> Result<Self> {
    let js = JsSide {
      queue: Queue::<W>::default(),
      object: CodecObject::new(env, this.object, W::NAME, init)?,
      releasing: Rc::default(),
    };
    let side = js.clone();
    let wake = Wake::new(env, move |env| side.deliver(env))?;
    let wake = Arc::new(wake);
    js.object.set_wake(&wake);
    Ok(Self {
      js,
      wake,
      worker: Cell::default(),
    })
  }

  pub(crate) fn state(&self) -> CodecState {
    self.js.object.state()
  }

  pub(crate) fn queue_size(&self) -> u32 {
    self.js.object.visible_size(self.js.queue.size())
  }

  /// Throws an InvalidStateError when the codec is closed.
  pub(crate) fn check_open(&self, env: &Env, method: &str) -> Result<()> {
    if self.state() == CodecState::Closed {
      return throw_invalid_state_error(env, &format!("Cannot {method} a closed codec"));
    }
    Ok(())
  }

  /// Throws an InvalidStateError unless the codec is configured.
  pub(crate) fn check_configured(&self, env: &Env, method: &str) -> Result<()> {
    let state = match self.state() {
      CodecState::Configured => return Ok(()),
      CodecState::Unconfigured => "an unconfigured",
      CodecState::Closed => "a closed",
    };
    throw_invalid_state_error(env, &format!("Cannot {method} with {state} codec"))
  }

  /// Queue a configure() call. `Err` is why the config is not supported, which like Chrome only
  /// shows after the outputs of the calls before.
  pub(crate) fn configure(
    &self,
    env: &Env,
    config: std::result::Result<W::Config, String>,
  ) -> Result<()> {
    let memory = config.as_ref().map_or(0, W::memory);
    self.add(env, Command::Configure(Box::new(config)))?;
    self.js.object.set_state(CodecState::Configured);
    self.js.object.keeps(memory);
    self.release(env);
    Ok(())
  }

  /// Queue an encode() or decode() call.
  pub(crate) fn process(&self, env: &Env, input: W::Input) -> Result<()> {
    self.add(env, Command::Process(input))?;
    self.js.object.resize(|size| size + 1);
    self.release(env);
    Ok(())
  }

  /// Add a command for the worker, which gets it by `release`. Runs no user JS.
  fn add(&self, env: &Env, command: Command<W>) -> Result<()> {
    let generation = self.js.queue.generation();
    if self
      .worker
      .get()
      .is_none_or(|worker| worker.generation != generation)
    {
      let id = self.start_worker(env, generation)?;
      self.worker.set(Some(SpawnedWorker {
        generation,
        id,
        env: env.raw() as usize,
        join: env_workers::join_of,
      }));
    }
    let counts = matches!(command, Command::Process(_));
    self.js.queue.add(command, counts);
    Ok(())
  }

  /// Let the worker take the commands from a microtask on, so that close() and reset() drop the
  /// work of the calls right before them. Making a promise can run user JS (async_hooks), which
  /// can call back into the codec, so this comes last. Also schedules `self.wake` as a macrotask
  /// fallback so a no-op `Promise.prototype.then` shim (installed before or after import) cannot
  /// permanently stall the queue.
  fn release(&self, env: &Env) {
    if !self.js.releasing.replace(true) {
      let queue = self.js.queue.clone();
      let releasing = self.js.releasing.clone();
      let release = move || {
        if releasing.replace(false) {
          queue.release();
        }
      };
      let microtask = release.clone();
      let scheduled = PromiseRaw::resolve(env, ()).and_then(|promise| {
        promise.then(move |_| {
          microtask();
          Ok(())
        })
      });
      if scheduled.is_err() {
        let _ = take_pending_exception(env);
        release();
      } else {
        self.wake.call();
      }
    }
    self.js.keep_alive();
  }

  fn start_worker(&self, env: &Env, generation: u64) -> Result<ThreadId> {
    let wake = self.wake.clone();
    let worker = Worker::<W, _> {
      generation,
      queue: self.js.queue.clone(),
      wake: move |wakeups| wake_js(&wake, wakeups),
    };
    let queue = self.js.queue.clone();
    env_workers::spawn(
      env,
      W::NAME,
      move || worker.run(),
      move || {
        let _ = queue.clear();
      },
    )
  }

  /// Returns a Promise, also when flush() is not allowed.
  pub(crate) fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    no_promise_when_env_ends(env, self.start_flush(env))
  }

  fn start_flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    // Before the state is read, as this can run user JS (see `release`)
    let (flush, promise) = new_promise(env)?;
    let error = match self.state() {
      CodecState::Configured => match self.add(env, Command::Flush) {
        Ok(()) => {
          self.js.object.add_flush(flush);
          self.release(env);
          return Ok(promise);
        }
        Err(error) => error,
      },
      CodecState::Unconfigured => invalid_state_error("Cannot flush an unconfigured codec"),
      CodecState::Closed => invalid_state_error("Cannot flush a closed codec"),
    };
    let fallback = Error::from_reason(error.reason.clone());
    let reason = match dom_exception_for_rejection(env, error) {
      Ok(exception) => exception.raw(),
      Err(_) => error_value(env, fallback),
    };
    reject(env, [flush], reason);
    if env_ends(env) {
      return Err(failed("The environment ends"));
    }
    Ok(promise)
  }

  pub(crate) fn reset(&self, env: &Env) -> Result<()> {
    self.check_open(env, "reset")?;
    // The worker finishes on its own: an FFmpeg call in progress can take a while.
    self.js.stop();
    self.js.object.set_state(CodecState::Unconfigured);
    self.js.abort_flushes(env)
  }

  pub(crate) fn close(&self, env: &Env) -> Result<()> {
    self.check_open(env, "close")?;
    self.js.stop();
    self.js.object.close(env);
    // So that the FFmpeg state is gone before the next codec is made, also that from before a reset()
    let deadline = Instant::now() + CALL_LIMIT;
    self.js.queue.wait_until_left(CALL_LIMIT);
    if let Some(worker) = self.worker.take() {
      (worker.join)(worker.env, worker.id, deadline);
    }
    self.js.abort_flushes(env)
  }

  pub(crate) fn add_event_listener(
    &self,
    env: &Env,
    event_type: String,
    callback: EventListener,
    options: AddEventListenerOptions,
  ) -> Result<()> {
    if let Some(codec) = self.js.object.codec(env) {
      let listeners = &self.js.object.listeners;
      let added = listeners.add(env, codec, event_type, callback, options);
      unless_env_ends(env, added, || ())?;
    }
    self.js.keep_alive();
    Ok(())
  }

  pub(crate) fn remove_event_listener(
    &self,
    env: &Env,
    event_type: &str,
    callback: EventListener,
    options: EventListenerOptions,
  ) {
    let listeners = &self.js.object.listeners;
    listeners.remove(env, event_type, callback, options);
    self.js.keep_alive();
  }

  pub(crate) fn set_ondequeue(&self, env: &Env, handler: EventHandler) -> Result<()> {
    if let Some(codec) = self.js.object.codec(env) {
      let listeners = &self.js.object.listeners;
      let set = listeners.set_ondequeue(env, codec, handler);
      unless_env_ends(env, set, || ())?;
    }
    self.js.keep_alive();
    Ok(())
  }

  pub(crate) fn ondequeue(&self, env: &Env) -> Option<Unknown<'static>> {
    self.js.object.listeners.ondequeue(env)
  }

  pub(crate) fn dispatch_event(&self, env: &Env, event: DispatchedEvent) -> Result<bool> {
    self.js.object.dispatch(env, &event);
    self.js.keep_alive();
    unless_env_ends(env, event.is_not_canceled(), || true)
  }
}

/// The garbage collector drops the codec on the JS thread, so do not wait for the worker: freeing
/// an encoder can take a while. It ends on its own, and until then it uses nothing that goes away:
/// it owns the FFmpeg state, and a [`Wake`] does nothing once its env is gone. The env
/// itself waits for its workers.
impl<W: CodecWork> Drop for Codec<W> {
  fn drop(&mut self) {
    let _ = self.js.queue.clear();
    self.js.object.keeps(0);
  }
}

/// What a codec shares with the callback that brings the worker's items to JS
struct JsSide<W: CodecWork> {
  queue: Queue<W>,
  object: Rc<CodecObject>,
  /// A microtask (with macrotask fallback on `Wake`) is on its way to release queued commands
  releasing: Rc<Cell<bool>>,
}

impl<W: CodecWork> Clone for JsSide<W> {
  fn clone(&self) -> Self {
    Self {
      queue: self.queue.clone(),
      object: self.object.clone(),
      releasing: self.releasing.clone(),
    }
  }
}

/// Ensures `output_done` runs even if delivering an output panics (caught by `wake::run_step`),
/// so backpressure cannot wedge.
struct OutputDone<'a, C> {
  queue: &'a CodecQueue<C>,
  generation: u64,
  bytes: usize,
}

impl<C> Drop for OutputDone<'_, C> {
  fn drop(&mut self) {
    self.queue.output_done(self.generation, self.bytes);
  }
}

impl<W: CodecWork> JsSide<W> {
  /// One wakeup brings one item.
  fn deliver(&self, env: &Env) {
    if self.releasing.replace(false) {
      self.queue.release();
    }
    if let Some(next) = self.queue.next() {
      match next.item {
        Item::Output(output) => {
          let bytes = output.bytes();
          let _done = OutputDone {
            queue: &self.queue,
            generation: next.generation,
            bytes,
          };
          self.object.output(env, output);
        }
        Item::Dequeue => self.object.dequeue(env, next.size),
        Item::Flushed => self.object.resolve_flush(env),
        Item::Error(message) => self.fail(env, next.generation, message),
      }
    }
    self.keep_alive();
  }

  /// An error closes the codec: as in Chrome the queue is empty when the error callback runs, and
  /// one dequeue event follows for all of it. Pending flushes reject with the same exception.
  fn fail(&self, env: &Env, generation: u64, message: String) {
    // Visible even if the JS callback fails
    tracing::warn!(target: "webcodecs", codec = W::NAME, error = message, "Codec error reported");
    let error = Error::from_reason(message);
    // Runs page code if that replaced the global DOMException. It can call reset() or close().
    let error = error_as_dom_exception(env, error).map_err(|error| thrown_value(env, error));
    if self.queue.generation() != generation {
      if let Err(thrown) = error {
        self.object.report(env, thrown);
      }
      return;
    }
    self.stop();
    let callback = self.object.close(env);
    let flushes = self.object.take_flushes();
    match error {
      Ok(error) => {
        reject(env, flushes, error.raw());
        if let Some(callback) = callback {
          self.object.error(env, callback, error.raw());
        }
      }
      Err(thrown) => {
        reject(env, flushes, thrown);
        self.object.report(env, thrown);
      }
    }
  }

  /// Drop all work, outputs and errors so far. The worker finishes at most the FFmpeg call in
  /// progress. A dequeue event already scheduled still runs, as in Chrome.
  fn stop(&self) {
    self.object.wake(self.queue.clear());
    self.object.resize(|_| 0);
    self.object.keeps(0);
  }

  /// close() and reset() abort the pending flushes.
  fn abort_flushes(&self, env: &Env) -> Result<()> {
    // Page code that replaced the global DOMException runs here and can call flush() again.
    let flushes = self.object.take_flushes();
    let result = if !flushes.is_empty() {
      let aborted = abort_error("The operation was aborted");
      let fallback = Error::from_reason(aborted.reason.clone());
      match dom_exception_for_rejection(env, aborted) {
        Ok(error) => {
          reject(env, flushes, error.raw());
          Ok(())
        }
        Err(error) => {
          reject(env, flushes, error_value(env, fallback));
          Err(error)
        }
      }
    } else {
      Ok(())
    };
    self.keep_alive();
    unless_env_ends(env, result, || ())
  }

  /// Runs after everything that changes what the codec has to do or who listens.
  fn keep_alive(&self) {
    let listening = self.object.listeners.hears_dequeue();
    self.object.wake(self.queue.set_listening(listening));
    self.object.keep_alive(self.queue.is_busy());
  }
}

/// A worker thread. It ends when its generation is over: the codec was reset, closed or collected,
/// or its env ended. It also ends when the codec fails, which leaves nothing for it to do.
struct Worker<W: CodecWork, F> {
  generation: u64,
  queue: Queue<W>,
  wake: F,
}

impl<W: CodecWork, F: Fn(Wakeups)> Worker<W, F> {
  /// A panic is an error of the codec like any other.
  fn run(&self) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.work())) {
      let reason = panic_payload_message(panic.as_ref());
      let message = format!("The {} thread panicked: {reason}", W::NAME);
      self.send(false, Some(Item::Error(message)));
    }
  }

  fn work(&self) {
    let Some(_entered) = self.queue.enter(self.generation, CALL_LIMIT) else {
      return;
    };
    let mut work = W::default();
    while let Some(command) = self.queue.take(self.generation) {
      let mut outputs = Outputs {
        worker: self,
        dequeue: matches!(command, Command::Process(_)),
      };
      let mut done = None;
      let result = match command {
        Command::Configure(config) => {
          if (*config).as_ref().is_ok_and(W::is_exclusive) {
            self.queue.wait_for_earlier(self.generation, CALL_LIMIT);
          }
          work.configure(*config, &mut outputs)
        }
        Command::Process(input) => work.process(input, &mut outputs),
        Command::Flush => {
          done = Some(Item::Flushed);
          work.flush(&mut outputs)
        }
      };
      if let Err(message) = result {
        // Its memory is free when JS learns of the error.
        drop(work);
        self.send(outputs.dequeue, Some(Item::Error(message)));
        return;
      }
      self.send(outputs.dequeue, done);
      (self.wake)(self.queue.finish(self.generation));
    }
  }

  fn send(&self, dequeued: bool, item: Option<Item>) {
    (self.wake)(self.queue.send(self.generation, dequeued, item));
  }
}

/// Sends the outputs of a command to JS.
struct Outputs<'a, W: CodecWork, F> {
  worker: &'a Worker<W, F>,
  /// The command still counts in the queue size. It leaves the queue before its first output, as
  /// programs look at the size in the output callback.
  dequeue: bool,
}

impl<W: CodecWork, F: Fn(Wakeups)> Sink<Output> for Outputs<'_, W, F> {
  fn push(&mut self, output: Output) {
    let dequeued = std::mem::take(&mut self.dequeue);
    self.worker.send(dequeued, Some(Item::Output(output)));
  }
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicU32, Ordering};
  use std::sync::mpsc::{Receiver, Sender, channel};

  use super::*;
  use crate::ffi::FFmpegError;
  use crate::ffi::error::{AVERROR_EAGAIN, AVERROR_EINVAL, AVERROR_ENOMEM};

  #[test]
  fn a_shortage_is_no_fault_of_the_config() {
    let name = |error| {
      let message = not_opened(error, |_| "the config is wrong".into());
      message.split_once(':').unwrap().0.to_owned()
    };
    let ffmpeg = |code| CodecError::from(FFmpegError::from_code(code));
    // Of pthread_create()
    assert_eq!(name(ffmpeg(AVERROR_EAGAIN)), "OperationError");
    assert_eq!(name(ffmpeg(AVERROR_ENOMEM)), "OperationError");
    assert_eq!(
      name(CodecError::AllocationFailed("AVFrame")),
      "OperationError"
    );
    assert_eq!(name(ffmpeg(AVERROR_EINVAL)), "NotSupportedError");
    assert_eq!(
      name(CodecError::CodecNotFound("libopus".into())),
      "NotSupportedError"
    );
  }

  #[derive(Default)]
  struct Fails;

  impl CodecWork for Fails {
    const NAME: &'static str = "Test";
    type Config = ();
    type Input = &'static str;

    fn memory(_config: &()) -> u64 {
      0
    }

    fn configure(
      &mut self,
      _config: std::result::Result<(), String>,
      _outputs: &mut dyn Sink<Output>,
    ) -> std::result::Result<(), String> {
      Ok(())
    }

    fn process(
      &mut self,
      input: &'static str,
      outputs: &mut dyn Sink<Output>,
    ) -> std::result::Result<(), String> {
      outputs.push(Output::new(1, ()));
      match input {
        "fine" => Ok(()),
        "error" => Err("OperationError: wrong input".into()),
        _ => panic!("no {input}"),
      }
    }

    fn flush(&mut self, _outputs: &mut dyn Sink<Output>) -> std::result::Result<(), String> {
      Ok(())
    }
  }

  /// What JS gets of these inputs and a flush
  fn items(inputs: &[&'static str]) -> Vec<String> {
    let queue = Queue::<Fails>::default();
    for input in inputs {
      queue.add(Command::Process(*input), true);
    }
    queue.add(Command::Flush, false);
    queue.release();
    Worker {
      generation: 0,
      queue: queue.clone(),
      wake: |_| {},
    }
    .run();
    std::iter::from_fn(|| queue.next())
      .map(|next| match next.item {
        Item::Output(_) => "output".into(),
        Item::Dequeue => "dequeue".into(),
        Item::Flushed => "flushed".into(),
        Item::Error(message) => message,
      })
      .collect()
  }

  #[test]
  fn the_worker_ends_with_an_error() {
    let error = "OperationError: wrong input";
    assert_eq!(
      items(&["fine", "error", "fine"]),
      ["output", "output", error]
    );
  }

  /// Its state takes one of the counted slots.
  #[derive(Default)]
  struct TakesSlot(Option<Arc<AtomicU32>>);

  struct SlotConfig {
    taken: Arc<AtomicU32>,
    is_exclusive: bool,
    fails: bool,
  }

  impl CodecWork for TakesSlot {
    const NAME: &'static str = "Test";
    type Config = SlotConfig;
    /// Tells that the call began, and waits for its end.
    type Input = (Sender<()>, Receiver<()>);

    fn memory(_config: &SlotConfig) -> u64 {
      0
    }

    fn is_exclusive(config: &SlotConfig) -> bool {
      config.is_exclusive
    }

    fn configure(
      &mut self,
      config: std::result::Result<SlotConfig, String>,
      _outputs: &mut dyn Sink<Output>,
    ) -> std::result::Result<(), String> {
      let config = config?;
      let before = config.taken.fetch_add(1, Ordering::SeqCst);
      self.0 = Some(config.taken);
      match config.fails {
        true => Err(format!("OperationError: {before} taken")),
        false => Ok(()),
      }
    }

    fn process(
      &mut self,
      (began, end): (Sender<()>, Receiver<()>),
      _outputs: &mut dyn Sink<Output>,
    ) -> std::result::Result<(), String> {
      began.send(()).unwrap();
      let _ = end.recv();
      Ok(())
    }

    fn flush(&mut self, _outputs: &mut dyn Sink<Output>) -> std::result::Result<(), String> {
      Ok(())
    }
  }

  impl Drop for TakesSlot {
    fn drop(&mut self) {
      if let Some(taken) = &self.0 {
        taken.fetch_sub(1, Ordering::SeqCst);
      }
    }
  }

  #[test]
  fn after_a_reset_only_an_exclusive_config_waits_for_the_old_state() {
    for (is_exclusive, expected) in [(false, "1 taken"), (true, "0 taken")] {
      let taken = Arc::new(AtomicU32::new(0));
      let queue = Queue::<TakesSlot>::default();
      let configure = |is_exclusive, fails| {
        let config = SlotConfig {
          taken: taken.clone(),
          is_exclusive,
          fails,
        };
        queue.add(Command::Configure(Box::new(Ok(config))), false);
      };
      let start = |generation| {
        queue.release();
        let worker = Worker {
          generation,
          queue: queue.clone(),
          wake: |_| {},
        };
        std::thread::spawn(move || worker.run())
      };

      let (tell, began) = channel();
      let (finish, end) = channel();
      configure(false, false);
      queue.add(Command::Process((tell, end)), false);
      let old = start(0);
      began.recv().unwrap();
      let _ = queue.clear();
      configure(is_exclusive, true);
      let new = start(1);
      if is_exclusive {
        // It does not get further, however long the call of the old one takes.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!new.is_finished());
        finish.send(()).unwrap();
        new.join().unwrap();
      } else {
        new.join().unwrap();
        finish.send(()).unwrap();
      }
      old.join().unwrap();
      let Some(Item::Error(error)) = queue.next().map(|next| next.item) else {
        panic!("no error");
      };
      assert_eq!(error, format!("OperationError: {expected}"));
      assert_eq!(taken.load(Ordering::SeqCst), 0);
    }
  }

  #[test]
  fn a_panic_is_an_error_of_the_codec() {
    let error = "The Test thread panicked: no luck";
    assert_eq!(
      items(&["fine", "luck", "fine"]),
      ["output", "output", error]
    );
  }

  #[test]
  fn output_done_guard_releases_backpressure_on_unwind() {
    let queue = Arc::new(CodecQueue::<u32>::default());
    queue.add(0, true);
    queue.add(1, true);
    queue.release();
    assert_eq!(queue.take(0), Some(0));
    const LARGE: usize = 32 << 20;
    for _ in 0..4 {
      let _ = queue.send(0, false, Some(Item::Output(Output::new(LARGE, ()))));
    }
    let worker_queue = queue.clone();
    let worker = std::thread::spawn(move || worker_queue.take(0));
    let next = queue.next().unwrap();
    let Item::Output(output) = next.item else {
      panic!("expected output");
    };
    let unwound = catch_unwind(AssertUnwindSafe(|| {
      let _done = OutputDone {
        queue: &queue,
        generation: next.generation,
        bytes: output.bytes(),
      };
      panic!("simulated delivery panic");
    }));
    assert!(unwound.is_err());
    // Dropping `_done` during unwind decremented waiting_outputs and unblocked the worker.
    assert_eq!(worker.join().unwrap(), Some(1));
  }
}
