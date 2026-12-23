//! What VideoEncoder, VideoDecoder, AudioEncoder and AudioDecoder share: the queue of control
//! messages, the worker thread that runs them, flush(), reset() and close().
//!
//! Each class adds its checks and a [`CodecWork`], which drives FFmpeg. That lives on the worker
//! thread and not in the shared state, so the JS thread never waits for FFmpeg. close() and
//! reset() can run during any FFmpeg call, so every result is published through
//! `Worker::current()`, which refuses once they did.

use std::cell::RefCell;
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use crossbeam::channel::{self, Receiver, Sender};
use crossbeam::select;
use napi::bindgen_prelude::*;
use parking_lot::{Mutex, MutexGuard};

use super::CodecState;
use super::codec_epoch::{
  BufferedOutput, CancelToken, CodecEpoch, GatedOutput, call_output, gated_output,
};
use super::codec_object::{CodecInit, CodecObject, FlushHold};
use super::error::{
  DOMExceptionName, dom_exception_rejection_error, native_dom_exception_rejection_error,
  take_pending_exception, throw_invalid_state_error,
};
use super::event_target::CodecEventState;
use super::flush_tracker::{FlushAbort, FlushTracker};
use super::output_delivery::{DeliveryCompletion, OutputDelivery, WorkerGuard};
use super::promise_reject::reject_with_dom_exception_async;

/// The FFmpeg side of a codec, unconfigured by default. Every method adds what is finished to
/// `outputs`, also when it fails. An error message starts with the name of its DOMException, or
/// means an EncodingError.
pub(crate) trait CodecWork: Default + 'static {
  /// The class, for the log
  const NAME: &'static str;
  /// Why a flush fails that an earlier error cut short
  const FAILURE: &'static str;
  /// What configure() made of its config
  type Config: Send + 'static;
  /// An encode() or decode() call
  type Input: Send + 'static;

  /// Finishes all earlier input with the old config and takes the new one, or fails with the
  /// reason why that is not supported.
  fn configure(
    &mut self,
    config: std::result::Result<Self::Config, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String>;

  fn process(
    &mut self,
    input: Self::Input,
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String>;

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> std::result::Result<(), String>;
}

/// A NotSupportedError for [`CodecWork::configure`].
pub(crate) fn unsupported(reason: impl std::fmt::Display) -> String {
  format!("NotSupportedError: {reason}")
}

enum Command<W: CodecWork> {
  Configure(Box<std::result::Result<W::Config, String>>),
  Process(W::Input),
  /// Answered once everything before it is done
  Flush(Sender<Result<()>>),
}

/// What the JS thread and the worker share.
struct Shared {
  epoch: CodecEpoch,
  /// Carries outputs and errors to JS, in order
  callback: GatedOutput,
  /// Outputs sent through `callback`, awaited by flush()
  delivery: Arc<OutputDelivery>,
  /// Listeners and the queue size. Has its own lock, so that listeners never wait for the flushes.
  events: Arc<RwLock<CodecEventState>>,
  flushing: Mutex<Flushing>,
}

#[derive(Default)]
struct Flushing {
  /// Pending flushes, tracked independently for overlapping calls
  flushes: FlushTracker,
  /// Outputs of a pending flush, which delivers them right before it settles
  outputs: Vec<BufferedOutput>,
}

struct RunningWorker<W: CodecWork> {
  /// The microtasks that send commands hold it weakly, so close() can end the channel at once.
  sender: Arc<Sender<Command<W>>>,
  cancel: CancelToken,
  thread: JoinHandle<()>,
}

/// The JS side of a codec. Its state is what the specification makes it: configure() sets it to
/// "configured" also for a config that turns out not to be supported, and an error closes the
/// codec when its callback runs, not when the worker finds it.
pub(crate) struct Codec<W: CodecWork> {
  shared: Arc<Shared>,
  object: Arc<CodecObject>,
  /// Started by the first command, and again by the first one after reset()
  worker: RefCell<Option<RunningWorker<W>>>,
}

impl<W: CodecWork> Codec<W> {
  /// `this` is the object under construction.
  pub(crate) fn new(env: &Env, this: This, init: CodecInit) -> Result<Self> {
    let object = CodecObject::new(env, this.object, init)?;
    let epoch = CodecEpoch::default();
    let callback = gated_output(env, &object, &epoch)?;
    Ok(Self {
      shared: Arc::new(Shared {
        epoch,
        callback,
        delivery: OutputDelivery::new(env)?,
        events: Arc::default(),
        flushing: Mutex::default(),
      }),
      object,
      worker: RefCell::new(None),
    })
  }

  pub(crate) fn state(&self) -> CodecState {
    self.object.state()
  }

  pub(crate) fn queue_size(&self) -> Result<u32> {
    CodecEventState::visible_queue_size(&self.shared.events)
  }

  pub(crate) fn events(&self) -> &Arc<RwLock<CodecEventState>> {
    &self.shared.events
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
    self.enqueue(env, Command::Configure(Box::new(config)))?;
    self.object.configured();
    Ok(())
  }

  /// Queue an encode() or decode() call.
  pub(crate) fn process(&self, env: &Env, input: W::Input) -> Result<()> {
    CodecEventState::note_enqueue(&self.shared.events, env)?;
    self.enqueue(env, Command::Process(input))
  }

  /// Send a command to the worker from a microtask, so that commands keep the order of the calls
  /// that made them. close() and reset() drop those still waiting.
  fn enqueue(&self, env: &Env, command: Command<W>) -> Result<()> {
    let (sender, cancel) = self.worker()?;
    let sender = Arc::downgrade(&sender);
    PromiseRaw::resolve(env, ())?.then(move |_| {
      if !cancel.is_cancelled()
        && let Some(sender) = sender.upgrade()
      {
        let _ = sender.send(command);
      }
      Ok(())
    })?;
    self.object.command(env);
    Ok(())
  }

  /// The worker of the current generation, started if there is none.
  fn worker(&self) -> Result<(Arc<Sender<Command<W>>>, CancelToken)> {
    let mut slot = self.worker.borrow_mut();
    if slot.is_none() {
      let (sender, receiver) = channel::unbounded();
      let cancel = self.shared.epoch.token();
      let shared = self.shared.clone();
      let worker_cancel = cancel.clone();
      let guard = shared.delivery.worker_guard();
      let thread = std::thread::Builder::new()
        .name(W::NAME.to_owned())
        .spawn(move || {
          Worker::<W>::new(shared, worker_cancel).run(&receiver, &guard);
        })
        .map_err(|error| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to start the {} thread: {error}", W::NAME),
          )
        })?;
      *slot = Some(RunningWorker {
        sender: Arc::new(sender),
        cancel,
        thread,
      });
    }
    let worker = slot.as_ref().expect("started above");
    Ok((worker.sender.clone(), worker.cancel.clone()))
  }

  /// Returns a Promise, also when flush() is not allowed.
  ///
  /// Its resolver runs on the JS thread and looks at the abort flag after every output callback, so
  /// a reset() from one of them still rejects the flush.
  pub(crate) fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    let state = match self.state() {
      CodecState::Configured => None,
      CodecState::Unconfigured => Some("an unconfigured"),
      CodecState::Closed => Some("a closed"),
    };
    if let Some(state) = state {
      return reject_with_dom_exception_async(
        env,
        DOMExceptionName::InvalidStateError,
        &format!("Cannot flush {state} codec"),
      );
    }

    let abort = Arc::new(FlushAbort::default());
    let (sender, response) = channel::bounded::<Result<()>>(1);
    let id = self
      .shared
      .flushing
      .lock()
      .flushes
      .register(sender.clone(), abort.clone());
    if let Err(error) = self.enqueue(env, Command::Flush(sender)) {
      self.shared.flushing.lock().flushes.finish(id);
      return Err(error);
    }

    let shared = self.shared.clone();
    let object = FlushHold::new(&self.object);
    env.spawn_future_with_callback(
      async move {
        let result = spawn_blocking(move || {
          response
            .recv()
            .map_err(|_| Error::new(Status::GenericFailure, "Worker thread terminated"))?
        })
        .await
        .map_err(|error| Error::new(Status::GenericFailure, format!("Flush failed: {error}")))
        .flatten();
        Ok(result)
      },
      move |env, result| {
        let mut result = Some(result);
        let delivery = shared.delivery.clone();
        delivery.after_delivered(env, abort.clone(), move |env| {
          let Some(thrown) = shared.deliver_flush(env, &object, id, &abort) else {
            return Ok(DeliveryCompletion::Retry);
          };
          thrown?;
          // An abort wins over the answer of the worker
          if abort.is_aborted() {
            return Err(native_dom_exception_rejection_error(
              env,
              DOMExceptionName::AbortError,
              "The operation was aborted",
            )?);
          }
          match result.take() {
            Some(Err(error)) => Err(dom_exception_rejection_error(env, error)?),
            _ => Ok(DeliveryCompletion::Complete),
          }
        })
      },
    )
  }

  pub(crate) fn reset(&self, env: &Env) -> Result<()> {
    self.check_open(env, "reset")?;
    // Let the old worker finish on its own: an FFmpeg call in progress can take a while.
    drop(self.stop(env));
    self.object.reset(env);
    Ok(())
  }

  pub(crate) fn close(&self, env: &Env) -> Result<()> {
    self.check_open(env, "close")?;
    let thread = self.stop(env);
    self.object.close(env);
    // Wait for it, so that its FFmpeg state is gone before the next codec is made.
    if let Some(thread) = thread {
      let _ = thread.join();
    }
    Ok(())
  }

  /// Drop all work, outputs and errors so far. The worker finishes at most the FFmpeg call in
  /// progress. A dequeue event already scheduled still runs, as in Chrome (see
  /// `CodecEventState::clear_queue`).
  fn stop(&self, env: &Env) -> Option<JoinHandle<()>> {
    self.shared.epoch.advance();
    let worker = self.worker.borrow_mut().take();
    let mut flushing = self.shared.flushing.lock();
    // Also the flushes whose command never reached the worker
    flushing.flushes.abort_all();
    flushing.outputs.clear();
    drop(flushing);
    CodecEventState::clear_queue(&self.shared.events, env);
    worker.map(|worker| worker.thread)
  }
}

/// The garbage collector drops the codec on the JS thread, so do not wait for the worker: freeing
/// an encoder can take a while. It ends on its own, since dropping the slot closes its channel,
/// and until then it uses nothing that goes away: it owns the FFmpeg state, shares `Shared`, and a
/// ThreadsafeFunction refuses calls once its env is gone. The env itself waits for its workers
/// (see `output_delivery::WorkerGuard`).
impl<W: CodecWork> Drop for Codec<W> {
  fn drop(&mut self) {
    self.shared.epoch.advance();
  }
}

impl Shared {
  /// JS thread: call the output callback for the outputs a flush waited for. `None` when other
  /// outputs have to reach JS first.
  fn deliver_flush(
    &self,
    env: &Env,
    object: &CodecObject,
    id: u64,
    abort: &FlushAbort,
  ) -> Option<Result<()>> {
    let mut outputs = {
      let mut flushing = self.flushing.lock();
      // A failing worker moves the buffered outputs to `callback` under this lock, so the check and
      // the take below see the same state.
      if !abort.is_aborted() && !self.delivery.is_delivered() {
        return None;
      }
      flushing.flushes.begin_output_delivery(id);
      if abort.is_aborted() {
        Vec::new()
      } else {
        std::mem::take(&mut flushing.outputs)
      }
      .into_iter()
    };

    let mut result = Ok(());
    // A callback can call reset() or close()
    while !abort.is_aborted()
      && let Some(output) = outputs.next()
    {
      if let Err(error) = call_output(env, object, output) {
        result = Err(match take_pending_exception(env) {
          Ok(Some(exception)) => Error::from_unknown_without_coercion(exception),
          _ => error,
        });
        break;
      }
    }

    let mut flushing = self.flushing.lock();
    if result.is_err() && !abort.is_aborted() {
      let generation = self.epoch.current();
      self.epoch.recover_flush_outputs(
        &self.callback,
        generation,
        outputs.collect(),
        &self.delivery,
      );
      // This flush no longer keeps the codec alive for them
      object.hold(env);
      self
        .epoch
        .send_idle(&self.callback, generation, object.commands());
    }
    flushing.flushes.finish(id);
    Some(result)
  }
}

struct Worker<W> {
  shared: Arc<Shared>,
  cancel: CancelToken,
  /// Or the name of the error that closed the codec
  work: std::result::Result<W, DOMExceptionName>,
}

impl<W: CodecWork> Worker<W> {
  fn new(shared: Arc<Shared>, cancel: CancelToken) -> Self {
    Self {
      shared,
      cancel,
      work: Ok(W::default()),
    }
  }

  /// Ends when the codec is reset, closed or collected, or when its env ends.
  fn run(mut self, commands: &Receiver<Command<W>>, guard: &WorkerGuard) {
    let mut finished = 0;
    loop {
      let command = select! {
        recv(commands) -> command => command,
        recv(guard.stop()) -> _ => break,
      };
      let Ok(command) = command else {
        break;
      };
      if self.cancel.is_cancelled() || guard.is_stopped() {
        break;
      }
      match command {
        Command::Configure(config) => self.configure(*config),
        Command::Process(input) => self.process(input),
        Command::Flush(response) => {
          let result = self.flush();
          if let Err(flush) = self.cancel.defer_flush(response, result) {
            flush.send();
          }
        }
      }
      finished += 1;
      if commands.is_empty() {
        self
          .shared
          .epoch
          .send_idle(&self.shared.callback, self.cancel.generation(), finished);
      }
    }
  }

  /// The shared state, unless close() or reset() moved the codec past this worker.
  fn current(&self) -> Option<MutexGuard<'_, Flushing>> {
    let guard = self.shared.flushing.lock();
    (!self.cancel.is_cancelled()).then_some(guard)
  }

  fn configure(&mut self, config: std::result::Result<W::Config, String>) {
    let Ok(work) = &mut self.work else {
      return;
    };
    let mut outputs = Vec::new();
    let result = work.configure(config, &mut outputs);
    if let Some(flushing) = self.current() {
      self.deliver(flushing, outputs);
    }
    if let Err(message) = result {
      self.fail(message);
    }
  }

  fn process(&mut self, input: W::Input) {
    let Ok(work) = &mut self.work else {
      // Every item still queued is dropped the same way, so take them all now: one dequeue event,
      // as Chrome fires when it resets the queue.
      if let Some(_current) = self.current() {
        CodecEventState::dequeue_all(&self.shared.events);
      }
      return;
    };
    let mut outputs = Vec::new();
    let result = work.process(input, &mut outputs);
    if let Some(flushing) = self.current() {
      if result.is_ok() {
        CodecEventState::dequeue_one(&self.shared.events);
      }
      self.deliver(flushing, outputs);
    }
    if let Err(message) = result {
      self.fail(message);
    }
  }

  fn flush(&mut self) -> Result<()> {
    let error = |message| Err(Error::new(Status::GenericFailure, message));
    let work = match &mut self.work {
      Ok(work) => work,
      Err(name) => return error(format!("{}: {}", name.as_str(), W::FAILURE)),
    };
    let mut outputs = Vec::new();
    let result = work.flush(&mut outputs);
    // Always buffered: the flush delivers them right before it settles
    if let Some(mut flushing) = self.current() {
      flushing.outputs.extend(outputs);
    }
    if let Err(message) = result {
      self.fail(message.clone());
      return error(message);
    }
    Ok(())
  }

  /// Hand over outputs. While a flush is pending they join its batch.
  fn deliver(&self, mut flushing: MutexGuard<'_, Flushing>, outputs: Vec<BufferedOutput>) {
    if flushing.flushes.should_buffer_outputs() {
      flushing.outputs.extend(outputs);
      return;
    }
    for output in outputs {
      self.shared.epoch.send_output(
        &self.shared.callback,
        self.cancel.generation(),
        output,
        &self.shared.delivery,
      );
    }
  }

  /// An error closes the codec once its callback runs. The FFmpeg state goes now, and so does
  /// everything queued: as in Chrome, the queue is empty when the error callback runs, and one
  /// dequeue event follows for all of it.
  fn fail(&mut self, message: String) {
    self.work = Err(DOMExceptionName::from_error_message(&message));
    let Some(mut flushing) = self.current() else {
      return;
    };
    // Visible even if the JS callback fails
    tracing::warn!(target: "webcodecs", codec = W::NAME, error = message, "Codec error reported");
    let shared = &self.shared;
    for output in std::mem::take(&mut flushing.outputs) {
      shared.epoch.send_flush_output(
        &shared.callback,
        self.cancel.generation(),
        output,
        &shared.delivery,
      );
    }
    shared.epoch.send_error(
      &shared.callback,
      self.cancel.generation(),
      CodecEventState::track_error(&shared.events),
      message,
    );
    CodecEventState::dequeue_all(&shared.events);
  }
}
