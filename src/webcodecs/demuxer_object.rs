//! What a demuxer is on the JS thread: its callbacks, and what keeps it alive.
//!
//! The callbacks are held like those of a codec (see `codec_object`): one that refers to its demuxer
//! is collected with it. While chunks are on their way to JS the demuxer is kept alive, so JS may
//! drop it right after demux().

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunctionCallMode, UnknownReturnValue};
use napi::{JsError, check_status, sys};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use super::codec_object::{Wake, call, report, thrown_value};
use super::demuxer_base::{DemuxerChunk, DemuxerInner};
use super::error::{failed, type_error};
use super::event_target::{HolderRef, anchor_callback, link_holder, release_callback, upgrade_ref};
use super::external_memory::{ExternalMemory, Reporting};
use super::webidl::{Dictionary, FromDictionary, dictionary_arguments, nullable};

type Callback = FunctionRef<Unknown<'static>, UnknownReturnValue>;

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

/// Weak refs that the anchor store keeps alive (see `event_target::AnchorStore`)
struct Callbacks {
  holder: HolderRef,
  refs: Vec<(u64, usize)>,
}

/// Gets how the promise of an output callback was settled. An error: it was collected before that.
pub(crate) type PendingOutput = oneshot::Receiver<Result<()>>;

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
  /// The end of a `Working`
  Rest,
}

/// Oldest first. None once the env is gone, or the demuxer.
type Tasks = Arc<Mutex<Option<VecDeque<Task>>>>;

/// Calls the callbacks, from any thread.
pub(crate) struct Calls {
  tasks: Tasks,
  /// It does not keep the process alive.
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
      self.wake.call((), ThreadsafeFunctionCallMode::NonBlocking);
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
}

/// Only the JS thread uses it.
pub(crate) struct DemuxerObject {
  env: sys::napi_env,
  /// The demuxer itself. A weak ref, and strong while there is a `Working`
  demuxer: sys::napi_ref,
  /// None once closed, so that a closed demuxer that is still referenced keeps nothing else alive
  callbacks: RefCell<Option<Callbacks>>,
  tasks: Tasks,
  /// The bytes given to loadBuffer()
  input: Cell<ExternalMemory>,
  /// Weak: its `calls` own this object
  inner: OnceCell<Weak<DemuxerInner>>,
}

impl DemuxerObject {
  /// `demuxer` is the object under construction. Runs no user JS, unless `WeakMap` was replaced
  /// before the module loaded.
  pub(crate) fn new(env: &Env, demuxer: Object, init: DemuxerInit) -> Result<(Rc<Self>, Calls)> {
    let mut weak = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_reference(env.raw(), demuxer.raw(), 0, &mut weak) })?;
    let tasks = Tasks::new(Mutex::new(Some(VecDeque::new())));
    let object = Rc::new(Self {
      env: env.raw(),
      demuxer: weak,
      callbacks: RefCell::default(),
      tasks: tasks.clone(),
      input: Cell::default(),
      inner: OnceCell::new(),
    });

    let mut holder = HolderRef::default();
    let anchor = holder.prepare_codec_callbacks(env)?;
    let mut callbacks = Callbacks {
      holder,
      refs: Vec::new(),
    };
    for (id, callback) in [
      (VIDEO_OUTPUT, &init.video_output),
      (AUDIO_OUTPUT, &init.audio_output),
      (ERROR, &Some(init.error)),
    ] {
      if let Some(callback) = callback {
        let callback = callback.borrow_back(env)?.raw();
        let holder = anchor.as_ref().map(|anchor| anchor.holder);
        let anchored = anchor_callback(env, holder, id, callback)?;
        callbacks.refs.push((id, anchored));
      }
    }
    object.callbacks.replace(Some(callbacks));
    if let Some(anchor) = &anchor {
      link_holder(env, demuxer.raw(), anchor)?;
    }

    let side = object.clone();
    let run = env.create_function_from_closure::<(), (), _>("demuxerCallback", move |context| {
      side.run_task(context.env);
      Ok(())
    })?;
    let wake =
      unsafe { Function::<(), UnknownReturnValue>::from_napi_value(env.raw(), run.raw()) }?
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    Ok((object, Calls { tasks, wake }))
  }

  pub(crate) fn set_inner(&self, inner: &Arc<DemuxerInner>) {
    let _ = self.inner.set(Arc::downgrade(inner));
  }

  /// Keep the demuxer alive until the result is dropped.
  pub(crate) fn work(&self, calls: Arc<Calls>) -> Working {
    unsafe { sys::napi_reference_ref(self.env, self.demuxer, ptr::null_mut()) };
    Working(calls)
  }

  /// loadBuffer() copied so many bytes.
  pub(crate) fn report_input(&self, bytes: usize) {
    let input = ExternalMemory::default();
    input.report_open(self.env, bytes);
    self.input.set(input);
  }

  /// No callback runs any more.
  pub(crate) fn close(&self, env: &Env) {
    self.input.take();
    if let Some(mut callbacks) = self.callbacks.take() {
      let holder = callbacks.holder.get(env);
      for (id, callback) in callbacks.refs {
        release_callback(env, holder, id, callback);
      }
      callbacks.holder.clear(env.raw());
    }
  }

  fn callback(&self, env: &Env, id: u64) -> Option<sys::napi_value> {
    let callbacks = self.callbacks.borrow();
    let mut refs = callbacks.as_ref()?.refs.iter();
    let callback = refs.find(|callback| callback.0 == id)?.1;
    Some(upgrade_ref(env, callback).ok()??.raw())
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
        if let Some(callback) = self.callback(env, ERROR) {
          let error = unsafe { JsError::from(failed(reason)).into_value(env.raw()) };
          call(env, callback, &[error]);
        }
        let _ = done.send(());
      }
      Some(Task::Rest) => {
        unsafe { sys::napi_reference_unref(env.raw(), self.demuxer, ptr::null_mut()) };
      }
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
    let Some(callback) = self.callback(env, id) else {
      return Ok(None);
    };
    let chunk = unsafe {
      match chunk {
        DemuxerChunk::Video(chunk) => ToNapiValue::to_napi_value(env.raw(), Reporting(chunk)),
        DemuxerChunk::Audio(chunk) => ToNapiValue::to_napi_value(env.raw(), Reporting(chunk)),
      }
    }?;
    // What it throws has gone to 'uncaughtException'
    let result =
      call(env, callback, &[chunk]).ok_or_else(|| output_error("it threw an exception"))?;

    let mut is_promise = false;
    check_status!(unsafe { sys::napi_is_promise(env.raw(), result, &mut is_promise) })?;
    if !is_promise {
      return Ok(None);
    }
    let (settled, pending) = oneshot::channel();
    let fulfilled = Rc::new(Cell::new(Some(settled)));
    let rejected = fulfilled.clone();
    let settle = |settled: &Cell<Option<oneshot::Sender<_>>>, result| {
      if let Some(settled) = settled.take() {
        let _ = settled.send(result);
      }
      Ok(())
    };
    let promise = PromiseRaw::<UnknownReturnValue>::new(env.raw(), result);
    let watched = promise
      .then(move |_| settle(&fulfilled, Ok(())))
      .and_then(|promise| {
        promise.catch(move |context: CallbackContext<Unknown>| {
          let error = Error::from_unknown_without_coercion(context.value);
          settle(&rejected, Err(output_error(&error.reason)))
        })
      });
    match watched {
      Ok(_) => Ok(Some(pending)),
      Err(error) => {
        report(env, thrown_value(env, error));
        Err(output_error("the then() of its promise threw an exception"))
      }
    }
  }
}

/// Only the refs: this can run in a finalizer, which must not touch JS objects.
impl Drop for DemuxerObject {
  fn drop(&mut self) {
    // Whoever waits for an answer gets none
    self.tasks.lock().take();
    // The demuxer's own `calls` keep this object, so there still is one only when the env ends. Its
    // session may wait for promises that nobody settles any more, and holds the whole input.
    if let Some(inner) = self.inner.get().and_then(Weak::upgrade) {
      inner.close();
    }
    unsafe { sys::napi_delete_reference(self.env, self.demuxer) };
    if let Some(mut callbacks) = self.callbacks.take() {
      for (_, callback) in callbacks.refs {
        unsafe { sys::napi_delete_reference(self.env, callback as sys::napi_ref) };
      }
      callbacks.holder.clear(self.env);
    }
  }
}
