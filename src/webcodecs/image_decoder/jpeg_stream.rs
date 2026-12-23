//! The JS thread's end of a JPEG stream: it reads at once, like Chrome

use super::jpeg_tries::{post_before_end, post_jpeg_decode};
use super::promises::clear_pending_exception;
use super::state::ImageDecoderInner;
use crate::webcodecs::after_task::after_task;
use crate::webcodecs::buffer_source::Uint8ArrayCopy;
use napi::bindgen_prelude::*;
use napi::tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// What the JS thread sends the collector of a JPEG stream, in the order it saw it
pub(super) enum JpegItem {
  /// A chunk, and, when it came to an idle stream while a decode() waits, the `cache_epoch` then:
  /// Chrome decodes it before it reads the next result (`FrameCall::Arrival`)
  Chunk(Uint8ArrayCopy, Option<u64>),
  /// A decode() that waits tries the data so far (see `post_jpeg_decode`)
  Decode(u64),
  /// A decode() closed the decoder on a frame failure (sent from the JS thread by
  /// `apply_frame_failure`)
  Failed,
  /// The end of the stream
  End,
  /// The stream failed
  Error(Error),
}

/// The collector's end of a JPEG stream's reader (see `JpegStream`). Dropping it ends the
/// reading: the JS thread finds no collector at its next result and reads no more. The JS
/// references are let go on the JS thread (see `JpegRefs`).
pub(super) struct JpegChunkReader {
  pub(super) items: UnboundedReceiver<JpegItem>,
  pub(super) refs: Arc<Mutex<JpegRefs>>,
}

pub(super) type JpegReadFn = FunctionRef<(), PromiseRaw<'static, Object<'static>>>;

pub(super) type JpegCancelFn = FunctionRef<(), PromiseRaw<'static, Unknown<'static>>>;

/// A JPEG stream's `onRead` and `onReadError`
pub(super) type JpegReactions = (FunctionRef<(), ()>, FunctionRef<(), ()>);

/// The same, to hand to then()
pub(super) type JpegReactionFns<'env> = (Function<'env, (), ()>, Function<'env, (), ()>);

/// The JS references of a JPEG stream's reader, under one lock. The JS thread makes the reactions
/// only while `read` is there (`JpegStream::reactions`), and only the JS thread lets go of them
/// (`release_jpeg_refs`): at the end or an error of the stream, in the collector's callback once
/// the collector is done, or at the env's teardown (`release_jpeg_streams`).
///
/// Never on the collector's thread: napi lets go of a reference dropped there through a
/// thread-safe function of the env, and while the env is torn down, once Node has started to
/// close that function, napi before 3.15 takes every such drop after the first one as an error
/// (`napi_invalid_arg`) and panics; the second panic in one drop aborts the process. A collector
/// can drop then in two ways: the async runtime is shut down at the teardown of the last env that
/// loaded the addon (a worker, when only workers load it), which drops the collector on its
/// thread; or the collector ends by itself then (a JPEG whose header fails, say).
pub(super) struct JpegRefs {
  /// The reader's read(); None once the JS thread let go of it
  pub(super) read: Option<JpegReadFn>,
  /// The reader's cancel(), as long as there is `read`
  pub(super) cancel: Option<JpegCancelFn>,
  /// The reactions to every read of the stream, made at its first read. They hold the stream
  /// (`JpegStream`), which holds them, until the JS thread lets go of them with `read`, which
  /// ends that cycle. So while `read` is there, the JS thread keeps the stream, and with it these
  /// references, alive: the collector never holds the last of them.
  pub(super) reactions: Option<JpegReactions>,
  /// The JS thread
  pub(super) thread: std::thread::ThreadId,
}

impl Drop for JpegRefs {
  fn drop(&mut self) {
    // Only the JS thread holds the last of these with references in it (see above). Should it
    // ever be another thread, they leak rather than call napi there: the env frees them.
    if std::thread::current().id() != self.thread {
      std::mem::forget(self.read.take());
      std::mem::forget(self.cancel.take());
      std::mem::forget(self.reactions.take());
    }
  }
}

impl Drop for JpegChunkReader {
  fn drop(&mut self) {
    // The collector is done. On the JS thread (the collector was never started), let go of the
    // references now; else the collector's callback does, on the JS thread.
    if self
      .refs
      .lock()
      .is_ok_and(|refs| refs.thread == std::thread::current().id())
    {
      release_jpeg_refs(&self.refs);
    }
  }
}

/// On the JS thread: let go of a JPEG stream's read() and reactions (see `JpegRefs`). They are
/// taken out under the lock and dropped after it.
pub(super) fn release_jpeg_refs(refs: &Mutex<JpegRefs>) {
  let taken = refs
    .lock()
    .ok()
    .map(|mut refs| (refs.read.take(), refs.cancel.take(), refs.reactions.take()));
  drop(taken);
}

/// The open JPEG streams of each env, by env pointer (see `JPEG_STREAMS`)
pub(super) type JpegStreamsByEnv = std::collections::HashMap<usize, Vec<Weak<Mutex<JpegRefs>>>>;

thread_local! {
  /// The JPEG streams of each env on this thread, for that env's teardown
  /// (`release_jpeg_streams`). A thread can hold more than one env: Node makes one for each load
  /// of the addon, and an embedder like Electron can run several Node environments on one thread
  /// and tear one down while the others go on. An env's first stream adds its entry and its hook;
  /// the hook removes the entry before the env goes away, so a later env at the same address never
  /// finds it.
  static JPEG_STREAMS: std::cell::RefCell<JpegStreamsByEnv> =
    std::cell::RefCell::new(JpegStreamsByEnv::new());
}

/// On the JS thread, at a JPEG stream's start: let the teardown of its env see its references.
/// The first stream of the env adds the env's teardown hook (`release_jpeg_streams`).
pub(super) fn watch_jpeg_refs(env: &Env, refs: &Arc<Mutex<JpegRefs>>) {
  let key = env.raw() as usize;
  let _ = JPEG_STREAMS.try_with(|streams| {
    let mut streams = streams.borrow_mut();
    if !streams.contains_key(&key) {
      // SAFETY: on the env's JS thread; the hook's data is the env pointer, used only as the key
      let status = unsafe {
        napi::sys::napi_add_env_cleanup_hook(
          env.raw(),
          Some(release_jpeg_streams),
          env.raw().cast(),
        )
      };
      if status != napi::sys::Status::napi_ok {
        return;
      }
    }
    let list = streams.entry(key).or_default();
    list.retain(|stream| stream.strong_count() > 0);
    list.push(Arc::downgrade(refs));
  });
}

/// The teardown of one env (the hook's data), on its JS thread: let go of the references of every
/// JPEG stream of that env still open (see `JpegRefs`). Only that env's: another env on the
/// thread keeps reading its streams, and its own hook lets go of them at its own teardown. Node
/// runs the cleanup hooks from the one added last. This one is added at the env's first stream,
/// after the hooks napi added when the addon was registered in the env: the one that shuts the
/// async runtime down at the last env (and with it the collectors), and the one that closes napi's
/// thread-safe function. So it runs before them, while the env is whole. A collector dropped
/// later finds nothing to let go of.
///
/// napi ties each reference to the registration of the addon made last on this thread when the
/// reference was made. Once that registration's env is gone, the drop leaks the reference. Else
/// it deletes it at once while that registration is still the last one on this thread, or lets it
/// go through that registration's thread-safe function. That function is closing here only when
/// its registration came after this hook was added (a stream started in this env after the addon
/// was loaded again) and is not the last one: older napi can panic. Each reference drops on its own,
/// and that panic is caught: an unwind must not leave this extern "C" function.
pub(super) unsafe extern "C" fn release_jpeg_streams(env: *mut std::ffi::c_void) {
  let streams = JPEG_STREAMS
    .try_with(|streams| streams.borrow_mut().remove(&(env as usize)))
    .ok()
    .flatten();
  for refs in streams
    .into_iter()
    .flatten()
    .filter_map(|refs| refs.upgrade())
  {
    let Some((read, cancel, reactions)) = refs
      .lock()
      .ok()
      .map(|mut refs| (refs.read.take(), refs.cancel.take(), refs.reactions.take()))
    else {
      continue;
    };
    let (on_value, on_error) = reactions.unzip();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(read)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(cancel)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(on_value)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(on_error)));
  }
}

impl JpegChunkReader {
  /// Start reading on the JS thread, at once, like Chrome's ReadableStreamBytesConsumer: the
  /// first read now, and the next one as soon as a chunk comes. So a read waits whenever the
  /// stream has nothing queued, whatever the collector is doing, and a chunk that comes then
  /// came to an idle stream.
  pub(super) fn start(
    env: &Env,
    stream: Object,
    inner: &Arc<Mutex<ImageDecoderInner>>,
  ) -> Result<Self> {
    let get_reader: Function<(), Object> = stream.get_named_property("getReader")?;
    let reader = get_reader.apply(stream, ())?;
    // When the stream closes or fails, as the JS thread sees it (see `queue_jpeg_post`)
    watch_stream_close(env, reader, inner);
    let read: Function<(), PromiseRaw<Object>> = reader.get_named_property("read")?;
    let read: JpegReadFn = read.bind(reader)?.create_ref()?;
    let cancel: Function<(), PromiseRaw<Unknown>> = reader.get_named_property("cancel")?;
    let cancel: JpegCancelFn = cancel.bind(reader)?.create_ref()?;
    let refs = Arc::new(Mutex::new(JpegRefs {
      read: Some(read),
      cancel: Some(cancel),
      reactions: None,
      thread: std::thread::current().id(),
    }));
    watch_jpeg_refs(env, &refs);
    let (sender, items) = unbounded_channel();
    if let Ok(mut guard) = inner.lock() {
      guard.jpeg_items = Some(sender.downgrade());
    }
    let js = Arc::new(JpegStream {
      refs: refs.clone(),
      items: sender,
      inner: Arc::downgrade(inner),
      idle_check: Mutex::new(None),
      waiting: Mutex::new(None),
    });
    js.read_next(env);
    Ok(Self { items, refs })
  }
}

/// The JS thread's end of a JPEG stream's reader
pub(super) struct JpegStream {
  /// The reader's read() and the reactions (see `JpegRefs`)
  pub(super) refs: Arc<Mutex<JpegRefs>>,
  /// The only strong sender (see `ImageDecoderInner::jpeg_items`)
  pub(super) items: UnboundedSender<JpegItem>,
  pub(super) inner: Weak<Mutex<ImageDecoderInner>>,
  /// The last read, while an idle check is scheduled (see `start_jpeg_read`)
  pub(super) idle_check: Mutex<Option<Arc<JpegRead>>>,
  /// The read that waits, for the reactions. One at a time: each read starts in the reaction to
  /// the last one.
  pub(super) waiting: Mutex<Option<Arc<JpegRead>>>,
}

pub(super) const READ_WAITING: u8 = 0;

pub(super) const READ_IDLE: u8 = 1;

pub(super) const READ_SETTLED: u8 = 2;

/// One read() of a JPEG stream: READ_WAITING, READ_IDLE (still waiting after the task that made
/// it) or READ_SETTLED
pub(super) struct JpegRead(AtomicU8);

impl JpegStream {
  /// On the JS thread: the next read()
  pub(super) fn read_next(self: &Arc<Self>, env: &Env) {
    // Not under the lock: read() runs the stream's pull()
    let read = {
      let Ok(refs) = self.refs.lock() else {
        return;
      };
      match refs.read.as_ref() {
        Some(read) => read.borrow_back(env),
        // nothing reads on (see `JpegRefs`)
        None => return,
      }
    };
    let promise = read.and_then(|read| read.call(()));
    start_jpeg_read(
      promise,
      env,
      self.clone(),
      Arc::new(JpegRead(AtomicU8::new(READ_WAITING))),
    );
  }

  /// The task that made the last read ended, and the read still waits: the stream is idle. Like
  /// Chrome, which tries again once its last try is back (ImageDecoderExternal::OnDecodeReady),
  /// a decode() that waits tries the data so far.
  pub(super) fn check_idle(&self) {
    let Some(read) = self.idle_check.lock().ok().and_then(|mut read| read.take()) else {
      return;
    };
    if read
      .0
      .compare_exchange(READ_WAITING, READ_IDLE, Ordering::AcqRel, Ordering::Acquire)
      .is_err()
    {
      return;
    }
    if let Some(inner) = self.inner.upgrade()
      && let Ok(mut guard) = inner.lock()
    {
      post_jpeg_decode(&mut guard);
    }
  }

  /// The read's result (on the JS thread): a chunk, the end (None) or an error. Returns whether
  /// to read on.
  pub(super) fn settle(&self, read: &JpegRead, result: Result<Option<Uint8ArrayCopy>>) -> bool {
    let idle = read.0.swap(READ_SETTLED, Ordering::AcqRel) == READ_IDLE;
    let mut arrival = None;
    if let Some(inner) = self.inner.upgrade()
      && let Ok(mut guard) = inner.lock()
    {
      guard.stream_reads += 1;
      match &result {
        Ok(Some(chunk)) => {
          guard.stream_bytes += chunk.len();
          // Chrome decodes a chunk that comes to a waiting read before it reads on
          // (ImageDecoderExternal::OnStateChange), for the decode() calls made before it
          // (`jpeg_unposted`)
          if idle && guard.jpeg_requests > guard.jpeg_unposted && !guard.closed {
            guard.decode_posted_bytes = guard.stream_bytes;
            arrival = Some(guard.cache_epoch);
          }
        }
        Ok(None) | Err(_) => {
          post_before_end(&mut guard);
          guard.stream_ended = true;
        }
      }
    }
    let more = matches!(result, Ok(Some(_)));
    let item = match result {
      Ok(Some(chunk)) => JpegItem::Chunk(chunk, arrival),
      Ok(None) => JpegItem::End,
      Err(error) => JpegItem::Error(error),
    };
    // A collector that is gone drops the chunk here, on the JS thread, and nothing reads on.
    self.items.send(item).is_ok() && more
  }

  /// On the JS thread: the reactions to the read that waits (`waiting`), the same two functions
  /// for every read of the stream, made at its first read. None once the JS thread let go of
  /// `read` (see `JpegRefs`): then no reaction is made, as nothing would let it go. The collector
  /// can stop on another thread between `read_next` and this call (read() runs the stream's
  /// pull(), which can close the decoder); it leaves the references to its callback, which runs on
  /// the JS thread after this call and lets go of a pair made here.
  pub(super) fn reactions<'env>(
    self: &Arc<Self>,
    env: &'env Env,
  ) -> Result<Option<JpegReactionFns<'env>>> {
    let mut refs = self
      .refs
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    if refs.read.is_none() {
      return Ok(None);
    }
    if refs.reactions.is_none() {
      let js = self.clone();
      let on_value = env.create_function_from_closure::<(), (), _>("onRead", move |ctx| {
        let Some(read) = js.take_waiting() else {
          return Ok(());
        };
        let chunk = ctx.first_arg::<Object>().and_then(|result| {
          if result.get_named_property::<bool>("done")? {
            Ok(None)
          } else {
            // Copied here, on the JS thread, like the chunks of other formats.
            result
              .get_named_property::<Uint8ArrayCopy>("value")
              .map(Some)
          }
        });
        if chunk.is_err() {
          clear_pending_exception(ctx.env);
        }
        if js.settle(
          &read,
          chunk.map_err(|error| Error::new(Status::GenericFailure, error.reason.clone())),
        ) {
          js.read_next(ctx.env);
        } else {
          js.drop_reactions();
        }
        Ok(())
      })?;
      let js = self.clone();
      let on_error = env.create_function_from_closure::<(), (), _>("onReadError", move |ctx| {
        let Some(read) = js.take_waiting() else {
          return Ok(());
        };
        let message = ctx.first_arg::<Unknown>().map_or_else(
          |_| "ReadableStream read error".to_owned(),
          rejection_message,
        );
        js.settle(&read, Err(Error::new(Status::GenericFailure, message)));
        js.drop_reactions();
        Ok(())
      })?;
      refs.reactions = Some((on_value.create_ref()?, on_error.create_ref()?));
    }
    match refs.reactions.as_ref() {
      Some((on_value, on_error)) => Ok(Some((
        on_value.borrow_back(env)?,
        on_error.borrow_back(env)?,
      ))),
      None => Ok(None),
    }
  }

  /// The read that waits, for its reaction
  pub(super) fn take_waiting(&self) -> Option<Arc<JpegRead>> {
    self.waiting.lock().ok().and_then(|mut read| read.take())
  }

  /// On the JS thread, when nothing reads on: let go of read() and the reactions, which hold this
  /// stream (see `JpegRefs`)
  pub(super) fn drop_reactions(&self) {
    release_jpeg_refs(&self.refs);
  }
}

/// On the JS thread, with the promise of a read(): wait for its result (then read on at once),
/// and check once this task (with its microtasks) has ended whether the read still waits. Errors
/// are owned (no JS reference), as the collector may drop them on another thread. One then() with
/// both reactions: a rejected read is handled one microtask after it settles, like a chunk (see
/// `queue_jpeg_post`). The reactions are the stream's (`JpegStream::reactions`): a read makes no
/// new function, so a source that gives many chunks at once leaves no function per read behind.
pub(super) fn start_jpeg_read(
  promise: Result<PromiseRaw<Object>>,
  env: &Env,
  js: Arc<JpegStream>,
  read: Arc<JpegRead>,
) {
  if let Ok(mut waiting) = js.waiting.lock() {
    *waiting = Some(read.clone());
  }
  let handlers = promise.and_then(|promise| match js.reactions(env)? {
    Some((on_value, on_error)) => then_both(promise, on_value, on_error),
    // The collector is done: nothing takes the result, but a rejection is still handled.
    None => {
      let ignore = env.create_function_from_closure::<(), (), _>("ignoreRead", |_| Ok(()))?;
      then_both(promise, ignore, ignore)
    }
  });
  if let Err(error) = handlers {
    clear_pending_exception(env);
    let reason = if error.reason.is_empty() {
      format!("ReadableStream read failed: {}", error.status)
    } else {
      error.reason.clone()
    };
    js.take_waiting();
    js.settle(&read, Err(Error::new(Status::GenericFailure, reason)));
    js.drop_reactions();
    return;
  }
  // The check runs after this task and its microtasks: a chunk or the end already queued in the
  // stream has settled the read by then. One check at most is pending, for the last read: a source
  // that enqueues at once settles many reads in one task. It runs in the loop's check phase
  // (`after_task`), out of reach of fake timers; where that is not there, from setImmediate.
  let pending = js
    .idle_check
    .lock()
    .is_ok_and(|mut last| last.replace(read).is_some());
  if pending {
    return;
  }
  let stream = Arc::downgrade(&js);
  if after_task(
    env,
    Box::new(move || {
      if let Some(stream) = stream.upgrade() {
        stream.check_idle();
      }
    }),
  ) {
    return;
  }
  let check = js.clone();
  let scheduled = env
    .create_function_from_closure::<(), (), _>("checkStreamIdle", move |_| {
      check.check_idle();
      Ok(())
    })
    .and_then(|check| {
      let global = env.get_global()?;
      let schedule = global
        .get_named_property::<Function<Function<(), ()>, Unknown>>("setImmediate")
        .or_else(|_| global.get_named_property("setTimeout"))?;
      schedule.call(check).map(|_| ())
    });
  if scheduled.is_err() {
    clear_pending_exception(env);
    js.check_idle();
  }
}

/// `promise.then(on_value, on_error)`: either reaction runs one microtask after the promise
/// settles. Its own promise never rejects, as the reactions return nothing and do not throw.
pub(super) fn then_both<'env>(
  promise: impl JsObjectValue<'env>,
  on_value: Function<(), ()>,
  on_error: Function<(), ()>,
) -> Result<()> {
  let then: ThenFn = promise.get_named_property("then")?;
  then.apply(promise, FnArgs::from((on_value, on_error)))?;
  Ok(())
}

pub(super) type ThenFn<'env> =
  Function<'env, FnArgs<(Function<'env, (), ()>, Function<'env, (), ()>)>, Unknown<'env>>;

/// On the JS thread: set `stream_closed` when the reader's `closed` promise settles. It settles in
/// the call that closes or fails the stream, before the read that waits gets the end, so its
/// reaction comes before that of a decode() made after the close (see `queue_jpeg_post`).
pub(super) fn watch_stream_close(env: &Env, reader: Object, inner: &Arc<Mutex<ImageDecoderInner>>) {
  let mark = |inner: Weak<Mutex<ImageDecoderInner>>| {
    move |_: FunctionCallContext| {
      if let Some(inner) = inner.upgrade()
        && let Ok(mut guard) = inner.lock()
      {
        guard.stream_closed = true;
      }
      Ok(())
    }
  };
  let watched = reader
    .get_named_property::<Object>("closed")
    .and_then(|closed| {
      let on_close = env
        .create_function_from_closure::<(), (), _>("onStreamClose", mark(Arc::downgrade(inner)))?;
      let on_error = env
        .create_function_from_closure::<(), (), _>("onStreamError", mark(Arc::downgrade(inner)))?;
      then_both(closed, on_close, on_error)
    });
  if watched.is_err() {
    // No `closed` promise: a decode() made after the close tries the data before the end
    clear_pending_exception(env);
  }
}

/// The message of a rejected read, like napi's `Reader`: the `message` property, else the
/// value as a string.
pub(super) fn rejection_message(value: Unknown) -> String {
  fn message_property(value: Unknown) -> Result<String> {
    let message = value
      .coerce_to_object()?
      .get_named_property::<Unknown>("message")?;
    message.coerce_to_string()?.into_utf8()?.into_owned()
  }
  let message = if matches!(value.get_type(), Ok(ValueType::Object)) {
    message_property(value).ok()
  } else {
    None
  };
  let message = message.unwrap_or_else(|| {
    value
      .coerce_to_string()
      .and_then(|message| message.into_utf8())
      .and_then(|message| message.into_owned())
      .unwrap_or_else(|_| "ReadableStream read error".to_owned())
  });
  // A throwing getter or toString leaves an exception pending.
  clear_pending_exception(&Env::from_raw(value.value().env));
  message
}
