//! VideoDecoder - WebCodecs API implementation
//!
//! Provides video decoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#videodecoder-interface
//!
//! This file is the JS side: the class, its state and its callbacks. [`config`] says what a
//! VideoDecoderConfig means, [`worker`] runs the queued work on its own thread, and [`session`]
//! drives FFmpeg for it.

mod bitstream;
mod color;
mod config;
mod session;
mod worker;

use crate::ffi::AVCodecID;
use crate::webcodecs::codec_epoch::{
  CancelToken, CodecEpoch, ErrorOrigin, GatedOutput, buffered_output, gated_output,
};
use crate::webcodecs::encoded_video_chunk::InternalSlice;
use crate::webcodecs::error::{
  DOMExceptionName, dom_exception_rejection_error, native_dom_exception_rejection_error,
  throw_data_error, throw_invalid_state_error, throw_type_error_unit,
};
use crate::webcodecs::event_target::CodecEventState;
use crate::webcodecs::flush_tracker::{FlushAbort, FlushTracker};
use crate::webcodecs::output_delivery::{DeliveryCompletion, OutputDelivery};
use crate::webcodecs::promise_reject::{reject_with_dom_exception_async, reject_with_type_error};
use crate::webcodecs::{
  CodecState, EncodedVideoChunk, EncodedVideoChunkType, VideoDecoderConfig, VideoFrame,
};
use bitstream::{NalFraming, is_key_frame, to_framing};
use config::{DecoderPlan, invalid_config};
use crossbeam::channel::{self, Sender};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;
use session::DecoderSession;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::thread::JoinHandle;
use worker::{Worker, WorkerCommand};

/// Output callback: wakes the gate for one output queued with
/// `CodecEpoch::send_output` (see codec_epoch.rs).
type OutputCallback = GatedOutput;

/// Options for addEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct VideoDecoderAddEventListenerOptions {
  pub capture: Option<bool>,
  pub once: Option<bool>,
  pub passive: Option<bool>,
}

/// Options for removeEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct VideoDecoderEventListenerOptions {
  pub capture: Option<bool>,
}

/// VideoDecoder init dictionary per WebCodecs spec
pub struct VideoDecoderInit {
  /// Output callback - called when decoded frame is available (ThreadsafeFunction for worker)
  pub output: OutputCallback,
  /// Output callback reference - stored for synchronous calls from main thread
  pub output_ref: FunctionRef<VideoFrame, UnknownReturnValue>,
  /// Error callback reference - prevents GC from collecting the error callback
  pub error_ref: FunctionRef<Error, UnknownReturnValue>,
  /// Cancellation shared with the gated callbacks above
  pub(crate) epoch: CodecEpoch,
}

impl FromNapiValue for VideoDecoderInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // W3C spec: throw TypeError if required callbacks are missing
    // Get output callback as Function first, then create both FunctionRef and ThreadsafeFunction
    let output_func: Function<VideoFrame, UnknownReturnValue> =
      match obj.get_named_property("output") {
        Ok(cb) => cb,
        Err(_) => {
          env_wrapper.throw_type_error("output callback is required", None)?;
          return Err(Error::new(
            Status::InvalidArg,
            "output callback is required",
          ));
        }
      };

    // Create FunctionRef for synchronous calls from main thread (in flush resolver)
    let output_ref = output_func.create_ref()?;

    // Get error callback as Function first, then create both FunctionRef and ThreadsafeFunction
    let error_func: Function<Error, UnknownReturnValue> = match obj.get_named_property("error") {
      Ok(cb) => cb,
      Err(_) => {
        env_wrapper.throw_type_error("error callback is required", None)?;
        return Err(Error::new(Status::InvalidArg, "error callback is required"));
      }
    };

    // Create FunctionRef to prevent GC from collecting the error callback
    let error_ref = error_func.create_ref()?;

    // Outputs and errors share one ordered, generation-gated callback queue.
    let epoch = CodecEpoch::default();
    let output: OutputCallback =
      gated_output(&env_wrapper, output_func.raw(), error_func.raw(), &epoch)?;

    Ok(VideoDecoderInit {
      output,
      output_ref,
      error_ref,
      epoch,
    })
  }
}

/// Result of isConfigSupported per WebCodecs spec
#[napi(object)]
pub struct VideoDecoderSupport {
  /// Whether the configuration is supported
  pub supported: bool,
  /// The configuration that was checked
  pub config: VideoDecoderConfig,
}

/// Decoder state shared by the JS thread and the worker. The worker holds the lock only to read or
/// publish state, never while FFmpeg runs.
struct VideoDecoderInner {
  state: CodecState,
  /// Codec and NAL unit framing of the last config, to check that a key chunk is one. `None` when
  /// that config is not supported.
  chunk_format: Option<(AVCodecID, NalFraming)>,
  /// Number of pending decode operations (for decodeQueueSize)
  decode_queue_size: u32,
  /// Output callback (required per spec) - used by worker thread for error cases
  output_callback: OutputCallback,
  /// The codec's event state: report_error orders the error callback before
  /// the dequeue events that come due meanwhile.
  event_state: Arc<RwLock<CodecEventState>>,
  /// Whether a keyframe has been received (for delta frame validation)
  keyframe_received: bool,
  /// Name of the error that closed the decoder (for flush error propagation)
  failure_name: Option<DOMExceptionName>,
  /// Pending flush operations, tracked independently for overlapping calls.
  flushes: FlushTracker,
  /// Outputs sent through the threadsafe output callback, awaited by flush().
  output_delivery: Arc<OutputDelivery>,
  /// Queue of decoded frames waiting to be delivered via output callback
  /// Worker pushes frames here during flush; flush() drains them synchronously via FunctionRef
  pending_frames: Vec<VideoFrame>,
  /// The current worker's channel, to make it drop its decoder when an error closes the codec.
  worker: Weak<Sender<WorkerCommand>>,

  // ========================================================================
  // Cancellation (close()/reset() preempt queued work)
  // ========================================================================
  /// Shared with the codec, its workers and its gated callbacks
  epoch: CodecEpoch,
  /// Generation this state serves. Outputs and errors are tagged with it;
  /// dequeue events are not (see `CodecEventState::clear_queue`). reset()
  /// moves it to the new generation once it holds the lock.
  generation: u32,
}

impl VideoDecoderInner {
  /// close()/reset() moved the codec past the generation this state serves.
  /// A worker still finishing old work leaves the codec to them.
  fn is_stale(&self) -> bool {
    !self.epoch.is_current(self.generation)
  }

  /// Worker: one queued decode finished; fire its dequeue event.
  fn dequeue_one(&mut self, event_state: &Arc<RwLock<CodecEventState>>) {
    if self.is_stale() {
      return;
    }
    let old_size = self.decode_queue_size;
    self.decode_queue_size = old_size.saturating_sub(1);
    if old_size > 0 {
      CodecEventState::fire(event_state);
    }
  }

  /// Worker: every queued decode is dropped at once; one dequeue event covers
  /// them all.
  fn dequeue_all(&mut self, event_state: &Arc<RwLock<CodecEventState>>) {
    if self.is_stale() {
      return;
    }
    CodecEventState::dequeue_all(event_state, &mut self.decode_queue_size);
  }

  /// JS thread: close the decoder. `failure` is the error that closed it: pending
  /// flushes reject with it, or with AbortError when close() ran.
  fn close_codec(
    &mut self,
    env: &Env,
    event_state: &Arc<RwLock<CodecEventState>>,
    failure: Option<DOMExceptionName>,
  ) {
    match failure {
      Some(name) => self.flushes.fail_all(name),
      None => self.flushes.abort_all(),
    }
    if let Some(worker) = self.worker.upgrade() {
      let _ = worker.send(WorkerCommand::Release);
    }
    self.chunk_format = None;
    self.state = CodecState::Closed;
    self.failure_name = failure;
    let cleared_queue = self.decode_queue_size as usize;
    self.decode_queue_size = 0;
    CodecEventState::clear_queue(event_state, env, cleared_queue);
    self.pending_frames.clear();
  }

  /// Worker: hand over decoded frames. While a flush is pending they join its batch, which the
  /// flush delivers before it settles.
  fn deliver(&mut self, frames: Vec<VideoFrame>) {
    if self.flushes.should_buffer_outputs() {
      self.pending_frames.extend(frames);
    } else {
      for frame in frames {
        self.emit_output(frame);
      }
    }
  }

  /// Queue a decoded frame for the JS thread (dropped once stale).
  fn emit_output(&self, frame: VideoFrame) {
    if self.is_stale() {
      return;
    }
    self.epoch.send_output(
      &self.output_callback,
      self.generation,
      buffered_output(frame),
      &self.output_delivery,
    );
  }

  /// Why the first chunk after configure() or flush() is no key frame, if it is not one.
  fn key_chunk_error(&self, chunk: &EncodedVideoChunk) -> Option<&'static str> {
    const REQUIRED: &str = "A key frame is required after configure() or flush().";
    let guard = chunk.inner.read().ok()?;
    let chunk = guard.as_ref()?;
    if chunk.chunk_type != EncodedVideoChunkType::Key {
      return Some(REQUIRED);
    }
    let (codec, framing) = self.chunk_format?;
    let data = to_framing(chunk.data.as_slice(), framing);
    (is_key_frame(codec, &data, framing) == Some(false)).then_some(
      "An EncodedVideoChunk was marked as type `key` but wasn't a key frame. A key frame is \
       required after configure() or flush().",
    )
  }

  /// Report an error via callback and close the decoder
  fn report_error(&mut self, error_msg: &str) {
    self.report_error_from(error_msg, ErrorOrigin::Work);
  }

  /// Report an error configure() found on the JS thread
  fn report_configure_error(&mut self, error_msg: &str) {
    self.report_error_from(error_msg, ErrorOrigin::of_configure_error(error_msg));
  }

  /// Report an error; `origin` decides whether reset() drops it
  fn report_error_from(&mut self, error_msg: &str, origin: ErrorOrigin) {
    // A worker cancelled by close()/reset() leaves the codec to them.
    if self.is_stale() {
      return;
    }

    // Log the error at warn level for debugging (visible even if JS callback fails)
    tracing::warn!(target: "webcodecs", codec = "VideoDecoder", error = error_msg, "Codec error reported");

    // Create an Error object that will be passed directly to the JS callback
    let error = Error::new(Status::GenericFailure, error_msg);
    for frame in std::mem::take(&mut self.pending_frames) {
      self.epoch.send_flush_output(
        &self.output_callback,
        self.generation,
        buffered_output(frame),
        &self.output_delivery,
      );
    }
    self.epoch.send_error(
      &self.output_callback,
      &self.event_state,
      self.generation,
      origin,
      error,
    );
    // A flush issued before the error callback runs fails with this same error.
    self.failure_name = Some(DOMExceptionName::from_error_message(error_msg));
    self.state = CodecState::Closed;
  }

  /// Worker: an error closes the decoder and drops every queued decode. As in
  /// Chrome, decodeQueueSize is already 0 when the error callback runs, and one
  /// dequeue event follows for all the dropped decodes.
  fn close_with_error(&mut self, event_state: &Arc<RwLock<CodecEventState>>, message: &str) {
    self.report_error(message);
    self.dequeue_all(event_state);
  }
}

/// VideoDecoder - WebCodecs-compliant video decoder
///
/// Decodes EncodedVideoChunk objects into VideoFrame objects using FFmpeg.
///
/// Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
///
/// Example:
/// ```javascript
/// const decoder = new VideoDecoder({
///   output: (frame) => { console.log('decoded frame', frame); },
///   error: (e) => { console.error('error', e); }
/// });
///
/// decoder.configure({
///   codec: 'avc1.42001E'
/// });
///
/// decoder.decode(chunk);
/// await decoder.flush();
/// ```
#[napi]
pub struct VideoDecoder {
  inner: Arc<Mutex<VideoDecoderInner>>,
  /// Separate lock for EventTarget state to avoid lock contention with decode operations.
  /// This allows addEventListener to complete immediately even when worker holds inner lock.
  event_state: Arc<RwLock<CodecEventState>>,
  /// Output callback reference - stored for synchronous calls from main thread (in flush resolver)
  /// Wrapped in Rc to allow sharing with spawn_future_with_callback closure
  /// (Rc is !Send but that's OK - the callback runs on the main thread)
  output_callback_ref: Rc<FunctionRef<VideoFrame, UnknownReturnValue>>,
  /// Error callback reference - prevents GC from collecting the error callback
  /// (weak ThreadsafeFunction alone can be collected on slow platforms like armv7 QEMU)
  #[allow(dead_code)]
  error_callback_ref: Rc<FunctionRef<Error, UnknownReturnValue>>,
  /// Channel sender for worker commands (wrapped in Arc for Weak references in microtasks)
  command_sender: Option<Arc<Sender<WorkerCommand>>>,
  /// Worker thread handle
  worker_handle: Option<JoinHandle<()>>,
  /// Shared cancellation: close()/reset() advance it before taking the lock
  epoch: CodecEpoch,
  /// The current worker's token; cancelled once close()/reset() runs
  cancel: CancelToken,
  /// close() ran. Together with a delivered error, this is "closed" as JS sees it.
  closed: bool,
}

impl Drop for VideoDecoder {
  fn drop(&mut self) {
    // Signal worker to stop
    self.command_sender = None;

    // Wait for worker to finish (brief block, necessary for safety)
    if let Some(handle) = self.worker_handle.take() {
      let _ = handle.join();
    }
  }
}

#[napi]
impl VideoDecoder {
  /// Create a new VideoDecoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    #[napi(
      ts_arg_type = "{ output: (frame: VideoFrame) => void, error: (error: DOMException) => void }"
    )]
    init: VideoDecoderInit,
  ) -> Result<Self> {
    let event_state = Arc::new(RwLock::new(CodecEventState::default()));
    let inner = VideoDecoderInner {
      state: CodecState::Unconfigured,
      chunk_format: None,
      decode_queue_size: 0,
      output_callback: init.output,
      event_state: event_state.clone(),
      keyframe_received: false,
      failure_name: None,
      flushes: FlushTracker::default(),
      output_delivery: OutputDelivery::new(&env)?,
      pending_frames: Vec::new(),
      worker: Weak::new(),
      epoch: init.epoch.clone(),
      generation: init.epoch.current(),
    };

    let inner = Arc::new(Mutex::new(inner));

    // An unsupported config that configure() reported still closes the decoder
    // when its error reaches JS after reset(), as in Chrome.
    init
      .epoch
      .set_close_on_error(&inner, &event_state, |inner, env, events, name| {
        inner.close_codec(env, events, Some(name));
      });

    let cancel = init.epoch.token();
    let mut decoder = Self {
      inner,
      event_state,
      output_callback_ref: Rc::new(init.output_ref),
      error_callback_ref: Rc::new(init.error_ref),
      command_sender: None,
      worker_handle: None,
      epoch: init.epoch,
      cancel,
      closed: false,
    };
    decoder.start_worker()?;
    Ok(decoder)
  }

  /// Starts the worker of the current generation.
  fn start_worker(&mut self) -> Result<()> {
    let (sender, handle) = Worker::spawn(&self.inner, &self.event_state, self.cancel.clone());
    let sender = Arc::new(sender);
    self.lock()?.worker = Arc::downgrade(&sender);
    self.command_sender = Some(sender);
    self.worker_handle = Some(handle);
    Ok(())
  }

  fn lock(&self) -> Result<MutexGuard<'_, VideoDecoderInner>> {
    self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))
  }

  /// Sends a command to the worker from a microtask, so commands keep the order of the calls that
  /// made them. close() and reset() drop those still waiting: they cancel the token, and the
  /// microtask holds the channel weakly. Returns false when the decoder is closed.
  fn enqueue(&self, env: &Env, command: WorkerCommand) -> Result<bool> {
    let Some(sender) = &self.command_sender else {
      return Ok(false);
    };
    let sender = Arc::downgrade(sender);
    let cancel = self.cancel.clone();
    PromiseRaw::resolve(env, ())?.then(move |_| {
      if !cancel.is_cancelled()
        && let Some(sender) = sender.upgrade()
      {
        let _ = sender.send(command);
      }
      Ok(())
    })?;
    Ok(true)
  }

  /// Get decoder state
  #[napi(getter)]
  pub fn state(&self) -> Result<CodecState> {
    Ok(self.lock()?.state)
  }

  /// Get number of pending decode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn decode_queue_size(&self) -> Result<u32> {
    let current = self.lock()?.decode_queue_size;
    Ok(CodecEventState::visible_queue_size(
      &self.event_state,
      current,
    ))
  }

  /// Set the dequeue event handler (per WebCodecs spec)
  ///
  /// The dequeue event fires when decodeQueueSize decreases,
  /// allowing backpressure management.
  #[napi(
    setter,
    ts_args_type = "callback: ((event: Event) => unknown) | undefined | null"
  )]
  pub fn set_ondequeue(
    &self,
    env: &Env,
    this: This,
    callback: Option<FunctionRef<Unknown<'static>, UnknownReturnValue>>,
  ) -> Result<()> {
    CodecEventState::set_ondequeue_handler(&self.event_state, env, this.object, callback)
  }

  /// Get the dequeue event handler (per WebCodecs spec)
  #[napi(getter, ts_return_type = "((event: Event) => unknown) | null")]
  pub fn get_ondequeue<'env>(
    &self,
    env: &'env Env,
  ) -> Result<Option<Function<'env, Unknown<'static>, UnknownReturnValue>>> {
    let state = self
      .event_state
      .read()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    match state.ondequeue() {
      Some(refr) => Ok(
        crate::webcodecs::event_target::upgrade_ref(env, refr)?
          .map(|v| unsafe { v.cast::<Function<'env, Unknown<'static>, UnknownReturnValue>>() })
          .transpose()?,
      ),
      None => Ok(None),
    }
  }

  /// Configure the decoder
  ///
  /// On a configured decoder, the frames of every chunk decoded before come out before the new
  /// config takes effect.
  ///
  /// `hardwareAcceleration: 'prefer-hardware'` uses the platform's decoder where there is one, and
  /// software otherwise. `'no-preference'` uses software.
  #[napi]
  pub fn configure(&mut self, env: Env, config: VideoDecoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-videodecoder-configure
    if let Some(message) = invalid_config(&config) {
      return throw_type_error_unit(&env, &message);
    }
    let plan = DecoderPlan::resolve(&config);

    let mut inner = self.lock()?;
    if inner.state == CodecState::Closed {
      return throw_invalid_state_error(&env, "Decoder is closed");
    }
    // Nothing to drain: like Chrome, the error is on its way when configure() returns, and reset()
    // does not stop it.
    if inner.state == CodecState::Unconfigured
      && let Err(message) = &plan
    {
      inner.report_configure_error(&format!("NotSupportedError: {message}"));
      return Ok(());
    }
    // W3C spec: configure() requires a key chunk from now on, not from when the worker gets to it.
    inner.keyframe_received = false;
    inner.chunk_format = plan.as_ref().ok().map(|plan| (plan.codec, plan.framing));
    inner.state = CodecState::Configured;
    drop(inner);

    self.enqueue(&env, WorkerCommand::Configure(Box::new(plan)))?;
    Ok(())
  }

  /// Decode an encoded video chunk
  #[napi]
  pub fn decode(&self, env: Env, chunk: &EncodedVideoChunk) -> Result<()> {
    {
      let mut inner = self.lock()?;

      // W3C spec: throw InvalidStateError if not configured or closed
      if inner.state == CodecState::Closed {
        return throw_invalid_state_error(&env, "Cannot decode with a closed codec");
      }
      if inner.state != CodecState::Configured {
        return throw_invalid_state_error(&env, "Cannot decode with an unconfigured codec");
      }

      // W3C spec: throw DataError when the first chunk is not a key frame, or only claims to be
      if !inner.keyframe_received {
        if let Some(message) = inner.key_chunk_error(chunk) {
          return throw_data_error(&env, message);
        }
        inner.keyframe_received = true;
      }

      inner.decode_queue_size += 1;
      if let Ok(mut es) = self.event_state.write() {
        es.note_enqueue(&env);
      }
    }

    if !self.enqueue(&env, WorkerCommand::Decode(chunk.inner.clone()))? {
      return Err(Error::new(
        Status::GenericFailure,
        "Decoder has been closed",
      ));
    }
    Ok(())
  }

  /// Flush the decoder
  /// Returns a Promise that resolves when flushing is complete
  ///
  /// Uses spawn_future_with_callback to check abort flag synchronously in the resolver.
  /// This ensures that if reset() is called from a callback, the abort flag is checked
  /// AFTER the callback returns, allowing flush() to return AbortError.
  #[napi(ts_return_type = "Promise<void>")]
  pub fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    // Create abort flag for this flush operation
    let flush_abort = Arc::new(FlushAbort::default());
    let (response_sender, response_receiver) = channel::bounded::<Result<()>>(1);

    // W3C spec: Check state upfront and return rejected promise with appropriate error
    // (not throw synchronously - flush() should always return a promise)
    let mut queue_flush = true;
    let flush_id = {
      let mut inner = self.lock()?;

      if inner.state == CodecState::Closed {
        let (error_name, error_msg) = match inner.failure_name {
          Some(name) if !self.epoch.error_delivered() => (name, "Decode error occurred"),
          _ => {
            return reject_with_dom_exception_async(
              env,
              DOMExceptionName::InvalidStateError,
              "Cannot flush a closed codec",
            );
          }
        };
        let flush_id = inner
          .flushes
          .register(response_sender.clone(), flush_abort.clone());
        let result = Err(Error::new(
          Status::GenericFailure,
          format!("{}: {}", error_name.as_str(), error_msg),
        ));
        match inner
          .epoch
          .defer_flush(inner.generation, response_sender.clone(), result)
        {
          Ok(()) => {
            queue_flush = false;
            flush_id
          }
          Err(flush) => {
            inner.flushes.finish(flush_id);
            drop(flush);
            return reject_with_dom_exception_async(env, error_name, error_msg);
          }
        }
      } else if inner.state == CodecState::Unconfigured {
        return reject_with_dom_exception_async(
          env,
          DOMExceptionName::InvalidStateError,
          "Cannot flush an unconfigured codec",
        );
      } else {
        // W3C spec: flush() sets [[key chunk required]] = true synchronously,
        // so a delta chunk decoded after flush() must throw DataError.
        inner.keyframe_received = false;
        inner
          .flushes
          .register(response_sender.clone(), flush_abort.clone())
      }
    };

    if queue_flush && !self.enqueue(env, WorkerCommand::Flush(response_sender))? {
      self.lock()?.flushes.finish(flush_id);
      return reject_with_dom_exception_async(
        env,
        DOMExceptionName::InvalidStateError,
        "Cannot flush a closed codec",
      );
    }

    // Clone references for the callback closure
    let inner_clone = self.inner.clone();
    let output_callback_ref = self.output_callback_ref.clone();
    let output_delivery = self.lock()?.output_delivery.clone();

    env.spawn_future_with_callback(
      async move {
        // Wait for worker response in a blocking thread
        let result = spawn_blocking(move || {
          response_receiver
            .recv()
            .map_err(|_| Error::new(Status::GenericFailure, "Worker thread terminated"))?
        })
        .await
        .map_err(|join_error| {
          Error::new(
            Status::GenericFailure,
            format!("Flush failed: {}", join_error),
          )
        })
        .flatten();

        Ok((result, inner_clone, flush_abort, flush_id))
      },
      move |env, (result, inner, abort, flush_id)| {
        let mut result = Some(result);
        output_delivery.after_delivered(env, abort.clone(), move |env| {
          // Drain pending frames and call output callback SYNCHRONOUSLY
          // This runs on the main thread with Env access
          let frames = {
            let mut guard = inner
              .lock()
              .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
            // Migration locks inner before tracking outputs, so this recheck is atomic with the drain.
            if !abort.is_aborted() && !guard.output_delivery.is_delivered() {
              return Ok(DeliveryCompletion::Retry);
            }
            guard.flushes.begin_output_delivery(flush_id);
            if abort.is_aborted() {
              Vec::new()
            } else {
              std::mem::take(&mut guard.pending_frames)
            }
          };

          // Call output callback for each frame synchronously
          // If callback calls reset(), abort will be set before next iteration
          let mut recovered = Vec::new();
          let callback_result = (|| -> Result<()> {
            let callback = output_callback_ref.borrow_back(env)?;
            let mut frames = frames.into_iter();
            while let Some(frame) = frames.next() {
              // Check abort flag before each callback - exit early if reset() was called
              if abort.is_aborted() {
                break;
              }
              if let Err(error) = callback.call(frame) {
                if !abort.is_aborted() {
                  recovered = frames.collect();
                }
                return Err(error);
              }
            }
            Ok(())
          })();

          // Always release this operation, including when the JS callback throws.
          {
            let mut guard = inner
              .lock()
              .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
            if !recovered.is_empty() {
              let recovered = recovered.into_iter().map(buffered_output).collect();
              guard.epoch.recover_flush_outputs(
                &guard.output_callback,
                guard.generation,
                recovered,
                &guard.output_delivery,
              );
            }
            guard.flushes.finish(flush_id);
          }
          callback_result?;

          // Check abort flag after draining all frames
          // close()/reset() abort the flush; an error that closed the codec fails it
          if abort.is_aborted() {
            let (name, message) = abort.rejection();
            return Err(native_dom_exception_rejection_error(env, name, message)?);
          }

          // Worker errors carry their DOMException name as a message prefix
          let result = result
            .take()
            .expect("flush result consumed only on final completion");
          match result {
            Ok(()) => Ok(DeliveryCompletion::Complete),
            Err(error) => Err(dom_exception_rejection_error(env, error)?),
          }
        })
      },
    )
  }

  /// Reset the decoder
  #[napi]
  pub fn reset(&mut self, env: Env) -> Result<()> {
    // W3C spec: throw InvalidStateError if closed. A worker error JS has not
    // seen yet does not count: Chrome only closes the codec when the error
    // callback runs, and reset() drops that error.
    if self.closed || self.epoch.error_delivered() {
      return throw_invalid_state_error(&env, "Cannot reset a closed codec");
    }

    // Cancel before waiting for the lock: the worker finishes at most the
    // operation in progress, drops the rest of its queue, and nothing it
    // queued for JS (outputs, errors) is delivered. A dequeue event already
    // scheduled still runs, as in Chrome (see CodecEventState::clear_queue).
    let generation = self.epoch.advance();

    // Drop sender to signal worker to stop. Pending microtasks hold only Weak
    // references, so the channel disconnects after they observe the cancelled token.
    // Do not join here: the old worker may be waiting on a JS callback.
    drop(self.command_sender.take());
    drop(self.worker_handle.take()); // Detach old worker thread

    let mut inner = self.lock()?;
    inner.flushes.abort_all();
    inner.state = CodecState::Unconfigured;
    inner.chunk_format = None;
    let cleared_queue = inner.decode_queue_size as usize;
    inner.decode_queue_size = 0;
    CodecEventState::clear_queue(&self.event_state, &env, cleared_queue);
    inner.keyframe_received = false;
    inner.failure_name = None;
    inner.flushes.clear();
    inner.pending_frames.clear();

    // Serve the new generation. The detached pre-reset worker keeps its old,
    // now cancelled token, so it cannot resume against the new state.
    inner.generation = generation;
    drop(inner);
    self.cancel = self.epoch.token();
    self.start_worker()
  }

  /// Close the decoder
  #[napi]
  pub fn close(&mut self, env: Env) -> Result<()> {
    // W3C spec: throw InvalidStateError if already closed. A worker error JS
    // has not seen yet does not count (see reset()); close() drops that error.
    if self.closed || self.epoch.error_delivered() {
      return throw_invalid_state_error(&env, "Cannot close an already closed codec");
    }
    self.closed = true;
    self.epoch.mark_closed();

    // Cancel before waiting for the worker: it finishes at most the operation
    // in progress and drops the rest of its queue, and nothing it queued for
    // JS (outputs, errors) is delivered. A dequeue event already scheduled
    // still runs, as in Chrome (see CodecEventState::clear_queue).
    self.epoch.advance();

    // Drop sender to stop accepting new commands and close channel.
    // With Weak references in microtasks, dropping Arc<Sender> immediately closes the channel
    // even if there are pending microtasks (they use Weak which can't keep the channel alive).
    self.command_sender = None;

    // Now safe to join worker - channel is closed and the worker is cancelled, so it
    // exits after the operation in progress. This prevents resource contention where
    // old worker is still holding FFmpeg resources while new decoder is being created.
    if let Some(handle) = self.worker_handle.take() {
      let _ = handle.join();
    }

    let mut inner = self.lock()?;

    // Aborts the flush promises too, even when their deferred send microtask
    // lost the command sender above.
    inner.close_codec(&env, &self.event_state, None);

    Ok(())
  }

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Throws TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: VideoDecoderConfig,
  ) -> Result<PromiseRaw<'env, VideoDecoderSupport>> {
    // https://w3c.github.io/webcodecs/#dom-videodecoder-isconfigsupported
    if let Some(message) = invalid_config(&config) {
      return reject_with_type_error(env, &message);
    }
    env.spawn_future(async move {
      // What configure() does: resolve the config, then open a decoder for it.
      let supported = match DecoderPlan::resolve(&config) {
        Ok(plan) => spawn_blocking(move || DecoderSession::open(plan).is_ok())
          .await
          .map_err(|error| Error::new(Status::GenericFailure, error.to_string()))?,
        Err(_) => false,
      };
      Ok(VideoDecoderSupport { supported, config })
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
  /// Uses separate RwLock to avoid blocking on decode operations
  #[napi(
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: VideoDecoderAddEventListenerOptions | undefined | null"
  )]
  pub fn add_event_listener(
    &self,
    env: Env,
    this: This,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<VideoDecoderAddEventListenerOptions>,
  ) -> Result<()> {
    let once = options.as_ref().and_then(|o| o.once).unwrap_or(false);
    let capture = options.as_ref().and_then(|o| o.capture).unwrap_or(false);
    CodecEventState::add_event_listener(
      &self.event_state,
      &env,
      this.object,
      &event_type,
      callback,
      once,
      capture,
    )
  }

  /// Remove an event listener for the specified event type
  #[napi(
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: VideoDecoderEventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<VideoDecoderEventListenerOptions>,
  ) -> Result<()> {
    let capture = options.as_ref().and_then(|o| o.capture).unwrap_or(false);
    CodecEventState::remove_event_listener(&self.event_state, &env, &event_type, &callback, capture)
  }

  /// Dispatch an event to all registered listeners
  #[napi]
  pub fn dispatch_event(&self, env: Env, event_type: String) -> Result<bool> {
    crate::webcodecs::event_target::dispatch(&env, &self.event_state, &event_type);
    Ok(true) // Event was not cancelled
  }
}
