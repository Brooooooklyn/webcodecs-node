//! What a demuxer is on the JS thread: its callbacks, and what keeps it alive.
//!
//! The callbacks are held like those of a codec (see `codec_object`): one that refers to its demuxer
//! is collected with it. While chunks are on their way to JS the demuxer is kept alive, so JS may
//! drop it right after demux().

use std::cell::{Cell, OnceCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi::{check_status, sys};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use super::callbacks::{Callback, Callbacks};
use super::codec_object::thrown_value;
use super::demuxer_base::{DemuxerChunk, DemuxerInner};
use super::error::{error_value, failed, type_error};
use super::external_memory::{ExternalMemory, Reporting};
use super::js_ref::JsRef;
use super::wake::Wake;
use super::webidl::{Dictionary, FromDictionary, dictionary_arguments, nullable};

/// The dictionary that every demuxer constructor takes.
pub struct DemuxerInit {
  video_output: Option<Callback>,
  audio_output: Option<Callback>,
  error: Callback,
}

impl FromDictionary<'_> for DemuxerInit {
  const NAME: &'static str = "DemuxerInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let callback = |value: Unknown| match value.get_type()? {
      ValueType::Function => {
        unsafe { value.cast::<Function<Unknown, UnknownReturnValue>>() }?.create_ref()
      }
      _ => Err(type_error("The provided value is not a function.")),
    };
    // Chunks without a callback are dropped
    let audio_output = init.get("audioOutput", nullable(callback))?;
    let error = init.require("error", callback)?;
    let video_output = init.get("videoOutput", nullable(callback))?;
    Ok(Self {
      video_output: video_output.flatten(),
      audio_output: audio_output.flatten(),
      error,
    })
  }
}

dictionary_arguments!(DemuxerInit);

const VIDEO_OUTPUT: u64 = 0;
const AUDIO_OUTPUT: u64 = 1;
const ERROR: u64 = 2;

/// Gets how the promise of an output callback was settled. An error: it was collected before that.
pub(crate) type PendingOutput = oneshot::Receiver<std::result::Result<(), Rejection>>;

/// The promise of an output callback was rejected. The process does not end before the error
/// callback knows and this is dropped, because nobody else learns of it.
pub(crate) struct Rejection {
  pub(crate) error: Error,
  _untold: Untold,
}

struct Untold(Arc<Calls>);

impl Drop for Untold {
  fn drop(&mut self) {
    self.0.add(Task::Told);
  }
}

/// Chunks that got to their output callbacks
#[derive(Default)]
pub(crate) struct PassedOn {
  pub(crate) count: u32,
  /// What the last callback still works on
  pub(crate) pending: Option<PendingOutput>,
}

/// What the JS thread has to do, and where the answer goes
enum Task {
  Output {
    chunk: DemuxerChunk,
    /// Of this one and those that may follow
    limit: u32,
    passed_on: PassedOn,
    done: oneshot::Sender<Result<PassedOn>>,
  },
  Error(String, oneshot::Sender<()>),
  /// Release `ExternalMemory` reported for `loadBuffer()` on the JS thread.
  /// `Some(generation)` only releases if no newer `loadBuffer()` has replaced it;
  /// `None` releases unconditionally after entering `Failed` / `Closed`.
  ReleaseInput(Option<u64>),
  /// Round-trip fence on the JS thread so earlier microtasks complete before callback delivery
  Fence(oneshot::Sender<()>),
  /// The end of an `Untold`
  Told,
  /// The end of a `Working`
  Rest,
}

/// Oldest first. None once the env is gone, or the demuxer.
type Tasks = Arc<Mutex<Option<VecDeque<Task>>>>;

/// Calls the callbacks, from any thread.
pub(crate) struct Calls {
  tasks: Tasks,
  /// It only keeps the process alive for an `Untold`.
  wake: Wake,
}

/// Keeps the demuxer from being collected.
pub(crate) struct Working(Arc<Calls>);

impl Drop for Working {
  fn drop(&mut self) {
    self.0.add(Task::Rest);
  }
}

impl Calls {
  fn add(&self, task: Task) {
    if let Some(tasks) = &mut *self.tasks.lock() {
      tasks.push_back(task);
      self.wake.call();
    }
  }

  /// Pass a chunk to its output callback and wait until that returns. As long as callbacks have
  /// nothing pending, chunks that were read ahead follow, up to `limit` in all.
  pub(crate) async fn output(&self, chunk: DemuxerChunk, limit: u32) -> Result<PassedOn> {
    let (done, result) = oneshot::channel();
    self.add(Task::Output {
      chunk,
      limit,
      passed_on: PassedOn::default(),
      done,
    });
    // No answer: the env has ended
    result
      .await
      .unwrap_or_else(|_| Err(failed("Demuxer is gone")))
  }

  /// Tell the error callback.
  pub(crate) async fn error(&self, error: &Error) {
    let (done, returned) = oneshot::channel();
    self.add(Task::Error(error.reason.clone(), done));
    let _ = returned.await;
  }

  /// Ask the JS thread to release `ExternalMemory` reported for `loadBuffer()`.
  pub(crate) fn release_input(&self, generation: Option<u64>) {
    self.add(Task::ReleaseInput(generation));
  }

  /// Wait for one JS-thread wakeup turn so any earlier settled promises have run their microtasks.
  pub(crate) async fn fence(&self) {
    let (done, arrived) = oneshot::channel();
    self.add(Task::Fence(done));
    let _ = arrived.await;
  }
}

/// Only the JS thread uses it.
pub(crate) struct DemuxerObject {
  /// The demuxer itself. A weak ref, and strong while there is a `Working`
  demuxer: JsRef,
  callbacks: Callbacks,
  tasks: Tasks,
  /// The bytes given to loadBuffer()
  input: Cell<ExternalMemory>,
  /// Monotonic counter so a failed load's release cannot clear a subsequent loadBuffer()
  input_generation: Cell<u64>,
  /// Weak: its `calls` own this object
  inner: OnceCell<Weak<DemuxerInner>>,
  /// How many `Untold` there are
  untold: Rc<Cell<usize>>,
}

impl DemuxerObject {
  /// `demuxer` is the object under construction. For what can run, see [`Callbacks::new`]
  pub(crate) fn new(
    env: &Env,
    demuxer: Object,
    class: &str,
    init: DemuxerInit,
  ) -> Result<(Rc<Self>, Calls)> {
    let tasks = Tasks::new(Mutex::new(Some(VecDeque::new())));
    let callbacks = [
      (VIDEO_OUTPUT, init.video_output.as_ref()),
      (AUDIO_OUTPUT, init.audio_output.as_ref()),
      (ERROR, Some(&init.error)),
    ];
    let callbacks = callbacks
      .into_iter()
      .filter_map(|(id, callback)| Some((id, callback?)));
    let object = Rc::new(Self {
      demuxer: JsRef::weak(env, demuxer.raw())?,
      callbacks: Callbacks::new(env, &demuxer, class, callbacks)?,
      tasks: tasks.clone(),
      input: Cell::default(),
      input_generation: Cell::new(0),
      inner: OnceCell::new(),
      untold: Rc::default(),
    });

    let side = object.clone();
    let wake = Wake::new(env, move |env| side.run_task(env))?;
    Ok((object, Calls { tasks, wake }))
  }

  pub(crate) fn set_inner(&self, inner: &Arc<DemuxerInner>) {
    let _ = self.inner.set(Arc::downgrade(inner));
  }

  /// Keep the demuxer alive until the result is dropped.
  pub(crate) fn work(&self, calls: Arc<Calls>) -> Working {
    self.demuxer.hold();
    Working(calls)
  }

  /// loadBuffer() copied so many bytes (or 0 to release).
  pub(crate) fn report_input(&self, bytes: usize) -> u64 {
    let generation = self.input_generation.get().wrapping_add(1);
    self.input_generation.set(generation);
    if bytes == 0 {
      self.input.take();
    } else {
      let input = ExternalMemory::default();
      input.report_open(bytes);
      self.input.set(input);
    }
    generation
  }

  /// No callback runs any more.
  pub(crate) fn close(&self, env: &Env) {
    self
      .input_generation
      .set(self.input_generation.get().wrapping_add(1));
    self.input.take();
    self.callbacks.release(env);
  }

  /// One task per wakeup: each callback is a task of its own to JS, with its microtasks.
  fn run_task(&self, env: &Env) {
    let task = self.tasks.lock().as_mut().and_then(VecDeque::pop_front);
    match task {
      Some(Task::Output {
        chunk,
        limit,
        mut passed_on,
        done,
      }) => {
        let result = self.output(env, chunk).and_then(|pending| {
          passed_on.count += 1;
          passed_on.pending = pending;
          let is_last = passed_on.pending.is_some() || passed_on.count >= limit;
          let inner = self
            .inner
            .get()
            .filter(|_| !is_last)
            .and_then(Weak::upgrade);
          // A way to the session's thread and back for each would take longer than all the rest.
          match inner.and_then(|inner| Some((inner.take_chunk()?, inner))) {
            Some((chunk, inner)) => chunk.map(|chunk| Some((chunk, inner))),
            None => Ok(None),
          }
        });
        match result {
          Ok(Some((chunk, inner))) => inner.calls.add(Task::Output {
            chunk,
            limit,
            passed_on,
            done,
          }),
          Ok(None) => drop(done.send(Ok(passed_on))),
          Err(error) => drop(done.send(Err(error))),
        }
      }
      Some(Task::Error(reason, done)) => {
        if let Some(callback) = self.callbacks.get(ERROR) {
          let error = error_value(env, failed(reason));
          self.callbacks.call(env, callback, &[error]);
        }
        let _ = done.send(());
      }
      Some(Task::ReleaseInput(generation)) => {
        if generation.is_none_or(|expected| expected == self.input_generation.get()) {
          self.input.take();
        }
      }
      Some(Task::Fence(done)) => {
        let _ = done.send(());
      }
      Some(Task::Told) => {
        self.untold.update(|untold| untold - 1);
        if self.untold.get() == 0
          && let Some(inner) = self.inner.get().and_then(Weak::upgrade)
        {
          inner.calls.wake.keep_loop_alive(false);
        }
      }
      Some(Task::Rest) => self.demuxer.let_go(),
      None => {}
    }
  }

  fn output(&self, env: &Env, chunk: DemuxerChunk) -> Result<Option<PendingOutput>> {
    let (id, kind) = match chunk {
      DemuxerChunk::Video(_) => (VIDEO_OUTPUT, "Video"),
      DemuxerChunk::Audio(_) => (AUDIO_OUTPUT, "Audio"),
    };
    let output_error =
      move |reason: &str| failed(format!("{kind} output callback failed: {reason}"));
    let Some(callback) = self.callbacks.get(id) else {
      return Ok(None);
    };
    let chunk = unsafe {
      match chunk {
        DemuxerChunk::Video(chunk) => ToNapiValue::to_napi_value(env.raw(), Reporting(chunk)),
        DemuxerChunk::Audio(chunk) => ToNapiValue::to_napi_value(env.raw(), Reporting(chunk)),
      }
    }?;
    // What it throws has gone to 'uncaughtException'
    let result = self.callbacks.call(env, callback, &[chunk]);
    let result = result.ok_or_else(|| output_error("it threw an exception"))?;

    let mut is_promise = false;
    check_status!(unsafe { sys::napi_is_promise(env.raw(), result, &mut is_promise) })?;
    if !is_promise {
      return Ok(None);
    }
    let (settled, pending) = oneshot::channel();
    let fulfilled = Rc::new(Cell::new(Some(settled)));
    let rejected = fulfilled.clone();
    let inner = self.inner.get().cloned();
    let untold = self.untold.clone();
    let promise = PromiseRaw::<UnknownReturnValue>::new(env.raw(), result);
    let watched = promise
      .then(move |_| {
        if let Some(settled) = fulfilled.take() {
          let _ = settled.send(Ok(()));
        }
        Ok(())
      })
      .and_then(|promise| {
        promise.catch(move |context: CallbackContext<Unknown>| {
          let inner = inner.as_ref().and_then(Weak::upgrade);
          if let Some((settled, inner)) = rejected.take().zip(inner) {
            let error = Error::from_unknown_without_coercion(context.value);
            untold.update(|untold| untold + 1);
            inner.calls.wake.keep_loop_alive(true);
            let _ = settled.send(Err(Rejection {
              error: output_error(&error.reason),
              _untold: Untold(inner.calls.clone()),
            }));
          }
          Ok(())
        })
      });
    match watched {
      Ok(_) => Ok(Some(pending)),
      Err(error) => {
        self.callbacks.report(env, thrown_value(env, error));
        Err(output_error("the then() of its promise threw an exception"))
      }
    }
  }
}

/// This can run in a finalizer, which must not touch JS objects.
impl Drop for DemuxerObject {
  fn drop(&mut self) {
    // Whoever waits for an answer gets none
    self.tasks.lock().take();
    // The demuxer's own `calls` keep this object, so there still is one only when the env ends. Its
    // session may wait for promises that nobody settles any more, and holds the whole input.
    if let Some(inner) = self.inner.get().and_then(Weak::upgrade) {
      inner.close();
    }
  }
}
