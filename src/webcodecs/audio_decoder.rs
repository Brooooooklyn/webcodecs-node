//! AudioDecoder - WebCodecs API implementation
//!
//! Provides audio decoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audiodecoder-interface

use crate::codec::CodecError;
use crate::codec::audio::{AudioDecoderSession, AudioDecoderSettings, DecodedAudio};
use crate::webcodecs::audio_config::{ConfigError, check_decoder, resolve_decoder};
use crate::webcodecs::codec_epoch::{
  CancelToken, CodecEpoch, ErrorOrigin, GatedOutput, buffered_output, gated_output,
};
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunkInner;
use crate::webcodecs::error::{
  DOMExceptionName, dom_exception_rejection_error, native_dom_exception_rejection_error,
  throw_data_error, throw_invalid_state_error, throw_type_error_unit,
};
use crate::webcodecs::flush_tracker::{FlushAbort, FlushTracker};
use crate::webcodecs::output_delivery::{DeliveryCompletion, OutputDelivery};
use crate::webcodecs::promise_reject::{reject_with_dom_exception_async, reject_with_type_error};
use crate::webcodecs::{AudioData, AudioDecoderConfig, AudioDecoderSupport, EncodedAudioChunk};
use crossbeam::channel::{self, Receiver, Sender};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

use super::event_target::CodecEventState;
use super::video_encoder::CodecState;

/// Output callback: wakes the gate for one output queued with
/// `CodecEpoch::send_output` (see codec_epoch.rs).
type OutputCallback = GatedOutput;

/// Options for addEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AudioDecoderAddEventListenerOptions {
  pub capture: Option<bool>,
  pub once: Option<bool>,
  pub passive: Option<bool>,
}

/// Options for removeEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AudioDecoderEventListenerOptions {
  pub capture: Option<bool>,
}

/// Commands sent to the worker thread
enum DecoderCommand {
  /// Decode an audio chunk
  Decode {
    chunk: Arc<RwLock<Option<EncodedAudioChunkInner>>>,
    timestamp: i64,
  },
  /// Flush the decoder and send result back via response channel
  Flush(Sender<Result<()>>),
  /// Replace the decoder
  Reconfigure(AudioDecoderSettings),
}

/// AudioDecoder init dictionary per WebCodecs spec
pub struct AudioDecoderInit {
  /// Output callback - called when decoded audio is available (ThreadsafeFunction for worker)
  pub output: OutputCallback,
  /// Output callback reference - stored for synchronous calls from main thread
  pub output_ref: FunctionRef<AudioData, UnknownReturnValue>,
  /// Error callback reference - prevents GC from collecting the error callback
  pub error_ref: FunctionRef<Error, UnknownReturnValue>,
  /// Cancellation shared with the gated callbacks above
  pub(crate) epoch: CodecEpoch,
}

impl FromNapiValue for AudioDecoderInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // W3C spec: throw TypeError if required callbacks are missing
    // Get output callback as Function first, then create both FunctionRef and ThreadsafeFunction
    let output_func: Function<AudioData, UnknownReturnValue> =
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

    Ok(AudioDecoderInit {
      output,
      output_ref,
      error_ref,
      epoch,
    })
  }
}

/// Internal decoder state
struct AudioDecoderInner {
  state: CodecState,
  /// The configured decoder, replaced on the worker when its turn comes
  session: Option<AudioDecoderSession>,
  /// Number of pending decode operations (for decodeQueueSize)
  decode_queue_size: u32,
  /// Output callback (required per spec)
  output_callback: OutputCallback,
  /// Error callback (required per spec)
  /// The codec's event state: report_error orders the error callback before
  /// the dequeue events that come due meanwhile.
  event_state: Arc<RwLock<CodecEventState>>,
  /// Name of the error that closed the decoder (for flush error propagation)
  failure_name: Option<DOMExceptionName>,
  /// Whether a key chunk has been decoded since the last configure (spec: [[key chunk required]])
  keyframe_received: bool,
  /// Pending flush operations, tracked independently for overlapping calls.
  flushes: FlushTracker,
  /// Outputs sent through the threadsafe output callback, awaited by flush().
  output_delivery: Arc<OutputDelivery>,
  /// Queue of decoded audio data waiting to be delivered via output callback
  /// Worker pushes data here during flush; flush() drains them synchronously via FunctionRef
  pending_data: Vec<AudioData>,
  /// Shared with the codec, its workers and its gated callbacks
  epoch: CodecEpoch,
  /// Generation this state serves. Outputs and errors are tagged with it;
  /// dequeue events are not (see `CodecEventState::clear_queue`). reset()
  /// moves it to the new generation once it holds the lock.
  generation: u32,
}

impl AudioDecoderInner {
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
    self.session = None;
    self.state = CodecState::Closed;
    self.failure_name = failure;
    self.pending_data.clear();
    let cleared_queue = self.decode_queue_size as usize;
    self.decode_queue_size = 0;
    CodecEventState::clear_queue(event_state, env, cleared_queue);
  }

  /// Worker: hand decoded audio to JS, or keep it for the flush that waits for it
  fn deliver(&mut self, outputs: Vec<DecodedAudio>, for_flush: bool) {
    for output in outputs {
      let data = AudioData::from_internal(output.frame, output.timestamp);
      if for_flush || self.flushes.should_buffer_outputs() {
        self.pending_data.push(data);
      } else if !self.is_stale() {
        self.epoch.send_output(
          &self.output_callback,
          self.generation,
          buffered_output(data),
          &self.output_delivery,
        );
      }
    }
  }
}

/// AudioDecoder - WebCodecs-compliant audio decoder
///
/// Decodes EncodedAudioChunk objects into AudioData objects using FFmpeg.
///
/// Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
///
/// Example:
/// ```javascript
/// const decoder = new AudioDecoder({
///   output: (data) => { console.log('decoded audio', data); },
///   error: (e) => { console.error('error', e); }
/// });
///
/// decoder.configure({
///   codec: 'opus',
///   sampleRate: 48000,
///   numberOfChannels: 2
/// });
///
/// decoder.decode(chunk);
/// await decoder.flush();
/// ```
#[napi]
pub struct AudioDecoder {
  inner: Arc<Mutex<AudioDecoderInner>>,
  /// Separate lock for event listeners to avoid contention with decode operations
  event_state: Arc<RwLock<CodecEventState>>,
  /// Output callback reference - stored for synchronous calls from main thread (in flush resolver)
  /// Wrapped in Rc to allow sharing with spawn_future_with_callback closure
  /// (Rc is !Send but that's OK - the callback runs on the main thread)
  output_callback_ref: Rc<FunctionRef<AudioData, UnknownReturnValue>>,
  /// Error callback reference - prevents GC from collecting the error callback
  /// (weak ThreadsafeFunction alone can be collected on slow platforms like armv7 QEMU)
  #[allow(dead_code)]
  error_callback_ref: Rc<FunctionRef<Error, UnknownReturnValue>>,
  /// Channel sender for worker commands (wrapped in Arc for Weak references in microtasks)
  command_sender: Option<Arc<Sender<DecoderCommand>>>,
  /// Worker thread handle
  worker_handle: Option<JoinHandle<()>>,
  /// Shared cancellation: close()/reset() advance it before taking the lock
  epoch: CodecEpoch,
  /// The current worker's token; cancelled once close()/reset() runs
  cancel: CancelToken,
  /// close() ran. Together with a delivered error, this is "closed" as JS sees it.
  closed: bool,
}

impl Drop for AudioDecoder {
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
impl AudioDecoder {
  /// Create a new AudioDecoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    #[napi(
      ts_arg_type = "{ output: (data: AudioData) => void, error: (error: DOMException) => void }"
    )]
    init: AudioDecoderInit,
  ) -> Result<Self> {
    let event_state = Arc::new(RwLock::new(CodecEventState::default()));
    let inner = AudioDecoderInner {
      state: CodecState::Unconfigured,
      session: None,
      decode_queue_size: 0,
      output_callback: init.output,
      event_state: event_state.clone(),
      failure_name: None,
      keyframe_received: false,
      flushes: FlushTracker::default(),
      output_delivery: OutputDelivery::new(&env)?,
      pending_data: Vec::new(),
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

    // Create channel for worker commands
    let (sender, receiver) = channel::unbounded();

    // Token the worker checks between commands
    let cancel = init.epoch.token();

    // Spawn worker thread
    let worker_inner = inner.clone();
    let worker_event_state = event_state.clone();
    let worker_cancel = cancel.clone();
    let worker_handle = std::thread::spawn(move || {
      Self::worker_loop(worker_inner, worker_event_state, receiver, worker_cancel);
    });

    Ok(Self {
      inner,
      event_state,
      output_callback_ref: Rc::new(init.output_ref),
      error_callback_ref: Rc::new(init.error_ref),
      command_sender: Some(Arc::new(sender)),
      worker_handle: Some(worker_handle),
      epoch: init.epoch,
      cancel,
      closed: false,
    })
  }

  /// Worker loop that processes commands from the channel
  fn worker_loop(
    inner: Arc<Mutex<AudioDecoderInner>>,
    event_state: Arc<RwLock<CodecEventState>>,
    receiver: Receiver<DecoderCommand>,
    cancel: CancelToken,
  ) {
    while let Ok(command) = receiver.recv() {
      // close()/reset() cancelled this worker: drop the rest of its queue
      if cancel.is_cancelled() {
        // Still process flush commands to send responses, but skip decodes
        if let DecoderCommand::Flush(response_sender) = command {
          let _ = response_sender.send(Err(Error::new(
            Status::GenericFailure,
            "AbortError: The operation was aborted",
          )));
        }
        continue;
      }

      match command {
        DecoderCommand::Decode { chunk, timestamp } => {
          Self::process_decode(&inner, &event_state, chunk, timestamp, &cancel);
        }
        DecoderCommand::Flush(response_sender) => {
          let result = Self::process_flush(&inner, &event_state, &cancel);
          if let Err(flush) = cancel.defer_flush(response_sender, result) {
            flush.send();
          }
        }
        DecoderCommand::Reconfigure(settings) => {
          Self::process_reconfigure(&inner, &event_state, &settings, &cancel);
        }
      }
    }
  }

  /// Process a decode command on the worker thread
  fn process_decode(
    inner: &Arc<Mutex<AudioDecoderInner>>,
    event_state: &Arc<RwLock<CodecEventState>>,
    chunk: Arc<RwLock<Option<EncodedAudioChunkInner>>>,
    timestamp: i64,
    cancel: &CancelToken,
  ) {
    let mut guard = match inner.lock() {
      Ok(g) => g,
      Err(_) => return, // Lock poisoned
    };

    if cancel.is_cancelled() {
      return;
    }

    // Check if decoder is still configured
    if guard.state != CodecState::Configured {
      // Per W3C spec: "cease producing output" - silently discard pending work
      // State could be Unconfigured (reset called) or Closed (close called)
      // Don't call report_error() - that would set state to Closed and invoke error callback
      // Every decode still queued is discarded the same way, so dequeue them all
      // now: one dequeue event, as Chrome fires when it resets the queue.
      guard.dequeue_all(event_state);
      return;
    }

    let inner_lock = match chunk.read() {
      Ok(lock) => lock,
      Err(_) => {
        Self::close_with_error(
          &mut guard,
          event_state,
          "Failed to read chunk: lock poisoned",
        );
        return;
      }
    };

    let inner = match inner_lock.as_ref() {
      Some(inner) => inner,
      None => {
        Self::close_with_error(
          &mut guard,
          event_state,
          "Failed to read chunk: chunk is closed",
        );
        return;
      }
    };

    let data = match &inner.data {
      Either::A(data) => data.as_slice(),
      Either::B(packet) => packet.as_slice(),
    };

    // W3C spec: Empty data should trigger EncodingError
    if data.is_empty() {
      Self::close_with_error(
        &mut guard,
        event_state,
        "EncodingError: Cannot decode empty audio chunk data",
      );
      return;
    }

    let mut outputs = Vec::new();
    let result = match guard.session.as_mut() {
      Some(session) => session.decode(data, timestamp, &mut outputs),
      None => Err(CodecError::NotConfigured),
    };
    drop(inner_lock);

    if let Err(error) = result {
      guard.deliver(outputs, false);
      Self::close_with_error(&mut guard, event_state, &format!("Decode failed: {error}"));
      return;
    }

    // Decrement queue size and fire dequeue event (only if queue was not empty)
    guard.dequeue_one(event_state);
    guard.deliver(outputs, false);
  }

  /// Process a flush command on the worker thread
  fn process_flush(
    inner: &Arc<Mutex<AudioDecoderInner>>,
    _event_state: &Arc<RwLock<CodecEventState>>,
    cancel: &CancelToken,
  ) -> Result<()> {
    let mut guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    if cancel.is_cancelled() {
      return Err(Error::new(
        Status::GenericFailure,
        "AbortError: The operation was aborted",
      ));
    }

    // W3C spec: a flush pending when an error closed the decoder rejects with
    // that error. This must be checked first to return the correct error type.
    if guard.state == CodecState::Closed
      && let Some(name) = guard.failure_name
    {
      return Err(Error::new(
        Status::GenericFailure,
        format!("{}: Decode error occurred", name.as_str()),
      ));
    }

    // Per W3C spec: state check happens on main thread (in flush() method).
    // If state changed after that check (e.g., reconfigure failed but no decode error),
    // silently succeed. The error callback has already been invoked by the failing operation.
    // This is consistent with process_decode() which silently discards when state is wrong.
    if guard.state != CodecState::Configured {
      return Ok(());
    }

    let mut outputs = Vec::new();
    let result = match guard.session.as_mut() {
      Some(session) => session.flush(&mut outputs),
      None => Err(CodecError::NotConfigured),
    };
    // Always keep them for the resolver, which delivers them synchronously
    guard.deliver(outputs, true);
    result.map_err(|error| {
      let message = format!("EncodingError: Flush failed: {error}");
      Self::report_error(&mut guard, &message);
      Error::new(Status::GenericFailure, message)
    })
  }

  /// Process a reconfigure command on the worker thread: finish what was
  /// accepted before it, then replace the decoder
  fn process_reconfigure(
    inner: &Arc<Mutex<AudioDecoderInner>>,
    event_state: &Arc<RwLock<CodecEventState>>,
    settings: &AudioDecoderSettings,
    cancel: &CancelToken,
  ) {
    let mut guard = match inner.lock() {
      Ok(g) => g,
      Err(_) => return, // Lock poisoned
    };

    // An error may have closed the decoder while the command waited
    if cancel.is_cancelled() || guard.state != CodecState::Configured {
      return;
    }

    // decode_queue_size stays: decode() calls made after configure() are
    // counted already. So does keyframe_received: configure() cleared it on the
    // JS thread, and a key chunk may have been accepted since.
    if let Some(mut session) = guard.session.take() {
      let mut outputs = Vec::new();
      let result = session.flush(&mut outputs);
      guard.deliver(outputs, false);
      if let Err(error) = result {
        Self::close_with_error(&mut guard, event_state, &format!("Decode failed: {error}"));
        return;
      }
    }

    match AudioDecoderSession::open(settings) {
      Ok(session) => guard.session = Some(session),
      // Queued work: a reset() before the error callback drops this error
      Err(error) => Self::close_with_error(&mut guard, event_state, &unsupported_message(&error)),
    }
  }

  /// Report an error via callback and close the decoder
  fn report_error(inner: &mut AudioDecoderInner, error_msg: &str) {
    Self::report_error_from(inner, error_msg, ErrorOrigin::Work);
  }

  /// Report an error configure() found on the JS thread
  fn report_configure_error(inner: &mut AudioDecoderInner, error_msg: &str) {
    Self::report_error_from(inner, error_msg, ErrorOrigin::of_configure_error(error_msg));
  }

  /// Report an error; `origin` decides whether reset() drops it
  fn report_error_from(inner: &mut AudioDecoderInner, error_msg: &str, origin: ErrorOrigin) {
    // A worker cancelled by close()/reset() leaves the codec to them.
    if inner.is_stale() {
      return;
    }

    // Log the error at warn level for debugging (visible even if JS callback fails)
    tracing::warn!(target: "webcodecs", codec = "AudioDecoder", error = error_msg, "Codec error reported");

    // Create an Error object that will be passed directly to the JS callback
    let error = Error::new(Status::GenericFailure, error_msg);
    for data in std::mem::take(&mut inner.pending_data) {
      inner.epoch.send_flush_output(
        &inner.output_callback,
        inner.generation,
        buffered_output(data),
        &inner.output_delivery,
      );
    }
    inner.epoch.send_error(
      &inner.output_callback,
      &inner.event_state,
      inner.generation,
      origin,
      error,
    );
    // A flush issued before the error callback runs fails with this same error.
    inner.failure_name = Some(DOMExceptionName::from_error_message(error_msg));
    inner.state = CodecState::Closed;
  }

  /// Worker: an error closes the decoder and drops every queued decode. As in
  /// Chrome, decodeQueueSize is already 0 when the error callback runs, and one
  /// dequeue event follows for all the dropped decodes.
  fn close_with_error(
    inner: &mut AudioDecoderInner,
    event_state: &Arc<RwLock<CodecEventState>>,
    message: &str,
  ) {
    Self::report_error(inner, message);
    inner.dequeue_all(event_state);
  }

  /// Get decoder state
  #[napi(getter)]
  pub fn state(&self) -> Result<CodecState> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.state)
  }

  /// Get number of pending decode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn decode_queue_size(&self) -> Result<u32> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.decode_queue_size)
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
  #[napi]
  pub fn configure(&mut self, env: Env, config: AudioDecoderConfig) -> Result<()> {
    // W3C WebCodecs spec: Validate config synchronously, throw TypeError for invalid
    // https://w3c.github.io/webcodecs/#dom-audiodecoder-configure

    let settings = match resolve_decoder(&config) {
      Ok(settings) => Ok(settings),
      Err(ConfigError::Invalid(message)) => return throw_type_error_unit(&env, &message),
      Err(ConfigError::Unsupported(message)) => Err(message),
    };

    let mut inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    // W3C spec: throw InvalidStateError if closed
    if inner.state == CodecState::Closed {
      return throw_invalid_state_error(&env, "Decoder is closed");
    }

    // W3C spec: configure() sets [[key chunk required]] = true synchronously,
    // so a delta chunk decoded right after configure() must throw DataError
    // before the worker's reconfigure command runs.
    inner.keyframe_received = false;

    let settings = match settings {
      Ok(settings) => settings,
      Err(message) => {
        Self::report_configure_error(&mut inner, &unsupported_message(&message));
        return Ok(());
      }
    };

    // If already configured, queue reconfigure via microtask for W3C spec FIFO ordering
    // This ensures pending decode commands are processed before reconfiguration
    if inner.state == CodecState::Configured {
      // Use Weak reference to allow close() to immediately close channel without deadlock
      drop(inner); // Release lock before microtask
      if let Some(ref sender) = self.command_sender {
        let weak_sender = Arc::downgrade(sender);
        let cancel = self.cancel.clone();
        PromiseRaw::resolve(&env, ())?.then(move |_| {
          // Skip if reset()/close() ran since, then check the channel is still open
          if !cancel.is_cancelled()
            && let Some(sender) = weak_sender.upgrade()
          {
            let _ = sender.send(DecoderCommand::Reconfigure(settings));
          }
          Ok(())
        })?;
      }
      return Ok(());
    }

    let session = match AudioDecoderSession::open(&settings) {
      Ok(session) => session,
      Err(error) => {
        // Chrome finds this while the codec starts, which reset() cancels
        Self::report_error_from(&mut inner, &unsupported_message(&error), ErrorOrigin::Work);
        return Ok(());
      }
    };

    inner.session = Some(session);
    inner.state = CodecState::Configured;
    let cleared_queue = inner.decode_queue_size as usize;
    inner.decode_queue_size = 0;
    if cleared_queue > 0
      && let Ok(mut es) = self.event_state.write()
    {
      es.note_queue_cleared(&env, cleared_queue);
    }

    // Create new channel and worker for decode operations
    if self.command_sender.is_none() {
      let (sender, receiver) = channel::unbounded();
      self.command_sender = Some(Arc::new(sender));
      let worker_inner = self.inner.clone();
      let worker_event_state = self.event_state.clone();
      let worker_cancel = self.cancel.clone();
      drop(inner);
      self.worker_handle = Some(std::thread::spawn(move || {
        Self::worker_loop(worker_inner, worker_event_state, receiver, worker_cancel);
      }));
    }

    Ok(())
  }

  /// Decode an encoded audio chunk
  #[napi]
  pub fn decode(&self, env: Env, chunk: &EncodedAudioChunk) -> Result<()> {
    // Extract data and timestamp on main thread (brief lock)
    let (chunk, timestamp) = {
      let mut inner = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

      // W3C spec: throw InvalidStateError if not configured or closed
      if inner.state == CodecState::Closed {
        return throw_invalid_state_error(&env, "Cannot decode with a closed codec");
      }
      if inner.state != CodecState::Configured {
        return throw_invalid_state_error(&env, "Cannot decode with an unconfigured codec");
      }

      let timestamp = match chunk.get_timestamp() {
        Ok(ts) => ts,
        Err(e) => {
          Self::report_error(&mut inner, &format!("Failed to get timestamp: {}", e));
          return Ok(());
        }
      };

      // W3C spec: throw DataError if first chunk is not a keyframe
      let is_key = chunk.is_key();
      if !inner.keyframe_received {
        if is_key {
          inner.keyframe_received = true;
        } else {
          // Trying to decode a delta chunk before any key chunk
          return throw_data_error(&env, "First chunk must be a keyframe");
        }
      }

      // Increment queue size (pending operation)
      inner.decode_queue_size += 1;
      if let Ok(mut es) = self.event_state.write() {
        es.note_enqueue(&env);
      }

      (Arc::clone(&chunk.inner), timestamp)
    };

    // Send decode command to worker thread (deferred to microtask for W3C spec compliance)
    // This ensures decodeQueueSize check happens before the worker receives the command
    // Use Weak reference to allow close() to immediately close channel without deadlock
    if let Some(ref sender) = self.command_sender {
      let weak_sender = Arc::downgrade(sender);
      let cancel = self.cancel.clone();
      PromiseRaw::resolve(&env, ())?.then(move |_| {
        // Skip if reset()/close() ran since (JS is single-threaded, so it
        // must have completed before this microtask runs)
        if !cancel.is_cancelled() {
          // Only send if decoder hasn't been closed (weak reference can still upgrade)
          if let Some(sender) = weak_sender.upgrade() {
            let _ = sender.send(DecoderCommand::Decode { chunk, timestamp });
          }
        }
        Ok(())
      })?;
    } else {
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
      let mut inner = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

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

    if queue_flush {
      // Send flush command through the channel (deferred to microtask for W3C spec compliance)
      // This ensures flush is processed after all pending decode microtasks complete (FIFO order)
      // Use Weak reference to allow close() to immediately close channel without deadlock
      if let Some(ref sender) = self.command_sender {
        let weak_sender = Arc::downgrade(sender);
        let cancel = self.cancel.clone();
        PromiseRaw::resolve(env, ())?.then(move |_| {
          // Skip if reset()/close() ran since
          // (flush Promise is already rejected with AbortError by reset())
          if !cancel.is_cancelled() {
            // Only send if decoder hasn't been closed (weak reference can still upgrade)
            if let Some(sender) = weak_sender.upgrade() {
              let _ = sender.send(DecoderCommand::Flush(response_sender));
            }
          }
          Ok(())
        })?;
      } else {
        if let Ok(mut inner) = self.inner.lock() {
          inner.flushes.finish(flush_id);
        }
        return reject_with_dom_exception_async(
          env,
          DOMExceptionName::InvalidStateError,
          "Cannot flush a closed codec",
        );
      }
    }

    // Clone references for the callback closure
    let inner_clone = self.inner.clone();
    let output_callback_ref = self.output_callback_ref.clone();
    let output_delivery = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?
      .output_delivery
      .clone();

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
          // Drain pending data and call output callback SYNCHRONOUSLY
          // This runs on the main thread with Env access
          let data_items = {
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
              std::mem::take(&mut guard.pending_data)
            }
          };

          // Call output callback for each data item synchronously
          // If callback calls reset(), abort will be set before next iteration
          let mut recovered = Vec::new();
          let callback_result = (|| -> Result<()> {
            let callback = output_callback_ref.borrow_back(env)?;
            let mut data_items = data_items.into_iter();
            while let Some(data) = data_items.next() {
              // Check abort flag before each callback - exit early if reset() was called
              if abort.is_aborted() {
                break;
              }
              if let Err(error) = callback.call(data) {
                if !abort.is_aborted() {
                  recovered = data_items.collect();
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

          // Check abort flag after draining all data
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

    let mut inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    inner.flushes.abort_all();

    // Drop existing decoder
    inner.session = None;
    inner.state = CodecState::Unconfigured;
    let cleared_queue = inner.decode_queue_size as usize;
    inner.decode_queue_size = 0;
    CodecEventState::clear_queue(&self.event_state, &env, cleared_queue);
    inner.failure_name = None;
    inner.keyframe_received = false;

    // Clear flush-related state
    inner.flushes.clear();
    inner.pending_data.clear();

    // Serve the new generation. The detached pre-reset worker keeps its old,
    // now cancelled token, so it cannot resume against the new state.
    inner.generation = generation;
    self.cancel = self.epoch.token();

    // Create new channel and worker for future decode operations
    let (sender, receiver) = channel::unbounded();
    self.command_sender = Some(Arc::new(sender));
    let worker_inner = self.inner.clone();
    let worker_event_state = self.event_state.clone();
    let worker_cancel = self.cancel.clone();

    // Create synchronization channel to wait for worker to be ready
    let (ready_sender, ready_receiver) = channel::bounded::<()>(1);

    drop(inner); // Release lock before spawning thread
    self.worker_handle = Some(std::thread::spawn(move || {
      // Signal that worker is ready before entering the loop
      let _ = ready_sender.send(());
      Self::worker_loop(worker_inner, worker_event_state, receiver, worker_cancel);
    }));

    // Wait for worker to be ready (prevents race condition)
    let _ = ready_receiver.recv();

    Ok(())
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

    // Drop sender to stop accepting new commands
    // This immediately closes the channel since Weak references in microtasks
    // can't keep it alive (they fail to upgrade after Arc is dropped)
    self.command_sender = None;

    // Now safe to join - the worker is cancelled and sees the channel disconnect
    // after the operation in progress
    if let Some(handle) = self.worker_handle.take() {
      let _ = handle.join();
    }

    let mut inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    // Aborts the flush promises too, even when their deferred send microtask
    // lost the command sender above.
    inner.close_codec(&env, &self.event_state, None);

    Ok(())
  }

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Rejects with TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: AudioDecoderConfig,
  ) -> Result<PromiseRaw<'env, AudioDecoderSupport>> {
    // W3C WebCodecs spec: Validate config, reject with TypeError for invalid
    // https://w3c.github.io/webcodecs/#dom-audiodecoder-isconfigsupported

    let supported = match check_decoder(&config) {
      Ok(()) => true,
      Err(ConfigError::Invalid(message)) => return reject_with_type_error(env, &message),
      Err(ConfigError::Unsupported(_)) => false,
    };

    env.spawn_future(async move { Ok(AudioDecoderSupport { supported, config }) })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
  /// Uses separate RwLock to avoid blocking on decode operations
  #[napi(
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AudioDecoderAddEventListenerOptions | undefined | null"
  )]
  pub fn add_event_listener(
    &self,
    env: Env,
    this: This,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AudioDecoderAddEventListenerOptions>,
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AudioDecoderEventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AudioDecoderEventListenerOptions>,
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

/// Error message for a configuration that is valid but cannot be used
fn unsupported_message(reason: &impl std::fmt::Display) -> String {
  format!("NotSupportedError: {reason}")
}
