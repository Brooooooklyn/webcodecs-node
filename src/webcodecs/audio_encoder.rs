//! AudioEncoder - WebCodecs API implementation
//!
//! Provides audio encoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#audioencoder-interface

use crate::codec::Frame;
use crate::codec::audio::{AudioEncoderSession, AudioEncoderSettings, EncodedAudio};
use crate::webcodecs::audio_config::{ConfigError, fill_encoder_defaults, resolve_encoder};
use crate::webcodecs::codec_core::{Codec, CodecWork, unsupported};
use crate::webcodecs::codec_epoch::{BufferedOutput, buffered_output};
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::error::{throw_type_error_unit, type_error};
use crate::webcodecs::event_target::{self, CodecEventState};
use crate::webcodecs::webidl::{FromDictionary, Instance, promise};
use crate::webcodecs::{
  AudioData, AudioEncoderConfig, AudioEncoderSupport, CodecState, EncodedAudioChunk,
};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;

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

impl EncoderWork {
  fn output(&mut self, encoded: EncodedAudio) -> BufferedOutput {
    let metadata = EncodedAudioChunkMetadata {
      decoder_config: self.decoder_config.take(),
    };
    buffered_output(FnArgs::from((
      EncodedAudioChunk::from_encoded(encoded),
      metadata,
    )))
  }
}

impl CodecWork for EncoderWork {
  const NAME: &'static str = "AudioEncoder";
  const FAILURE: &'static str = "Encode error occurred";
  type Config = Configuration;
  /// The samples and their timestamp
  type Input = (Frame, i64);

  fn configure(
    &mut self,
    configuration: std::result::Result<Configuration, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let Configuration { codec, settings } = configuration.map_err(unsupported)?;
    let sample_rate = settings.sample_rate;
    let channels = settings.channels;
    let session = AudioEncoderSession::open(settings).map_err(unsupported)?;
    self.decoder_config = Some(AudioDecoderConfigOutput {
      codec,
      sample_rate: Some(sample_rate as f64),
      number_of_channels: Some(channels),
      description: session
        .description()
        .map(|description| Uint8Array::from(description.to_vec())),
    });
    self.session = Some(session);
    Ok(())
  }

  fn process(
    &mut self,
    (frame, timestamp): (Frame, i64),
    outputs: &mut Vec<BufferedOutput>,
  ) -> std::result::Result<(), String> {
    let session = self.session.as_mut().ok_or("No encoder")?;
    let mut encoded = Vec::new();
    let result = session.encode(&frame, timestamp, &mut encoded);
    outputs.extend(encoded.into_iter().map(|chunk| self.output(chunk)));
    result.map_err(|error| format!("Encode failed: {error}"))
  }

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> std::result::Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let mut encoded = Vec::new();
    let result = session.flush(&mut encoded);
    outputs.extend(encoded.into_iter().map(|chunk| self.output(chunk)));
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
  #[napi(constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadata) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
    })
  }

  /// Get encoder state
  #[napi(getter)]
  pub fn state(&self) -> CodecState {
    self.codec.state()
  }

  /// Get number of pending encode operations (per WebCodecs spec)
  #[napi(getter)]
  pub fn encode_queue_size(&self) -> Result<u32> {
    self.codec.queue_size()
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

  /// Configure the encoder
  ///
  /// On a configured encoder, the chunks of all audio encoded before come out before the new
  /// config takes effect.
  #[napi]
  pub fn configure(&self, env: Env, config: AudioEncoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-audioencoder-configure
    let settings = match resolve_encoder(&config) {
      Ok(settings) => Ok(settings),
      Err(ConfigError::Invalid(message)) => return throw_type_error_unit(&env, &message),
      Err(ConfigError::Unsupported(message)) => Err(message),
    };
    self.codec.check_open(&env, "configure")?;
    let configuration = settings.map(|settings| Configuration {
      codec: config.codec.unwrap_or_default(),
      settings,
    });
    self.codec.configure(&env, configuration)
  }

  /// Encode audio data
  #[napi]
  pub fn encode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "AudioData")] data: Instance<AudioData>,
  ) -> Result<()> {
    // W3C spec: throw TypeError if AudioData is closed
    if data.closed()? {
      return throw_type_error_unit(&env, "Cannot encode a closed AudioData");
    }
    self.codec.check_configured(&env, "encode")?;
    // Shares the samples with the AudioData; the worker only reads them
    let frame = data
      .with_frame(|frame| frame.shallow_clone())?
      .map_err(|error| {
        Error::new(
          Status::GenericFailure,
          format!("Failed to reference frame: {error}"),
        )
      })?;
    self.codec.process(&env, (frame, data.timestamp()?))
  }

  /// Flush the encoder
  /// Returns a Promise that resolves when flushing is complete
  #[napi(ts_return_type = "Promise<void>")]
  pub fn flush<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Unknown<'env>>> {
    self.codec.flush(env)
  }

  /// Reset the encoder
  #[napi]
  pub fn reset(&self, env: Env) -> Result<()> {
    self.codec.reset(&env)
  }

  /// Close the encoder
  #[napi]
  pub fn close(&self, env: Env) -> Result<()> {
    self.codec.close(&env)
  }

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Rejects with TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi(ts_args_type = "config: AudioEncoderConfig")]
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
        let supported =
          settings.is_some_and(|settings| AudioEncoderSession::open(settings).is_ok());
        Ok(AudioEncoderSupport { supported, config })
      })
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: AudioEncoderEventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<AudioEncoderEventListenerOptions>,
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
