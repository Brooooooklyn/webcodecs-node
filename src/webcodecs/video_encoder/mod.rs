//! VideoEncoder - WebCodecs API implementation
//!
//! See: https://w3c.github.io/webcodecs/#videoencoder-interface
//!
//! This file holds the class and what runs on the JS thread. `config` resolves a
//! VideoEncoderConfig, `worker` runs the queued control messages on the encoder session of
//! `crate::codec::encoder`, and `output` turns its packets into chunks.

mod codec;
mod config;
mod hardware;
mod output;
mod state;
mod types;
mod worker;

use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::thread::JoinHandle;

use crossbeam::channel::{self, Sender};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;

use crate::webcodecs::codec_epoch::{
  CancelToken, CodecEpoch, GatedOutput, buffered_output, gated_output,
};
use crate::webcodecs::error::{
  DOMExceptionName, dom_exception_rejection_error, native_dom_exception_rejection_error,
  throw_data_error, throw_invalid_state_error, throw_type_error_unit,
};
use crate::webcodecs::event_target::CodecEventState;
use crate::webcodecs::flush_tracker::{FlushAbort, FlushTracker};
use crate::webcodecs::output_delivery::{DeliveryCompletion, OutputDelivery};
use crate::webcodecs::promise_reject::{reject_with_dom_exception_async, reject_with_type_error};
use crate::webcodecs::{EncodedVideoChunk, VideoEncoderConfig, VideoFrame, VideoPixelFormat};

pub(crate) use hardware::devices as hardware_devices;
use output::Orientation;
use state::VideoEncoderInner;
pub use types::*;
use worker::{EncodeRequest, Worker, WorkerCommand};

type OutputFunction =
  FunctionRef<FnArgs<(EncodedVideoChunk, EncodedVideoChunkMetadata)>, UnknownReturnValue>;

/// VideoEncoder init dictionary per WebCodecs spec
pub struct VideoEncoderInit {
  /// Output callback - called when encoded chunk is available (ThreadsafeFunction for worker)
  pub(crate) output: GatedOutput,
  /// Output callback reference - stored for synchronous calls from main thread
  pub output_ref: OutputFunction,
  /// Error callback reference - prevents GC from collecting the error callback
  pub error_ref: FunctionRef<Error, UnknownReturnValue>,
  /// Cancellation shared with the gated callbacks above
  pub(crate) epoch: CodecEpoch,
}

impl FromNapiValue for VideoEncoderInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // W3C spec: throw TypeError if required callbacks are missing
    // Get output callback as Function first, then create both FunctionRef and ThreadsafeFunction
    let output_func: Function<
      FnArgs<(EncodedVideoChunk, EncodedVideoChunkMetadata)>,
      UnknownReturnValue,
    > = match obj.get_named_property("output") {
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
    let output = gated_output(&env_wrapper, output_func.raw(), error_func.raw(), &epoch)?;

    Ok(VideoEncoderInit {
      output,
      output_ref,
      error_ref,
      epoch,
    })
  }
}

/// VideoEncoder - WebCodecs-compliant video encoder
///
/// Encodes VideoFrame objects into EncodedVideoChunk objects using FFmpeg.
///
/// Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
///
/// Example:
/// ```javascript
/// const encoder = new VideoEncoder({
///   output: (chunk, metadata) => { console.log('encoded chunk', chunk); },
///   error: (e) => { console.error('error', e); }
/// });
///
/// encoder.configure({
///   codec: 'avc1.640028',
///   width: 1920,
///   height: 1080,
///   bitrate: 5_000_000
/// });
///
/// encoder.encode(frame);
/// await encoder.flush();
/// ```
#[napi]
pub struct VideoEncoder {
  inner: Arc<Mutex<VideoEncoderInner>>,
  /// Has its own lock, so that event listeners never wait for the codec state
  event_state: Arc<RwLock<CodecEventState>>,
  /// Output callback reference - stored for synchronous calls from main thread (in flush resolver)
  /// Wrapped in Rc to allow sharing with spawn_future_with_callback closure
  /// (Rc is !Send but that's OK - the callback runs on the main thread)
  output_callback_ref: Rc<OutputFunction>,
  /// Error callback reference - prevents GC from collecting the error callback
  /// (weak ThreadsafeFunction alone can be collected on slow platforms like armv7 QEMU)
  _error_callback_ref: FunctionRef<Error, UnknownReturnValue>,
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

impl Drop for VideoEncoder {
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
impl VideoEncoder {
  /// Create a new VideoEncoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    #[napi(
      ts_arg_type = "{ output: (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => void, error: (error: DOMException) => void }"
    )]
    init: VideoEncoderInit,
  ) -> Result<Self> {
    let event_state = Arc::new(RwLock::new(CodecEventState::default()));
    let inner = Arc::new(Mutex::new(VideoEncoderInner {
      state: CodecState::Unconfigured,
      encode_queue_size: 0,
      output_callback: init.output,
      event_state: event_state.clone(),
      failure_name: None,
      flushes: FlushTracker::default(),
      output_delivery: OutputDelivery::new(&env)?,
      pending_chunks: Vec::new(),
      session_orientation: None,
      epoch: init.epoch.clone(),
      generation: init.epoch.current(),
      worker: Weak::new(),
    }));

    // An unsupported config that configure() reported still closes the encoder
    // when its error reaches JS after reset(), as in Chrome.
    init
      .epoch
      .set_close_on_error(&inner, &event_state, |inner, env, _, name| {
        inner.close_codec(env, Some(name));
      });

    let cancel = init.epoch.token();
    let mut encoder = Self {
      inner,
      event_state,
      output_callback_ref: Rc::new(init.output_ref),
      _error_callback_ref: init.error_ref,
      command_sender: None,
      worker_handle: None,
      epoch: init.epoch,
      cancel,
      closed: false,
    };
    encoder.start_worker()?;
    Ok(encoder)
  }

  fn lock(&self) -> Result<MutexGuard<'_, VideoEncoderInner>> {
    self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))
  }

  /// Start a worker that serves the current generation.
  fn start_worker(&mut self) -> Result<()> {
    let (sender, handle) = Worker::spawn(&self.inner, self.cancel.clone());
    let sender = Arc::new(sender);
    self.lock()?.worker = Arc::downgrade(&sender);
    self.command_sender = Some(sender);
    self.worker_handle = Some(handle);
    Ok(())
  }

  /// Send a command to the worker from a microtask, as the spec queues control messages. All of
  /// them take this way, which keeps their order. Returns whether there is a worker.
  ///
  /// The microtask holds the sender weakly, so close() can end the channel at once.
  fn enqueue(&self, env: &Env, command: WorkerCommand) -> Result<bool> {
    let Some(sender) = &self.command_sender else {
      return Ok(false);
    };
    let sender = Arc::downgrade(sender);
    let cancel = self.cancel.clone();
    PromiseRaw::resolve(env, ())?.then(move |_| {
      // Skip if reset()/close() ran since, then check the channel is still open
      if !cancel.is_cancelled()
        && let Some(sender) = sender.upgrade()
      {
        let _ = sender.send(command);
      }
      Ok(())
    })?;
    Ok(true)
  }

  /// Get encoder state
  #[napi(getter)]
  pub fn state(&self) -> Result<CodecState> {
    Ok(self.lock()?.state)
  }

  /// Get number of pending encode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn encode_queue_size(&self) -> Result<u32> {
    Ok(self.lock()?.encode_queue_size)
  }

  /// Set the dequeue event handler (per WebCodecs spec)
  ///
  /// The dequeue event fires when encodeQueueSize decreases,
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

  /// Configure the encoder
  ///
  /// On a configured encoder, the chunks of every frame encoded before come out before the new
  /// config takes effect. If only `bitrate` or `framerate` change, encoders that can do so take
  /// them without a key frame.
  #[napi]
  pub fn configure(&mut self, env: Env, config: VideoEncoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-videoencoder-configure
    if let Some(message) = config::type_error(&config) {
      return throw_type_error_unit(&env, message);
    }
    let resolved = config::resolve(&config);

    let mut inner = self.lock()?;
    if inner.state == CodecState::Closed {
      return throw_invalid_state_error(&env, "Encoder is closed");
    }
    // No work to finish first: like Chrome, the error is on its way when configure() returns, and
    // reset() does not stop it.
    if inner.state == CodecState::Unconfigured
      && let Err(message) = &resolved
    {
      inner.report_configure_error(&format!("NotSupportedError: {message}"));
      return Ok(());
    }
    // The next frame may have another orientation, whenever the worker gets to this config.
    inner.session_orientation = None;
    inner.state = CodecState::Configured;
    drop(inner);

    self.enqueue(&env, WorkerCommand::Configure(Box::new(resolved)))?;
    Ok(())
  }

  /// Encode a frame
  #[napi]
  pub fn encode(
    &self,
    env: Env,
    frame: &VideoFrame,
    options: Option<VideoEncoderEncodeOptions>,
  ) -> Result<()> {
    // W3C spec: throw TypeError if frame is closed
    if frame.closed()? {
      return throw_type_error_unit(&env, "Cannot encode a closed VideoFrame");
    }
    let Some(rect) = frame.visible_rect()? else {
      return throw_type_error_unit(&env, "Cannot encode a closed VideoFrame");
    };
    let orientation = Orientation {
      rotation: frame.rotation()?,
      flip: frame.flip()?,
    };

    {
      let mut inner = self.lock()?;

      // W3C spec: throw InvalidStateError if not configured or closed
      if inner.state == CodecState::Closed {
        return throw_invalid_state_error(&env, "Cannot encode with a closed codec");
      }
      if inner.state != CodecState::Configured {
        return throw_invalid_state_error(&env, "Cannot encode with an unconfigured codec");
      }

      // W3C spec: the first frame encoded after configure() establishes the
      // session orientation; a frame with a different orientation is rejected
      // with a non-fatal DataError (thrown synchronously, before queueing).
      if *inner.session_orientation.get_or_insert(orientation) != orientation {
        return throw_data_error(
          &env,
          "Frame orientation differs from the session orientation",
        );
      }

      inner.encode_queue_size += 1;
      if let Ok(mut es) = self.event_state.write() {
        es.note_enqueue(&env);
      }
    }

    let request = EncodeRequest {
      frame: frame.frame_arc(),
      is_padded_rgb: matches!(
        frame.format()?,
        Some(VideoPixelFormat::RGBX | VideoPixelFormat::BGRX)
      ),
      visible_rect: [rect.x(), rect.y(), rect.width(), rect.height()].map(|value| value as u32),
      timestamp: frame.timestamp()?,
      duration: frame.duration()?,
      options: options.unwrap_or_default(),
      orientation,
      color_space: frame.color_space()?.to_init(),
    };
    if !self.enqueue(&env, WorkerCommand::Encode(Box::new(request)))? {
      return Err(Error::new(
        Status::GenericFailure,
        "Encoder has been closed",
      ));
    }
    Ok(())
  }

  /// Flush the encoder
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
        // A failed-state flush joins the error tail too: the error callback
        // may still be behind outputs, and a one-tick rejection can overtake it.
        let (error_name, error_msg) = match inner.failure_name {
          Some(name) if !self.epoch.error_delivered() => (name, "Encode error occurred"),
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
          // Drain pending chunks and call output callback SYNCHRONOUSLY
          // This runs on the main thread with Env access
          let chunks = {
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
              std::mem::take(&mut guard.pending_chunks)
            }
          };

          // Call output callback for each chunk synchronously
          // If callback calls reset(), abort will be set before next iteration
          let mut recovered = Vec::new();
          let callback_result = (|| -> Result<()> {
            let callback = output_callback_ref.borrow_back(env)?;
            let mut chunks = chunks.into_iter();
            while let Some((chunk, metadata)) = chunks.next() {
              // Check abort flag before each callback - exit early if reset() was called
              if abort.is_aborted() {
                break;
              }
              if let Err(error) = callback.call((chunk, metadata).into()) {
                if !abort.is_aborted() {
                  recovered = chunks.collect();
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
              let recovered = recovered
                .into_iter()
                .map(|(chunk, metadata)| buffered_output(FnArgs::from((chunk, metadata))))
                .collect();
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

          // Check abort flag after draining all chunks
          // close()/reset() abort the flush; an error that closed the codec fails it
          if abort.is_aborted() {
            let (name, message) = abort.rejection();
            return Err(native_dom_exception_rejection_error(env, name, message)?);
          }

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

  /// Reset the encoder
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

    // Drop sender to signal worker to stop, and let it finish on its own: a frame in progress
    // can take a while.
    drop(self.command_sender.take());
    drop(self.worker_handle.take());

    let mut inner = self.lock()?;
    inner.flushes.abort_all();
    inner.state = CodecState::Unconfigured;
    let cleared_queue = inner.encode_queue_size as usize;
    inner.encode_queue_size = 0;
    CodecEventState::clear_queue(&self.event_state, &env, cleared_queue);
    inner.failure_name = None;
    inner.session_orientation = None;
    inner.flushes.clear();
    inner.pending_chunks.clear();

    // Serve the new generation. The detached pre-reset worker keeps its old,
    // now cancelled token, so it cannot resume against the new state.
    inner.generation = generation;
    drop(inner);
    self.cancel = self.epoch.token();
    self.start_worker()
  }

  /// Close the encoder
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

    // Close the channel. Pending microtasks hold the sender weakly and cannot keep it open.
    self.command_sender = None;

    // Now safe to join worker - channel is closed and the worker is cancelled, so it
    // exits after the operation in progress. This prevents resource contention where
    // old worker is still holding FFmpeg resources while new encoder is being created.
    if let Some(handle) = self.worker_handle.take() {
      let _ = handle.join();
    }

    // Aborts the flush promises too, even when their deferred send microtask
    // lost the command sender above.
    self.lock()?.close_codec(&env, None);
    Ok(())
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
  /// Uses separate RwLock to avoid blocking on encode operations
  #[napi(
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AddEventListenerOptions | undefined | null"
  )]
  pub fn add_event_listener(
    &self,
    env: Env,
    this: This,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AddEventListenerOptions>,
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: EventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<EventListenerOptions>,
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

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Throws TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: VideoEncoderConfig,
  ) -> Result<PromiseRaw<'env, VideoEncoderSupport>> {
    // https://w3c.github.io/webcodecs/#dom-videoencoder-isconfigsupported
    if let Some(message) = config::type_error(&config) {
      return reject_with_type_error(env, message);
    }
    env.spawn_future(async move {
      Ok(VideoEncoderSupport {
        supported: config::resolve(&config).is_ok(),
        config,
      })
    })
  }
}
