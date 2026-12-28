//! AudioEncoder - WebCodecs API implementation
//!
//! Provides audio encoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audioencoder-interface

use crate::codec::audio::{
  AudioEncoderSession, AudioEncoderSettings, EncodedAudio, explain_encoder,
};
use crate::codec::{Frame, Sink};
use crate::webcodecs::audio_config::{ConfigError, fill_encoder_defaults, resolve_encoder};
use crate::webcodecs::buffer_source::NewUint8Array;
use crate::webcodecs::codec_core::{Codec, CodecWork, not_opened, unsupported};
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::codec_queue::Output;
use crate::webcodecs::error::{throw_type_error, type_error};
use crate::webcodecs::event_target::{
  AddEventListenerOptions, DispatchedEvent, EventHandler, EventListener, EventListenerOptions,
};
use crate::webcodecs::external_memory::Reporting;
use crate::webcodecs::webidl::{DomString, FromDictionary, Instance, check_new, promise};
use crate::webcodecs::{
  AudioData, AudioEncoderConfig, AudioEncoderSupport, CodecState, EncodedAudioChunk,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Arc;

/// Output callback metadata for audio
#[napi(object, object_from_js = false)]
pub struct EncodedAudioChunkMetadata {
  /// Decoder configuration for this chunk
  pub decoder_config: Option<AudioDecoderConfigOutput>,
}

/// Decoder configuration output (for passing to decoder)
#[napi(object, object_from_js = false, object_to_js = false)]
pub struct AudioDecoderConfigOutput {
  /// Codec string
  pub codec: String,
  /// Codec description (e.g., AudioSpecificConfig for AAC) - Uint8Array per spec
  #[napi(ts_type = "Uint8Array")]
  pub description: Option<NewUint8Array>,
  /// Number of channels
  pub number_of_channels: u32,
  /// Sample rate - W3C spec uses float
  pub sample_rate: f64,
}

/// By hand for the order of the members, which napi-rs changes: optional ones last
impl ToNapiValue for AudioDecoderConfigOutput {
  unsafe fn to_napi_value(env: napi::sys::napi_env, config: Self) -> Result<napi::sys::napi_value> {
    let mut object = Object::new(&Env::from_raw(env))?;
    object.set("codec", config.codec)?;
    if let Some(description) = config.description {
      object.set("description", description)?;
    }
    object.set("numberOfChannels", config.number_of_channels)?;
    object.set("sampleRate", config.sample_rate)?;
    // SAFETY: the object is of this env
    unsafe { Object::to_napi_value(env, object) }
  }
}

/// Encode options for audio
#[napi(object)]
#[expect(dead_code, reason = "only a type for index.d.ts")]
pub struct AudioEncoderEncodeOptions {
  // The specification defines none
}

/// A resolved `configure()` call
struct Configuration {
  /// The codec string as given, repeated in the decoder config
  codec: String,
  settings: AudioEncoderSettings,
}

/// What an AudioEncoder does on its worker thread
#[derive(Default)]
struct EncoderWork {
  session: Option<AudioEncoderSession>,
  /// Decoder config of `session`, until its first output takes it along
  decoder_config: Option<AudioDecoderConfigOutput>,
}

fn output(encoded: EncodedAudio, decoder_config: Option<AudioDecoderConfigOutput>) -> Output {
  let bytes = encoded.data.as_slice().len();
  let chunk = EncodedAudioChunk::from(encoded);
  let metadata = EncodedAudioChunkMetadata { decoder_config };
  Output::new(bytes, FnArgs::from((Reporting(chunk), metadata)))
}

impl CodecWork for EncoderWork {
  const NAME: &'static str = "AudioEncoder";
  type Config = Configuration;
  /// The samples and their timestamp
  type Input = (Arc<Frame>, i64);

  /// With its thread
  fn memory(_: &Configuration) -> u64 {
    2 << 20
  }

  fn configure(
    &mut self,
    configuration: std::result::Result<Configuration, String>,
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let Configuration { codec, settings } = configuration.map_err(unsupported)?;
    let sample_rate = settings.sample_rate;
    let channels = settings.channels;
    let session = AudioEncoderSession::open(settings.clone())
      .map_err(|error| not_opened(error, |error| explain_encoder(&settings, error)))?;
    self.decoder_config = Some(AudioDecoderConfigOutput {
      codec,
      sample_rate: f64::from(sample_rate),
      number_of_channels: channels,
      description: session.description().map(NewUint8Array::from),
    });
    self.session = Some(session);
    Ok(())
  }

  fn process(
    &mut self,
    (frame, timestamp): (Arc<Frame>, i64),
    outputs: &mut dyn Sink<Output>,
  ) -> std::result::Result<(), String> {
    let session = self.session.as_mut().ok_or("No encoder")?;
    let decoder_config = &mut self.decoder_config;
    let reopened = session
      .fit_depth(&frame)
      .map_err(|error| not_opened(error, |error| format!("Failed to open encoder: {error}")))?;
    if reopened && let Some(config) = decoder_config {
      config.description = session.description().map(NewUint8Array::from);
    }
    let result = session.encode(&frame, timestamp, &mut |chunk| {
      outputs.push(output(chunk, decoder_config.take()));
    });
    result.map_err(|error| format!("Encode failed: {error}"))
  }

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> std::result::Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let decoder_config = &mut self.decoder_config;
    let result = session.flush(&mut |chunk| {
      outputs.push(output(chunk, decoder_config.take()));
    });
    result.map_err(|error| format!("EncodingError: Flush failed: {error}"))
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
  codec: Codec<EncoderWork>,
}

#[napi]
impl AudioEncoder {
  /// Create a new AudioEncoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(catch_unwind, constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadata) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
    })
  }

  /// Get encoder state
  #[napi(catch_unwind, getter)]
  pub fn state(&self) -> CodecState {
    self.codec.state()
  }

  /// Get number of pending encode operations (per WebCodecs spec)
  #[napi(catch_unwind, getter)]
  pub fn encode_queue_size(&self) -> u32 {
    self.codec.queue_size()
  }

  /// Set the dequeue event handler (per WebCodecs spec)
  ///
  /// The dequeue event fires when encodeQueueSize decreases,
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

  /// Configure the encoder
  ///
  /// On a configured encoder, the chunks of all audio encoded before come out before the new
  /// config takes effect.
  #[napi(catch_unwind)]
  pub fn configure(&self, env: Env, config: AudioEncoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-audioencoder-configure
    let settings = match resolve_encoder(&config) {
      Ok(settings) => Ok(settings),
      Err(ConfigError::Invalid(message)) => return throw_type_error(&env, &message),
      Err(ConfigError::Unsupported(message)) => Err(message),
    };
    self.codec.check_open(&env, "configure")?;
    let configuration = settings.map(|settings| Configuration {
      codec: config.codec,
      settings,
    });
    self.codec.configure(&env, configuration)
  }

  /// Encode audio data
  #[napi(catch_unwind)]
  pub fn encode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "AudioData")] data: Instance<AudioData>,
  ) -> Result<()> {
    // W3C spec: throw TypeError if AudioData is closed
    let Some(frame) = data.frame() else {
      return throw_type_error(&env, "Cannot encode a closed AudioData");
    };
    self.codec.check_configured(&env, "encode")?;
    self.codec.process(&env, (frame, data.timestamp()))
  }

  /// Flush the encoder
  /// Returns a Promise that resolves when flushing is complete
  #[napi(catch_unwind, ts_return_type = "Promise<void>")]
  pub fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    self.codec.flush(env)
  }

  /// Reset the encoder
  #[napi(catch_unwind)]
  pub fn reset(&self, env: Env) -> Result<()> {
    self.codec.reset(&env)
  }

  /// Close the encoder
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
    ts_args_type = "config: AudioEncoderConfig"
  )]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: Unknown,
  ) -> Result<PromiseRaw<'env, AudioEncoderSupport>> {
    promise(env, || {
      let config = AudioEncoderConfig::convert(config)?;
      // W3C WebCodecs spec: Validate config, reject with TypeError for invalid
      // https://w3c.github.io/webcodecs/#dom-audioencoder-isconfigsupported

      let settings = match resolve_encoder(&config) {
        Ok(settings) => Some(settings),
        Err(ConfigError::Invalid(message)) => return Err(type_error(&message)),
        Err(ConfigError::Unsupported(_)) => None,
      };
      let mut config = config;
      fill_encoder_defaults(&mut config);

      env.spawn_future(async move {
        // The encoder itself decides about rates, channels, bitrates and options
        let supported = match settings {
          Some(settings) => {
            tokio::task::spawn_blocking(move || AudioEncoderSession::open(settings).is_ok())
              .await
              .map_err(|error| Error::from_reason(error.to_string()))?
          }
          None => false,
        };
        Ok(AudioEncoderSupport { supported, config })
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
