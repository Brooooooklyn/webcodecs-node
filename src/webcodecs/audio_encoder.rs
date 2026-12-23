//! AudioEncoder - WebCodecs API implementation
//!
//! Provides audio encoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audioencoder-interface

use crate::codec::audio::{AudioEncoderSession, AudioEncoderSettings, EncodedAudio};
use crate::codec::{CodecError, CodecResult, Frame};
use crate::webcodecs::audio_config::{ConfigError, fill_encoder_defaults, resolve_encoder};
use crate::webcodecs::codec_epoch::{
  CancelToken, CodecEpoch, ErrorOrigin, GatedOutput, buffered_output, gated_output,
};
use crate::webcodecs::error::{
  DOMExceptionName, dom_exception_rejection_error, native_dom_exception_rejection_error,
  throw_invalid_state_error, throw_type_error_unit,
};
use crate::webcodecs::event_target::CodecEventState;
use crate::webcodecs::flush_tracker::{FlushAbort, FlushTracker};
use crate::webcodecs::output_delivery::{DeliveryCompletion, OutputDelivery};
use crate::webcodecs::promise_reject::{reject_with_dom_exception_async, reject_with_type_error};
use crate::webcodecs::{AudioData, AudioEncoderConfig, AudioEncoderSupport, EncodedAudioChunk};
use crossbeam::channel::{self, Receiver, Sender};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

use super::video_encoder::CodecState;

/// Output callback: wakes the gate for one output queued with
/// `CodecEpoch::send_output` (see codec_epoch.rs).
type OutputCallback = GatedOutput;

/// Options for addEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AudioEncoderAddEventListenerOptions {
  pub capture: Option<bool>,
  pub once: Option<bool>,
  pub passive: Option<bool>,
}

/// Options for removeEventListener (W3C DOM spec)
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AudioEncoderEventListenerOptions {
  pub capture: Option<bool>,
}

/// AudioEncoder init dictionary per WebCodecs spec
pub struct AudioEncoderInit {
  /// Output callback - called when encoded chunk is available (ThreadsafeFunction for worker)
  pub output: OutputCallback,
  /// Output callback reference - stored for synchronous calls from main thread
  pub output_ref:
    FunctionRef<FnArgs<(EncodedAudioChunk, EncodedAudioChunkMetadata)>, UnknownReturnValue>,
  /// Error callback reference - prevents GC from collecting the error callback
  pub error_ref: FunctionRef<Error, UnknownReturnValue>,
  /// Cancellation shared with the gated callbacks above
  pub(crate) epoch: CodecEpoch,
}

impl FromNapiValue for AudioEncoderInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let env_wrapper = Env::from_raw(env);
    let obj = unsafe { Object::from_napi_value(env, value)? };

    // W3C spec: throw TypeError if required callbacks are missing
    // Get output callback as Function first, then create both FunctionRef and ThreadsafeFunction
    let output_func: Function<
      FnArgs<(EncodedAudioChunk, EncodedAudioChunkMetadata)>,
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
    let output: OutputCallback =
      gated_output(&env_wrapper, output_func.raw(), error_func.raw(), &epoch)?;

    Ok(AudioEncoderInit {
      output,
      output_ref,
      error_ref,
      epoch,
    })
  }
}

/// Output callback metadata for audio
#[napi(object)]
pub struct EncodedAudioChunkMetadata {
  /// Decoder configuration for this chunk
  pub decoder_config: Option<AudioDecoderConfigOutput>,
}

/// Decoder configuration output (for passing to decoder)
#[napi(object)]
pub struct AudioDecoderConfigOutput {
  /// Codec string
  pub codec: String,
  /// Sample rate - W3C spec uses float
  pub sample_rate: Option<f64>,
  /// Number of channels
  pub number_of_channels: Option<u32>,
  /// Codec description (e.g., AudioSpecificConfig for AAC) - Uint8Array per spec
  pub description: Option<Uint8Array>,
}

/// Encode options for audio
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct AudioEncoderEncodeOptions {
  // Currently no options defined in WebCodecs spec for audio
}

/// Commands sent to the worker thread
enum EncoderCommand {
  /// Encode an audio frame
  Encode { frame: Frame, timestamp: i64 },
  /// Flush the encoder and send result back via response channel
  Flush(Sender<Result<()>>),
  /// Replace the encoder
  Reconfigure(Configuration),
}

/// A resolved `configure()` call
struct Configuration {
  /// The codec string as given, repeated in the decoder config
  codec: String,
  settings: AudioEncoderSettings,
}

impl Configuration {
  /// Open the encoder, and prepare what its first output tells the decoder
  fn open(self) -> CodecResult<(AudioEncoderSession, AudioDecoderConfigOutput)> {
    let sample_rate = self.settings.sample_rate;
    let channels = self.settings.channels;
    let session = AudioEncoderSession::open(self.settings)?;
    let decoder_config = AudioDecoderConfigOutput {
      codec: self.codec,
      sample_rate: Some(sample_rate as f64),
      number_of_channels: Some(channels),
      description: session
        .description()
        .map(|description| Uint8Array::from(description.to_vec())),
    };
    Ok((session, decoder_config))
  }
}

/// Internal encoder state
struct AudioEncoderInner {
  state: CodecState,
  /// The configured encoder, replaced on the worker when its turn comes
  session: Option<AudioEncoderSession>,
  /// Decoder config of `session`, until its first output takes it along
  decoder_config: Option<AudioDecoderConfigOutput>,
  /// Number of pending encode operations (for encodeQueueSize)
  encode_queue_size: u32,
  /// Output callback (required per spec)
  output_callback: OutputCallback,
  /// Error callback (required per spec)
  /// The codec's event state: report_error orders the error callback before
  /// the dequeue events that come due meanwhile.
  event_state: Arc<RwLock<CodecEventState>>,
  /// Pending flush operations, tracked independently for overlapping calls.
  flushes: FlushTracker,
  /// Outputs sent through the threadsafe output callback, awaited by flush().
  output_delivery: Arc<OutputDelivery>,
  /// Queue of encoded chunks waiting to be delivered via output callback
  /// Worker pushes chunks here during flush; flush() drains them synchronously via FunctionRef
  pending_chunks: Vec<(EncodedAudioChunk, EncodedAudioChunkMetadata)>,
  /// Name of the error that closed the encoder; a flush issued before the
  /// error callback runs rejects with it instead of InvalidStateError
  failure_name: Option<DOMExceptionName>,
  /// Shared with the codec, its workers and its gated callbacks
  epoch: CodecEpoch,
  /// Generation this state serves. Outputs and errors are tagged with it;
  /// dequeue events are not (see `CodecEventState::clear_queue`). reset()
  /// moves it to the new generation once it holds the lock.
  generation: u32,
}

impl AudioEncoderInner {
  /// close()/reset() moved the codec past the generation this state serves.
  /// A worker still finishing old work leaves the codec to them.
  fn is_stale(&self) -> bool {
    !self.epoch.is_current(self.generation)
  }

  /// Worker: one queued encode finished; fire its dequeue event.
  fn dequeue_one(&mut self, event_state: &Arc<RwLock<CodecEventState>>) {
    if self.is_stale() {
      return;
    }
    let old_size = self.encode_queue_size;
    self.encode_queue_size = old_size.saturating_sub(1);
    if old_size > 0 {
      CodecEventState::fire(event_state);
    }
  }

  /// Worker: every queued encode is dropped at once; one dequeue event covers
  /// them all.
  fn dequeue_all(&mut self, event_state: &Arc<RwLock<CodecEventState>>) {
    if self.is_stale() {
      return;
    }
    CodecEventState::dequeue_all(event_state, &mut self.encode_queue_size);
  }

  /// JS thread: close the encoder. `failure` is the error that closed it: pending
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
    self.decoder_config = None;
    self.state = CodecState::Closed;
    self.failure_name = failure;
    self.pending_chunks.clear();
    let cleared_queue = self.encode_queue_size as usize;
    self.encode_queue_size = 0;
    CodecEventState::clear_queue(event_state, env, cleared_queue);
  }

  /// Worker: hand finished chunks to JS, or keep them for the flush that waits
  /// for them
  fn deliver(&mut self, chunks: Vec<EncodedAudio>, for_flush: bool) {
    for chunk in chunks {
      let chunk = EncodedAudioChunk::from_encoded(chunk);
      let metadata = EncodedAudioChunkMetadata {
        decoder_config: self.decoder_config.take(),
      };
      if for_flush || self.flushes.should_buffer_outputs() {
        self.pending_chunks.push((chunk, metadata));
      } else if !self.is_stale() {
        self.epoch.send_output(
          &self.output_callback,
          self.generation,
          buffered_output(FnArgs::from((chunk, metadata))),
          &self.output_delivery,
        );
      }
    }
  }
}

/// AudioEncoder - WebCodecs-compliant audio encoder
///
/// Encodes AudioData objects into EncodedAudioChunk objects using FFmpeg.
///
/// Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
///
/// Example:
/// ```javascript
/// const encoder = new AudioEncoder({
///   output: (chunk, metadata) => { console.log('encoded chunk', chunk); },
///   error: (e) => { console.error('error', e); }
/// });
///
/// encoder.configure({
///   codec: 'opus',
///   sampleRate: 48000,
///   numberOfChannels: 2
/// });
///
/// encoder.encode(audioData);
/// await encoder.flush();
/// ```
#[napi]
pub struct AudioEncoder {
  inner: Arc<Mutex<AudioEncoderInner>>,
  /// Separate lock for EventTarget state to avoid lock contention with encode operations.
  /// This allows addEventListener to complete immediately even when worker holds inner lock.
  event_state: Arc<RwLock<CodecEventState>>,
  /// Output callback reference - stored for synchronous calls from main thread (in flush resolver)
  /// Wrapped in Rc to allow sharing with spawn_future_with_callback closure
  /// (Rc is !Send but that's OK - the callback runs on the main thread)
  output_callback_ref:
    Rc<FunctionRef<FnArgs<(EncodedAudioChunk, EncodedAudioChunkMetadata)>, UnknownReturnValue>>,
  /// Error callback reference - prevents GC from collecting the error callback
  /// (weak ThreadsafeFunction alone can be collected on slow platforms like armv7 QEMU)
  #[allow(dead_code)]
  error_callback_ref: Rc<FunctionRef<Error, UnknownReturnValue>>,
  /// Channel sender for worker commands (wrapped in Arc for Weak references in microtasks)
  command_sender: Option<Arc<Sender<EncoderCommand>>>,
  /// Worker thread handle
  worker_handle: Option<JoinHandle<()>>,
  /// Shared cancellation: close()/reset() advance it before taking the lock
  epoch: CodecEpoch,
  /// The current worker's token; cancelled once close()/reset() runs
  cancel: CancelToken,
  /// close() ran. Together with a delivered error, this is "closed" as JS sees it.
  closed: bool,
}

impl Drop for AudioEncoder {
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
impl AudioEncoder {
  /// Create a new AudioEncoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    #[napi(
      ts_arg_type = "{ output: (chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadata) => void, error: (error: DOMException) => void }"
    )]
    init: AudioEncoderInit,
  ) -> Result<Self> {
    let event_state = Arc::new(RwLock::new(CodecEventState::default()));
    let inner = AudioEncoderInner {
      state: CodecState::Unconfigured,
      session: None,
      decoder_config: None,
      encode_queue_size: 0,
      output_callback: init.output,
      event_state: event_state.clone(),
      flushes: FlushTracker::default(),
      output_delivery: OutputDelivery::new(&env)?,
      pending_chunks: Vec::new(),
      failure_name: None,
      epoch: init.epoch.clone(),
      generation: init.epoch.current(),
    };

    let inner = Arc::new(Mutex::new(inner));

    // Create separate lock for event listener state (avoids contention with encode operations)

    // An unsupported config that configure() reported still closes the encoder
    // when its error reaches JS after reset(), as in Chrome.
    init
      .epoch
      .set_close_on_error(&inner, &event_state, |inner, env, events, name| {
        inner.close_codec(env, events, Some(name));
      });

    // Create channel for worker commands
    let (sender, receiver) = channel::unbounded();

    // Token the worker and the send microtasks check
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
    inner: Arc<Mutex<AudioEncoderInner>>,
    event_state: Arc<RwLock<CodecEventState>>,
    receiver: Receiver<EncoderCommand>,
    cancel: CancelToken,
  ) {
    // Simple blocking recv - channel disconnects when all senders dropped
    // (including microtask cloned senders after they see the cancelled token and skip sending)
    while let Ok(command) = receiver.recv() {
      // close()/reset() cancelled this worker: drop the rest of its queue
      if cancel.is_cancelled() {
        // Still process flush commands to send responses, but skip encodes
        if let EncoderCommand::Flush(response_sender) = command {
          let _ = response_sender.send(Err(Error::new(
            Status::GenericFailure,
            "AbortError: The operation was aborted",
          )));
        }
        continue;
      }

      match command {
        EncoderCommand::Encode { frame, timestamp } => {
          Self::process_encode(&inner, &event_state, frame, timestamp, &cancel);
        }
        EncoderCommand::Flush(response_sender) => {
          let result = Self::process_flush(&inner, &event_state, &cancel);
          if let Err(flush) = cancel.defer_flush(response_sender, result) {
            flush.send();
          }
        }
        EncoderCommand::Reconfigure(configuration) => {
          Self::process_reconfigure(&inner, &event_state, configuration, &cancel);
        }
      }
    }
  }

  /// Process an encode command on the worker thread
  fn process_encode(
    inner: &Arc<Mutex<AudioEncoderInner>>,
    event_state: &Arc<RwLock<CodecEventState>>,
    frame: Frame,
    timestamp: i64,
    cancel: &CancelToken,
  ) {
    let mut guard = match inner.lock() {
      Ok(g) => g,
      Err(_) => return, // Lock poisoned
    };

    // A detached pre-reset worker may have received this command immediately
    // before reset set its token. Recheck under the shared-state lock so it
    // cannot mutate the next generation's queue accounting or codec state.
    if cancel.is_cancelled() {
      return;
    }

    // Check if encoder is still configured
    if guard.state != CodecState::Configured {
      // Per W3C spec: "cease producing output" - silently discard pending work
      // State could be Unconfigured (reset called) or Closed (close called)
      // Don't call report_error() - that would set state to Closed and invoke error callback
      // Every encode still queued is discarded the same way, so dequeue them all
      // now: one dequeue event, as Chrome fires when it resets the queue.
      guard.dequeue_all(event_state);
      return;
    }

    let mut chunks = Vec::new();
    let result = match guard.session.as_mut() {
      Some(session) => session.encode(&frame, timestamp, &mut chunks),
      None => Err(CodecError::NotConfigured),
    };
    guard.deliver(chunks, false);
    if let Err(error) = result {
      Self::close_with_error(&mut guard, event_state, &format!("Encode failed: {error}"));
      return;
    }

    // Decrement queue size and fire dequeue event (only if queue was not empty)
    // Note: Using NonBlocking mode means callbacks are scheduled asynchronously,
    // so holding the mutex during the call is safe (no re-entrancy deadlock).
    guard.dequeue_one(event_state);
  }

  /// Process a flush command on the worker thread
  fn process_flush(
    inner: &Arc<Mutex<AudioEncoderInner>>,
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

    // W3C spec: a flush pending when an error closed the encoder rejects
    // with that error. This must be checked first to return the correct error type.
    if guard.state == CodecState::Closed
      && let Some(name) = guard.failure_name
    {
      return Err(Error::new(
        Status::GenericFailure,
        format!("{}: Encode error occurred", name.as_str()),
      ));
    }

    // Per W3C spec: state check happens on main thread (in flush() method).
    // If state changed after that check (e.g., reconfigure failed but no encode error),
    // silently succeed. The error callback has already been invoked by the failing operation.
    // This is consistent with process_encode() which silently discards when state is wrong.
    if guard.state != CodecState::Configured {
      return Ok(());
    }

    let mut chunks = Vec::new();
    let result = match guard.session.as_mut() {
      Some(session) => session.flush(&mut chunks),
      None => Err(CodecError::NotConfigured),
    };
    // Always keep them for the resolver, which delivers them synchronously
    guard.deliver(chunks, true);
    result.map_err(|error| {
      let message = format!("EncodingError: Flush failed: {error}");
      Self::report_error(&mut guard, &message);
      Error::new(Status::GenericFailure, message)
    })
  }

  /// Process a reconfigure command on the worker thread: finish what was
  /// accepted before it, then replace the encoder
  fn process_reconfigure(
    inner: &Arc<Mutex<AudioEncoderInner>>,
    event_state: &Arc<RwLock<CodecEventState>>,
    configuration: Configuration,
    cancel: &CancelToken,
  ) {
    let mut guard = match inner.lock() {
      Ok(g) => g,
      Err(_) => return, // Lock poisoned
    };

    // An error may have closed the encoder while the command waited
    if cancel.is_cancelled() || guard.state != CodecState::Configured {
      return;
    }

    // encode_queue_size stays: encode() calls made after configure() are
    // counted already.
    if let Some(mut session) = guard.session.take() {
      let mut chunks = Vec::new();
      let result = session.flush(&mut chunks);
      guard.deliver(chunks, false);
      if let Err(error) = result {
        Self::close_with_error(&mut guard, event_state, &format!("Encode failed: {error}"));
        return;
      }
    }

    match configuration.open() {
      Ok((session, decoder_config)) => {
        guard.session = Some(session);
        guard.decoder_config = Some(decoder_config);
      }
      // Queued work: a reset() before the error callback drops this error
      Err(error) => Self::close_with_error(&mut guard, event_state, &unsupported_message(&error)),
    }
  }

  /// Report an error via callback and close the encoder
  fn report_error(inner: &mut AudioEncoderInner, error_msg: &str) {
    Self::report_error_from(inner, error_msg, ErrorOrigin::Work);
  }

  /// Report an error configure() found on the JS thread
  fn report_configure_error(inner: &mut AudioEncoderInner, error_msg: &str) {
    Self::report_error_from(inner, error_msg, ErrorOrigin::of_configure_error(error_msg));
  }

  /// Report an error; `origin` decides whether reset() drops it
  fn report_error_from(inner: &mut AudioEncoderInner, error_msg: &str, origin: ErrorOrigin) {
    // A worker cancelled by close()/reset() leaves the codec to them.
    if inner.is_stale() {
      return;
    }

    // Log the error at warn level for debugging (visible even if JS callback fails)
    tracing::warn!(target: "webcodecs", codec = "AudioEncoder", error = error_msg, "Codec error reported");

    // Create an Error object that will be passed directly to the JS callback
    let error = Error::new(Status::GenericFailure, error_msg);
    for (chunk, metadata) in std::mem::take(&mut inner.pending_chunks) {
      inner.epoch.send_flush_output(
        &inner.output_callback,
        inner.generation,
        buffered_output(FnArgs::from((chunk, metadata))),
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

  /// Worker: an error closes the encoder and drops every queued encode. As in
  /// Chrome, encodeQueueSize is already 0 when the error callback runs, and one
  /// dequeue event follows for all the dropped encodes.
  fn close_with_error(
    inner: &mut AudioEncoderInner,
    event_state: &Arc<RwLock<CodecEventState>>,
    message: &str,
  ) {
    Self::report_error(inner, message);
    inner.dequeue_all(event_state);
  }

  /// Get encoder state
  #[napi(getter)]
  pub fn state(&self) -> Result<CodecState> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.state)
  }

  /// Get number of pending encode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn encode_queue_size(&self) -> Result<u32> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.encode_queue_size)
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
  #[napi]
  pub fn configure(&mut self, env: Env, config: AudioEncoderConfig) -> Result<()> {
    // W3C WebCodecs spec: Validate config synchronously, throw TypeError for invalid
    // https://w3c.github.io/webcodecs/#dom-audioencoder-configure

    let settings = match resolve_encoder(&config) {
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
      return throw_invalid_state_error(&env, "Encoder is closed");
    }

    let configuration = match settings {
      Ok(settings) => Configuration {
        codec: config.codec.unwrap_or_default(),
        settings,
      },
      Err(message) => {
        Self::report_configure_error(&mut inner, &unsupported_message(&message));
        return Ok(());
      }
    };

    // If already configured, queue reconfigure via microtask for W3C spec FIFO ordering
    // This ensures pending encode commands are processed before reconfiguration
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
            let _ = sender.send(EncoderCommand::Reconfigure(configuration));
          }
          Ok(())
        })?;
      }
      return Ok(());
    }

    let (session, decoder_config) = match configuration.open() {
      Ok(opened) => opened,
      Err(error) => {
        // Chrome finds this while the codec starts, which reset() cancels
        Self::report_error_from(&mut inner, &unsupported_message(&error), ErrorOrigin::Work);
        return Ok(());
      }
    };

    inner.session = Some(session);
    inner.decoder_config = Some(decoder_config);
    inner.state = CodecState::Configured;
    let cleared_queue = inner.encode_queue_size as usize;
    inner.encode_queue_size = 0;
    if cleared_queue > 0
      && let Ok(mut es) = self.event_state.write()
    {
      es.note_queue_cleared(&env, cleared_queue);
    }

    // Create new channel and worker if needed (after reconfiguration)
    if self.command_sender.is_none() {
      let (sender, receiver) = channel::unbounded();
      self.command_sender = Some(Arc::new(sender));
      let worker_inner = self.inner.clone();
      let worker_event_state = self.event_state.clone();
      let worker_cancel = self.cancel.clone();
      drop(inner); // Release lock before spawning thread
      self.worker_handle = Some(std::thread::spawn(move || {
        Self::worker_loop(worker_inner, worker_event_state, receiver, worker_cancel);
      }));
    }

    Ok(())
  }

  /// Encode audio data
  #[napi]
  pub fn encode(&self, env: Env, data: &AudioData) -> Result<()> {
    // W3C spec: throw TypeError if AudioData is closed
    if data.closed()? {
      return throw_type_error_unit(&env, "Cannot encode a closed AudioData");
    }

    let (frame, timestamp) = {
      let mut inner = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

      // W3C spec: throw InvalidStateError if not configured or closed
      if inner.state == CodecState::Closed {
        return throw_invalid_state_error(&env, "Cannot encode with a closed codec");
      }
      if inner.state != CodecState::Configured {
        return throw_invalid_state_error(&env, "Cannot encode with an unconfigured codec");
      }

      // Shares the samples with the AudioData; the worker only reads them
      let frame = data
        .with_frame(|frame| frame.shallow_clone())?
        .map_err(|error| {
          Error::new(
            Status::GenericFailure,
            format!("Failed to reference frame: {error}"),
          )
        })?;
      let timestamp = data.timestamp()?;

      // Increment queue size (pending operation)
      inner.encode_queue_size += 1;
      if let Ok(mut es) = self.event_state.write() {
        es.note_enqueue(&env);
      }

      (frame, timestamp)
    };

    // Send encode command via microtask for W3C spec FIFO ordering
    // This ensures configure() microtasks are processed in correct order with encode()
    // Use Weak reference to allow close() to immediately close channel without deadlock
    if let Some(ref sender) = self.command_sender {
      let weak_sender = Arc::downgrade(sender);
      let cancel = self.cancel.clone();
      PromiseRaw::resolve(&env, ())?.then(move |_| {
        // Skip if reset()/close() ran since, then check the channel is still open
        if !cancel.is_cancelled()
          && let Some(sender) = weak_sender.upgrade()
        {
          let _ = sender.send(EncoderCommand::Encode { frame, timestamp });
        }
        Ok(())
      })?;
    } else {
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
      let mut inner = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

      if inner.state == CodecState::Closed {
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

    if queue_flush {
      // Send flush command through the channel (deferred to microtask for W3C spec compliance)
      // This ensures flush is processed after all pending encode microtasks complete (FIFO order)
      // Use Weak reference to allow close() to immediately close channel without deadlock
      if let Some(ref sender) = self.command_sender {
        let weak_sender = Arc::downgrade(sender);
        let cancel = self.cancel.clone();
        PromiseRaw::resolve(env, ())?.then(move |_| {
          // Skip if reset()/close() ran since, then check the channel is still open
          // (flush Promise is already rejected with AbortError by reset())
          if !cancel.is_cancelled()
            && let Some(sender) = weak_sender.upgrade()
          {
            let _ = sender.send(EncoderCommand::Flush(response_sender));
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

    // Drop sender to signal worker to stop
    // Note: Don't join - microtasks might still hold cloned senders. After reset()
    // returns, microtasks run, see the cancelled token, skip sending, and drop senders.
    // Channel then disconnects and worker exits naturally.
    drop(self.command_sender.take());
    drop(self.worker_handle.take());

    let mut inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    inner.flushes.abort_all();

    // Drop existing encoder
    inner.session = None;
    inner.decoder_config = None;
    inner.state = CodecState::Unconfigured;
    inner.failure_name = None;
    let cleared_queue = inner.encode_queue_size as usize;
    inner.encode_queue_size = 0;
    CodecEventState::clear_queue(&self.event_state, &env, cleared_queue);
    // Clear flush-related state
    inner.flushes.clear();
    inner.pending_chunks.clear();

    // Serve the new generation. The detached pre-reset worker keeps its old,
    // now cancelled token, so it cannot resume against the new state.
    inner.generation = generation;
    self.cancel = self.epoch.token();

    // Create new channel and worker for future encode operations
    let (sender, receiver) = channel::unbounded();
    self.command_sender = Some(Arc::new(sender));
    let worker_inner = self.inner.clone();
    let worker_event_state = self.event_state.clone();
    let worker_cancel = self.cancel.clone();
    drop(inner); // Release lock before spawning thread
    self.worker_handle = Some(std::thread::spawn(move || {
      Self::worker_loop(worker_inner, worker_event_state, receiver, worker_cancel);
    }));

    Ok(())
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

    // Drop sender to stop accepting new commands and close channel.
    // With Weak references in microtasks, dropping Arc<Sender> immediately closes the channel
    // even if there are pending microtasks (they use Weak which can't keep the channel alive).
    self.command_sender = None;

    // Now safe to join worker - channel is closed and the worker is cancelled, so it
    // exits after the operation in progress. This prevents resource contention where
    // old worker is still holding FFmpeg resources while new encoder is being created.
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
    config: AudioEncoderConfig,
  ) -> Result<PromiseRaw<'env, AudioEncoderSupport>> {
    // W3C WebCodecs spec: Validate config, reject with TypeError for invalid
    // https://w3c.github.io/webcodecs/#dom-audioencoder-isconfigsupported

    let settings = match resolve_encoder(&config) {
      Ok(settings) => Some(settings),
      Err(ConfigError::Invalid(message)) => return reject_with_type_error(env, &message),
      Err(ConfigError::Unsupported(_)) => None,
    };
    let mut config = config;
    fill_encoder_defaults(&mut config);

    env.spawn_future(async move {
      // The encoder itself decides about rates, channels, bitrates and options
      let supported = settings.is_some_and(|settings| AudioEncoderSession::open(settings).is_ok());
      Ok(AudioEncoderSupport { supported, config })
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
  /// Uses separate RwLock to avoid blocking on encode operations
  #[napi(
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AudioEncoderAddEventListenerOptions | undefined | null"
  )]
  pub fn add_event_listener(
    &self,
    env: Env,
    this: This,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AudioEncoderAddEventListenerOptions>,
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AudioEncoderEventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AudioEncoderEventListenerOptions>,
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
