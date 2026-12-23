//! AudioDecoder - WebCodecs API implementation
//!
//! Provides audio decoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audiodecoder-interface

use crate::codec::audio::{AudioDecoderSession, AudioDecoderSettings, DecodedAudio};
use crate::webcodecs::audio_config::{ConfigError, check_decoder, resolve_decoder};
use crate::webcodecs::codec_core::{Codec, CodecWork, unsupported};
use crate::webcodecs::codec_epoch::{BufferedOutput, buffered_output};
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunkInner;
use crate::webcodecs::error::{throw_data_error, throw_type_error_unit, type_error};
use crate::webcodecs::event_target::{self, CodecEventState};
use crate::webcodecs::webidl::{FromDictionary, Instance, promise};
use crate::webcodecs::{
  AudioData, AudioDecoderConfig, AudioDecoderSupport, CodecState, EncodedAudioChunk,
};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;
use std::cell::Cell;
use std::sync::{Arc, RwLock};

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

/// What an AudioDecoder does on its worker thread
#[derive(Default)]
struct DecoderWork {
  session: Option<AudioDecoderSession>,
}

/// The chunk to decode, and its timestamp
type DecodeRequest = (Arc<RwLock<Option<EncodedAudioChunkInner>>>, i64);

impl CodecWork for DecoderWork {
  const NAME: &'static str = "AudioDecoder";
  const FAILURE: &'static str = "Decode error occurred";
  type Config = AudioDecoderSettings;
  type Input = DecodeRequest;

  fn configure(
    &mut self,
    settings: std::result::Result<AudioDecoderSettings, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let settings = settings.map_err(unsupported)?;
    self.session = Some(AudioDecoderSession::open(&settings).map_err(unsupported)?);
    Ok(())
  }

  fn process(
    &mut self,
    (chunk, timestamp): DecodeRequest,
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String> {
    let chunk = chunk
      .read()
      .map_err(|_| "Failed to read chunk: lock poisoned")?;
    let chunk = chunk
      .as_ref()
      .ok_or("Failed to read chunk: chunk is closed")?;
    let data = match &chunk.data {
      Either::A(data) => data.as_slice(),
      Either::B(packet) => packet.as_slice(),
    };
    // W3C spec: Empty data should trigger EncodingError
    if data.is_empty() {
      return Err("EncodingError: Cannot decode empty audio chunk data".into());
    }
    let session = self.session.as_mut().ok_or("No decoder")?;
    let mut decoded = Vec::new();
    let result = session.decode(data, timestamp, &mut decoded);
    outputs.extend(decoded.into_iter().map(audio_output));
    result.map_err(|error| format!("Decode failed: {error}"))
  }

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> std::result::Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let mut decoded = Vec::new();
    let result = session.flush(&mut decoded);
    outputs.extend(decoded.into_iter().map(audio_output));
    result.map_err(|error| format!("EncodingError: Flush failed: {error}"))
  }
}

fn audio_output(decoded: DecodedAudio) -> BufferedOutput {
  buffered_output(AudioData::from_internal(decoded.frame, decoded.timestamp))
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
  codec: Codec<DecoderWork>,
  /// The next chunk has to be a key chunk
  key_chunk_required: Cell<bool>,
}

#[napi]
impl AudioDecoder {
  /// Create a new AudioDecoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (data: AudioData) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
      key_chunk_required: Cell::new(true),
    })
  }

  /// Get decoder state
  #[napi(getter)]
  pub fn state(&self) -> CodecState {
    self.codec.state()
  }

  /// Get number of pending decode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn decode_queue_size(&self) -> Result<u32> {
    self.codec.queue_size()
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
    CodecEventState::set_ondequeue_handler(self.codec.events(), env, this.object, callback)
  }

  /// Get the dequeue event handler (per WebCodecs spec)
  #[napi(getter, ts_return_type = "((event: Event) => unknown) | null")]
  pub fn get_ondequeue<'env>(
    &self,
    env: &'env Env,
  ) -> Result<Option<Function<'env, Unknown<'static>, UnknownReturnValue>>> {
    CodecEventState::ondequeue_handler(self.codec.events(), env)
  }

  /// Configure the decoder
  ///
  /// On a configured decoder, the audio of every chunk decoded before comes out before the new
  /// config takes effect.
  #[napi]
  pub fn configure(&self, env: Env, config: AudioDecoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-audiodecoder-configure
    let settings = match resolve_decoder(&config) {
      Ok(settings) => Ok(settings),
      Err(ConfigError::Invalid(message)) => return throw_type_error_unit(&env, &message),
      Err(ConfigError::Unsupported(message)) => Err(message),
    };
    self.codec.check_open(&env, "configure")?;
    // From now on, not from when the worker gets to it
    self.key_chunk_required.set(true);
    self.codec.configure(&env, settings)
  }

  /// Decode an encoded audio chunk
  #[napi]
  pub fn decode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "EncodedAudioChunk")] chunk: Instance<EncodedAudioChunk>,
  ) -> Result<()> {
    self.codec.check_configured(&env, "decode")?;
    let timestamp = chunk.get_timestamp()?;
    // W3C spec: throw DataError if first chunk is not a keyframe
    if self.key_chunk_required.get() {
      if !chunk.is_key() {
        return throw_data_error(&env, "First chunk must be a keyframe");
      }
      self.key_chunk_required.set(false);
    }
    self.codec.process(&env, (chunk.inner.clone(), timestamp))
  }

  /// Flush the decoder
  /// Returns a Promise that resolves when flushing is complete
  #[napi(ts_return_type = "Promise<void>")]
  pub fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    self.key_chunk_required.set(true);
    self.codec.flush(env)
  }

  /// Reset the decoder
  #[napi]
  pub fn reset(&self, env: Env) -> Result<()> {
    self.codec.reset(&env)
  }

  /// Close the decoder
  #[napi]
  pub fn close(&self, env: Env) -> Result<()> {
    self.codec.close(&env)
  }

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Rejects with TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi(ts_args_type = "config: AudioDecoderConfig")]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: Unknown,
  ) -> Result<PromiseRaw<'env, AudioDecoderSupport>> {
    promise(env, || {
      let config = AudioDecoderConfig::convert(config)?;
      // W3C WebCodecs spec: Validate config, reject with TypeError for invalid
      // https://w3c.github.io/webcodecs/#dom-audiodecoder-isconfigsupported

      let supported = match check_decoder(&config) {
        Ok(()) => true,
        Err(ConfigError::Invalid(message)) => return Err(type_error(&message)),
        Err(ConfigError::Unsupported(_)) => false,
      };

      env.spawn_future(async move { Ok(AudioDecoderSupport { supported, config }) })
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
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
    let options = options.unwrap_or_default();
    CodecEventState::add_event_listener(
      self.codec.events(),
      &env,
      this.object,
      &event_type,
      callback,
      options.once.unwrap_or(false),
      options.capture.unwrap_or(false),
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
    let capture = options.unwrap_or_default().capture.unwrap_or(false);
    CodecEventState::remove_event_listener(
      self.codec.events(),
      &env,
      &event_type,
      &callback,
      capture,
    )
  }

  /// Dispatch an event to all registered listeners
  #[napi]
  pub fn dispatch_event(&self, env: Env, event_type: String) -> Result<bool> {
    event_target::dispatch(&env, self.codec.events(), &event_type);
    Ok(true) // Event was not cancelled
  }
}
