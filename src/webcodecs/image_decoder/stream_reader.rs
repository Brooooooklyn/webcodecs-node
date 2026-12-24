//! The JS thread's end of a stream: it reads at once, like Chrome

use super::jpeg_tries::{post_before_end, post_jpeg_decode};
use super::promises::clear_pending_exception;
use super::state::{ImageDecoderInner, update_loop, work_done};
use crate::ffi::AVCodecID;
use crate::webcodecs::after_task::after_task;
use crate::webcodecs::buffer_source::Uint8ArrayCopy;
use crate::webcodecs::closure::{Call, function};
use crate::webcodecs::error::{DOMExceptionName, dom_exception};
use napi::bindgen_prelude::*;
use napi::tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use napi::{check_status, sys};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Weak};

/// What the JS thread sends the collector of a stream, in the order it saw it
pub(super) enum StreamItem {
  /// A chunk, and, when it came to an idle JPEG stream while a decode() waits, the `cache_epoch`
  /// then: Chrome decodes it before it reads the next result (`FrameCall::Arrival`)
  Chunk(Uint8ArrayCopy, Option<u64>),
  /// A JPEG decode() that waits tries the data so far (see `post_jpeg_decode`)
  Decode(u64),
  /// A decode() closed the decoder on a frame failure (sent from the JS thread by
  /// `apply_frame_failure`)
  Failed,
  /// The end of the stream
  End,
  /// The stream failed
  Error(Error),
}

/// The collector's end of a stream's reader (see `JsReader`). Dropping it ends the reading: the JS
/// thread finds no collector at its next result and reads no more. The JS references are let go on
/// the JS thread (see `ReaderRefs`).
pub(super) struct StreamReader {
  pub(super) items: UnboundedReceiver<StreamItem>,
  pub(super) refs: Arc<Mutex<ReaderRefs>>,
}

type ReadFn = FunctionRef<(), PromiseRaw<'static, Object<'static>>>;

type CancelFn = FunctionRef<(), PromiseRaw<'static, Unknown<'static>>>;

/// A stream's `onRead` and `onReadError`
type Reactions = (FunctionRef<(), ()>, FunctionRef<(), ()>);

/// The same, to hand to then()
type ReactionFns<'env> = (Function<'env, (), ()>, Function<'env, (), ()>);

/// The JS references of a stream's reader, under one lock. The JS thread makes the reactions
/// only while `read` is there (`JsReader::reactions`), and only the JS thread lets go of them
/// (`release_refs`): at the end or an error of the stream, in the collector's callback once
/// the collector is done, or at the env's teardown (`release_streams`).
///
/// Never on the collector's thread: napi lets go of a reference dropped there through a
/// thread-safe function of the env, and while the env is torn down, once Node has started to
/// close that function, napi before 3.15 takes every such drop after the first one as an error
/// (`napi_invalid_arg`) and panics; the second panic in one drop aborts the process. A collector
/// can drop then in two ways: the async runtime is shut down at the teardown of the last env that
/// loaded the addon (a worker, when only workers load it), which drops the collector on its
/// thread; or the collector ends by itself then (a JPEG whose header fails, say).
pub(super) struct ReaderRefs {
  /// The reader's read(); None once the JS thread let go of it
  pub(super) read: Option<ReadFn>,
  /// The reader's cancel(), as long as there is `read`
  pub(super) cancel: Option<CancelFn>,
  /// The reactions to every read of the stream, made at its first read. They hold the stream
  /// (`JsReader`), which holds them, until the JS thread lets go of them with `read`, which
  /// ends that cycle. So while `read` is there, the JS thread keeps the stream, and with it these
  /// references, alive: the collector never holds the last of them.
  pub(super) reactions: Option<Reactions>,
  /// What the stream failed with, for the collector's callback (`take_error`). Set only while there
  /// is `read`, so not after `release_streams`, which drops it while the env still lives.
  pub(super) error: Option<ErrorRef>,
  /// The JS thread
  pub(super) thread: std::thread::ThreadId,
}

/// A reference to what a stream failed with. Like the other references of `ReaderRefs`, only the JS
/// thread drops it.
pub(super) struct ErrorRef {
  env: sys::napi_env,
  reference: sys::napi_ref,
}

// SAFETY: see `ReaderRefs`
unsafe impl Send for ErrorRef {}

impl ErrorRef {
  fn new(env: &Env, error: Unknown) -> Result<Self> {
    let env = env.raw();
    let mut reference = std::ptr::null_mut();
    // SAFETY: on the JS thread, with a value of its env
    check_status!(unsafe { sys::napi_create_reference(env, error.raw(), 1, &mut reference) })?;
    Ok(Self { env, reference })
  }
}

impl Drop for ErrorRef {
  fn drop(&mut self) {
    // SAFETY: on the JS thread while the env lives, and nobody else has it
    unsafe { sys::napi_delete_reference(self.env, self.reference) };
  }
}

impl ReaderRefs {
  /// To drop them once the lock is free
  fn take(&mut self) -> (Option<ReadFn>, Option<CancelFn>, Option<Reactions>) {
    (self.read.take(), self.cancel.take(), self.reactions.take())
  }
}

impl Drop for ReaderRefs {
  fn drop(&mut self) {
    // Only the JS thread holds the last of these with references in it (see above). Should it
    // ever be another thread, they leak rather than call napi there.
    if std::thread::current().id() != self.thread {
      std::mem::forget((self.take(), self.error.take()));
    }
  }
}

impl Drop for StreamReader {
  fn drop(&mut self) {
    // The collector is done. On the JS thread (the collector was never started), let go of the
    // references now; else the collector's callback does, on the JS thread.
    let thread = self.refs.lock().thread;
    if thread == std::thread::current().id() {
      release_refs(&self.refs);
    }
  }
}

/// On the JS thread: let go of a stream's read() and reactions (see `ReaderRefs`). They are
/// taken out under the lock and dropped after it.
pub(super) fn release_refs(refs: &Mutex<ReaderRefs>) {
  let taken = refs.lock().take();
  drop(taken);
}

/// On the JS thread, in the collector's callback: what the stream failed with, if it did
pub(super) fn take_error(env: &Env, refs: &Mutex<ReaderRefs>) -> Option<sys::napi_value> {
  let error = refs.lock().error.take()?;
  let mut value = std::ptr::null_mut();
  // SAFETY: on the JS thread, with its env
  let status = unsafe { sys::napi_get_reference_value(env.raw(), error.reference, &mut value) };
  (status == sys::Status::napi_ok && !value.is_null()).then_some(value)
}

/// On the JS thread: like Chrome, a decoder that closes cancels its stream. Runs the source's
/// cancel(), and does nothing once the stream ended.
pub(super) fn cancel_stream(env: &Env, refs: &Mutex<ReaderRefs>) {
  let cancel = refs.lock().cancel.take();
  let cancelled = cancel.map(|cancel| {
    let promise = cancel.borrow_back(env)?.call(())?;
    // Nobody waits for a cancel() that fails.
    promise.catch(|_: CallbackContext<Unknown>| Ok(()))?;
    Ok::<_, Error>(())
  });
  if let Some(Err(_)) = cancelled {
    clear_pending_exception(env);
  }
}

/// The open streams of each env, by env pointer (see `OPEN_STREAMS`)
pub(super) type OpenStreams = std::collections::HashMap<usize, Vec<Weak<Mutex<ReaderRefs>>>>;

thread_local! {
  /// The streams of each env on this thread, for that env's teardown
  /// (`release_streams`). A thread can hold more than one env: Node makes one for each load
  /// of the addon, and an embedder like Electron can run several Node environments on one thread
  /// and tear one down while the others go on. An env's first stream adds its entry and its hook;
  /// the hook removes the entry before the env goes away, so a later env at the same address never
  /// finds it.
  static OPEN_STREAMS: std::cell::RefCell<OpenStreams> =
    std::cell::RefCell::new(OpenStreams::new());
}

/// On the JS thread, at a stream's start: let the teardown of its env see its references.
/// The first stream of the env adds the env's teardown hook (`release_streams`).
pub(super) fn watch_refs(env: &Env, refs: &Arc<Mutex<ReaderRefs>>) {
  let key = env.raw() as usize;
  let _ = OPEN_STREAMS.try_with(|streams| {
    let mut streams = streams.borrow_mut();
    if !streams.contains_key(&key) {
      // SAFETY: on the env's JS thread; the hook's data is the env pointer, used only as the key
      let status = unsafe {
        sys::napi_add_env_cleanup_hook(env.raw(), Some(release_streams), env.raw().cast())
      };
      if status != sys::Status::napi_ok {
        return;
      }
    }
    let list = streams.entry(key).or_default();
    list.retain(|stream| stream.strong_count() > 0);
    list.push(Arc::downgrade(refs));
  });
}

/// The teardown of one env (the hook's data), on its JS thread: let go of the references of every
/// stream of that env still open (see `ReaderRefs`). Only that env's: another env on the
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
pub(super) unsafe extern "C" fn release_streams(env: *mut std::ffi::c_void) {
  let streams = OPEN_STREAMS
    .try_with(|streams| streams.borrow_mut().remove(&(env as usize)))
    .ok()
    .flatten();
  for refs in streams
    .into_iter()
    .flatten()
    .filter_map(|refs| refs.upgrade())
  {
    let error = refs.lock().error.take();
    drop(error);
    let (read, cancel, reactions) = refs.lock().take();
    let (on_value, on_error) = reactions.unzip();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(read)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(cancel)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(on_value)));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(on_error)));
  }
}

impl StreamReader {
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
    let jpeg = inner.lock().codec_id == Some(AVCodecID::Mjpeg);
    if jpeg {
      // When the stream closes or fails, as the JS thread sees it (see `queue_jpeg_post`)
      watch_stream_close(env, reader, inner);
    }
    let read: Function<(), PromiseRaw<Object>> = reader.get_named_property("read")?;
    let read: ReadFn = read.bind(reader)?.create_ref()?;
    let cancel: Function<(), PromiseRaw<Unknown>> = reader.get_named_property("cancel")?;
    let cancel: CancelFn = cancel.bind(reader)?.create_ref()?;
    let refs = Arc::new(Mutex::new(ReaderRefs {
      read: Some(read),
      cancel: Some(cancel),
      reactions: None,
      error: None,
      thread: std::thread::current().id(),
    }));
    watch_refs(env, &refs);
    let (sender, items) = unbounded_channel();
    inner.lock().items = Some(sender.downgrade());
    let js = Arc::new(JsReader {
      refs: refs.clone(),
      _items: sender,
      inner: Arc::downgrade(inner),
      jpeg,
      idle_check: Mutex::new(None),
      waiting: Mutex::new(None),
    });
    js.read_next(env);
    Ok(Self { items, refs })
  }
}

/// The JS thread's end of a stream's reader
pub(super) struct JsReader {
  /// The reader's read() and the reactions (see `ReaderRefs`)
  pub(super) refs: Arc<Mutex<ReaderRefs>>,
  /// The only strong sender: `ImageDecoderInner::items` sends as long as it is there
  _items: UnboundedSender<StreamItem>,
  pub(super) inner: Weak<Mutex<ImageDecoderInner>>,
  /// Only a JPEG decodes the data so far: the others need not know when the stream is idle
  jpeg: bool,
  /// The last read, while an idle check is scheduled (see `start_read`)
  pub(super) idle_check: Mutex<Option<Arc<PendingRead>>>,
  /// The read that waits, for the reactions. One at a time: each read starts in the reaction to
  /// the last one.
  pub(super) waiting: Mutex<Option<Arc<PendingRead>>>,
}

pub(super) const READ_WAITING: u8 = 0;

pub(super) const READ_IDLE: u8 = 1;

pub(super) const READ_SETTLED: u8 = 2;

/// One read() of a stream: READ_WAITING, READ_IDLE (still waiting after the task that made
/// it) or READ_SETTLED
pub(super) struct PendingRead(AtomicU8);

impl JsReader {
  /// On the JS thread: the next read()
  pub(super) fn read_next(self: &Arc<Self>, env: &Env) {
    // Not under the lock: read() runs the stream's pull()
    let read = {
      let refs = self.refs.lock();
      match refs.read.as_ref() {
        Some(read) => read.borrow_back(env),
        // nothing reads on (see `ReaderRefs`)
        None => return,
      }
    };
    let promise = read.and_then(|read| read.call(()));
    start_read(
      promise,
      env,
      self.clone(),
      Arc::new(PendingRead(AtomicU8::new(READ_WAITING))),
    );
  }

  /// The task that made the last read ended, and the read still waits: the stream is idle. Like
  /// Chrome, which tries again once its last try is back (ImageDecoderExternal::OnDecodeReady),
  /// a decode() that waits tries the data so far.
  pub(super) fn check_idle(&self) {
    let Some(read) = self.idle_check.lock().take() else {
      return;
    };
    let idle = read
      .0
      .compare_exchange(READ_WAITING, READ_IDLE, Ordering::AcqRel, Ordering::Acquire)
      .is_ok();
    if let Some(inner) = self.inner.upgrade() {
      {
        let mut guard = inner.lock();
        guard.idle_check = false;
        if idle {
          post_jpeg_decode(&mut guard);
        }
      }
      work_done(&inner);
    }
  }

  /// The read's result (on the JS thread): a chunk, the end (None) or an error. Returns whether
  /// to read on.
  pub(super) fn settle(
    &self,
    env: &Env,
    read: &PendingRead,
    result: Result<Option<Uint8ArrayCopy>>,
  ) -> bool {
    let idle = read.0.swap(READ_SETTLED, Ordering::AcqRel) == READ_IDLE;
    // The collector and the decode() calls hold the decoder: nobody waits for the stream without
    let Some(inner) = self.inner.upgrade() else {
      return false;
    };
    let more = matches!(result, Ok(Some(_)));
    let sent = {
      let mut guard = inner.lock();
      guard.stream_reads += 1;
      let mut arrival = None;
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
      // A collector that is gone drops the chunk here, on the JS thread, and nothing reads on.
      guard.send_item(match result {
        Ok(Some(chunk)) => StreamItem::Chunk(chunk, arrival),
        Ok(None) => StreamItem::End,
        Err(error) => StreamItem::Error(error),
      })
    };
    update_loop(env, &inner);
    sent && more
  }

  /// On the JS thread: the reactions to the read that waits (`waiting`), the same two functions
  /// for every read of the stream, made at its first read. None once the JS thread let go of
  /// `read` (see `ReaderRefs`): then no reaction is made, as nothing would let it go. The collector
  /// can stop on another thread between `read_next` and this call (read() runs the stream's
  /// pull(), which can close the decoder); it leaves the references to its callback, which runs on
  /// the JS thread after this call and lets go of a pair made here.
  pub(super) fn reactions<'env>(
    self: &Arc<Self>,
    env: &'env Env,
  ) -> Result<Option<ReactionFns<'env>>> {
    let mut refs = self.refs.lock();
    if refs.read.is_none() {
      return Ok(None);
    }
    if refs.reactions.is_none() {
      let js = self.clone();
      let on_value = function(env, "onRead", move |ctx| {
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
        let bad = chunk.is_err();
        if bad {
          clear_pending_exception(ctx.env);
        }
        let chunk = chunk.map_err(|_| {
          let message = "The stream gave a chunk that is not a Uint8Array";
          dom_exception(DOMExceptionName::DataError, message)
        });
        if js.settle(ctx.env, &read, chunk) {
          js.read_next(ctx.env);
        } else {
          if bad {
            // The stream goes on, and nobody reads it any more
            cancel_stream(ctx.env, &js.refs);
          }
          js.drop_reactions();
        }
        Ok(())
      })?;
      let js = self.clone();
      let on_error = function(env, "onReadError", move |ctx| {
        let Some(read) = js.take_waiting() else {
          return Ok(());
        };
        let reason = ctx.first_arg::<Unknown>();
        if let Ok(reason) = &reason {
          let mut refs = js.refs.lock();
          if refs.read.is_some() {
            refs.error = ErrorRef::new(ctx.env, *reason).ok();
          }
        }
        let message = reason.map_or_else(
          |_| "ReadableStream read error".to_owned(),
          rejection_message,
        );
        let error = dom_exception(DOMExceptionName::NotReadableError, &message);
        js.settle(ctx.env, &read, Err(error));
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
  pub(super) fn take_waiting(&self) -> Option<Arc<PendingRead>> {
    self.waiting.lock().take()
  }

  /// On the JS thread, when nothing reads on: let go of read() and the reactions, which hold this
  /// stream (see `ReaderRefs`)
  pub(super) fn drop_reactions(&self) {
    release_refs(&self.refs);
  }
}

/// On the JS thread, with the promise of a read(): wait for its result (then read on at once),
/// and check once this task (with its microtasks) has ended whether the read still waits. Errors
/// are owned (no JS reference), as the collector may drop them on another thread. One then() with
/// both reactions: a rejected read is handled one microtask after it settles, like a chunk (see
/// `queue_jpeg_post`). The reactions are the stream's (`JsReader::reactions`): a read makes no
/// new function, so a source that gives many chunks at once leaves no function per read behind.
pub(super) fn start_read(
  promise: Result<PromiseRaw<Object>>,
  env: &Env,
  js: Arc<JsReader>,
  read: Arc<PendingRead>,
) {
  *js.waiting.lock() = Some(read.clone());
  let handlers = promise.and_then(|promise| match js.reactions(env)? {
    Some((on_value, on_error)) => then_both(promise, on_value, on_error),
    // The collector is done: nothing takes the result, but a rejection is still handled.
    None => {
      let ignore = function(env, "ignoreRead", |_| Ok(()))?;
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
    let error = dom_exception(DOMExceptionName::NotReadableError, &reason);
    js.settle(env, &read, Err(error));
    js.drop_reactions();
    return;
  }
  if !js.jpeg {
    return;
  }
  // The check runs after this task and its microtasks: a chunk or the end already queued in the
  // stream has settled the read by then. One check at most is pending, for the last read: a source
  // that enqueues at once settles many reads in one task. It runs in the loop's check phase
  // (`after_task`), out of reach of fake timers; where that is not there, from setImmediate.
  if js.idle_check.lock().replace(read).is_some() {
    return;
  }
  if let Some(inner) = js.inner.upgrade() {
    inner.lock().idle_check = true;
    update_loop(env, &inner);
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
  let scheduled = function(env, "checkStreamIdle", move |_| {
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
    move |_: Call| {
      if let Some(inner) = inner.upgrade() {
        inner.lock().stream_closed = true;
      }
      Ok(())
    }
  };
  let watched = reader
    .get_named_property::<Object>("closed")
    .and_then(|closed| {
      let on_close = function(env, "onStreamClose", mark(Arc::downgrade(inner)))?;
      let on_error = function(env, "onStreamError", mark(Arc::downgrade(inner)))?;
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
