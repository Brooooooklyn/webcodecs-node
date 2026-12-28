//! AudioDecoder - WebCodecs API implementation
//!
//! Provides audio decoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audiodecoder-interface

use crate::codec::Sink;
use crate::codec::audio::{
  AudioDecoderSession, AudioDecoderSettings, DecodedAudio, explain_decoder,
};
use crate::webcodecs::audio_config::{ConfigError, check_decoder, resolve_decoder};
use crate::webcodecs::codec_core::{Codec, CodecWork, not_opened, unsupported};
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::codec_queue::Output;
use crate::webcodecs::encoded_audio_chunk::{EncodedAudioChunkInner, EncodedAudioChunkType};
use crate::webcodecs::error::{throw_data_error, throw_type_error, type_error};
use crate::webcodecs::event_target::{
  AddEventListenerOptions, DispatchedEvent, EventHandler, EventListener, EventListenerOptions,
};
use crate::webcodecs::external_memory::Reporting;
use crate::webcodecs::webidl::{DomString, FromDictionary, Instance, check_new, promise};
use crate::webcodecs::{
  AudioData, AudioDecoderConfig, AudioDecoderSupport, CodecState, EncodedAudioChunk,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::cell::Cell;
use std::sync::Arc;

/// What an AudioDecoder does on its worker thread
#[derive(Default)]
struct DecoderWork {
  session: Option<AudioDecoderSession>,
}

impl CodecWork for DecoderWork {
  const NAME: &'static str = "AudioDecoder";
  type Config = AudioDecoderSettings;
  type Input = Arc<EncodedAudioChunkInner>;

  /// With its thread
  fn memory(_: &AudioDecoderSettings) -> u64 {
    2 << 20
  }

  fn configure(
    &mut self,
    settings: std::result::Result<AudioDecoderSettings, String>,
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let settings = settings.map_err(unsupported)?;
    let session = AudioDecoderSession::open(&settings)
      .map_err(|error| not_opened(error, |error| explain_decoder(&settings, error)))?;
    self.session = Some(session);
    Ok(())
  }

  fn process(
    &mut self,
    chunk: Arc<EncodedAudioChunkInner>,
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String> {
    let data = chunk.data.as_slice();
    // W3C spec: Empty data should trigger EncodingError
    if data.is_empty() {
      return Err("EncodingError: Cannot decode empty audio chunk data".into());
    }
    let session = self.session.as_mut().ok_or("No decoder")?;
    let result = session.decode(data, chunk.timestamp_us, &mut |data| {
      outputs.push(output(data))
    });
    result.map_err(|error| format!("Decode failed: {error}"))
  }

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> std::result::Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let result = session.flush(&mut |data| outputs.push(output(data)));
    result.map_err(|error| format!("EncodingError: Flush failed: {error}"))
  }
}

fn output(decoded: DecodedAudio) -> Output {
  let bytes = decoded.frame.byte_size();
  let data = AudioData::from_internal(decoded.frame, decoded.timestamp);
  Output::new(bytes, Reporting(data))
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
  #[napi(catch_unwind, constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (data: AudioData) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
      key_chunk_required: Cell::new(true),
    })
  }

  /// Get decoder state
  #[napi(catch_unwind, getter)]
  pub fn state(&self) -> CodecState {
    self.codec.state()
  }

  /// Get number of pending decode operations (per WebCodecs spec)
  #[napi(catch_unwind, getter)]
  pub fn decode_queue_size(&self) -> u32 {
    self.codec.queue_size()
  }

  /// Set the dequeue event handler (per WebCodecs spec)
  ///
  /// The dequeue event fires when decodeQueueSize decreases,
  /// allowing backpressure management.
  #[napi(
    catch_unwind,
    setter,
    ts_args_type = "callback: ((event: Event) => unknown) | undefined | null"
  )]
  pub fn set_ondequeue(&self, env: &Env, callback: EventHandler) -> Result<()> {
    self.codec.set_ondequeue(env, callback)
  }

  /// Get the dequeue event handler (per WebCodecs spec)
  #[napi(
    catch_unwind,
    getter,
    ts_return_type = "((event: Event) => unknown) | null"
  )]
  pub fn get_ondequeue(&self, env: &Env) -> Option<Unknown<'static>> {
    self.codec.ondequeue(env)
  }

  /// Configure the decoder
  ///
  /// On a configured decoder, the audio of every chunk decoded before comes out before the new
  /// config takes effect.
  #[napi(catch_unwind)]
  pub fn configure(&self, env: Env, config: AudioDecoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-audiodecoder-configure
    let settings = match resolve_decoder(&config) {
      Ok(settings) => Ok(settings),
      Err(ConfigError::Invalid(message)) => return throw_type_error(&env, &message),
      Err(ConfigError::Unsupported(message)) => Err(message),
    };
    self.codec.check_open(&env, "configure")?;
    // From now on, not from when the worker gets to it
    self.key_chunk_required.set(true);
    self.codec.configure(&env, settings)
  }

  /// Decode an encoded audio chunk
  #[napi(catch_unwind)]
  pub fn decode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "EncodedAudioChunk")] chunk: Instance<EncodedAudioChunk>,
  ) -> Result<()> {
    self.codec.check_configured(&env, "decode")?;
    // W3C spec: throw DataError if first chunk is not a keyframe
    if self.key_chunk_required.get() {
      if chunk.inner.chunk_type != EncodedAudioChunkType::Key {
        return throw_data_error(&env, "First chunk must be a keyframe");
      }
      self.key_chunk_required.set(false);
    }
    self.codec.process(&env, chunk.inner.clone())
  }

  /// Flush the decoder
  /// Returns a Promise that resolves when flushing is complete
  #[napi(catch_unwind, ts_return_type = "Promise<void>")]
  pub fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    self.key_chunk_required.set(true);
    self.codec.flush(env)
  }

  /// Reset the decoder
  #[napi(catch_unwind)]
  pub fn reset(&self, env: Env) -> Result<()> {
    self.codec.reset(&env)
  }

  /// Close the decoder
  #[napi(catch_unwind)]
  pub fn close(&self, env: Env) -> Result<()> {
    self.codec.close(&env)
  }

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Rejects with TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi(
    catch_unwind,
    writable,
    enumerable,
    configurable,
    ts_args_type = "config: AudioDecoderConfig"
  )]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: Unknown,
  ) -> Result<PromiseRaw<'env, AudioDecoderSupport>> {
    promise(env, || {
      let config = AudioDecoderConfig::convert(config)?;
      // W3C WebCodecs spec: Validate config, reject with TypeError for invalid
      // https://w3c.github.io/webcodecs/#dom-audiodecoder-isconfigsupported
      if config.codec.trim().is_empty() {
        return Err(type_error("codec is required"));
      }
      if config.sample_rate == 0 {
        return Err(type_error("sampleRate must be greater than 0"));
      }
      if config.number_of_channels == 0 {
        return Err(type_error("numberOfChannels must be greater than 0"));
      }

      let probe = AudioDecoderConfig {
        codec: config.codec.clone(),
        sample_rate: config.sample_rate,
        number_of_channels: config.number_of_channels,
        description: None,
      };
      env.spawn_future(async move {
        let supported = tokio::task::spawn_blocking(move || check_decoder(&probe).is_ok())
          .await
          .map_err(|error| Error::from_reason(error.to_string()))?;
        Ok(AudioDecoderSupport { supported, config })
      })
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
  #[napi(
    catch_unwind,
    ts_args_type = "eventType: string, callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined, options?: AddEventListenerOptions | boolean | undefined | null"
  )]
  pub fn add_event_listener(
    &self,
    env: Env,
    event_type: DomString,
    callback: EventListener,
    options: AddEventListenerOptions,
  ) -> Result<()> {
    self
      .codec
      .add_event_listener(&env, event_type.0, callback, options)
  }

  /// Remove an event listener for the specified event type
  #[napi(
    catch_unwind,
    ts_args_type = "eventType: string, callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined, options?: EventListenerOptions | boolean | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: DomString,
    callback: EventListener,
    options: EventListenerOptions,
  ) {
    self
      .codec
      .remove_event_listener(&env, &event_type.0, callback, options);
  }

  /// Dispatch an event to all registered listeners. A string stands for an event of that type.
  ///
  /// Returns false if a listener canceled the event.
  #[napi(catch_unwind, ts_args_type = "event: Event | string")]
  pub fn dispatch_event(&self, env: Env, event: DispatchedEvent) -> Result<bool> {
    self.codec.dispatch_event(&env, event)
  }
}
