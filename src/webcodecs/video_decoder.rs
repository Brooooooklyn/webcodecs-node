//! VideoDecoder - WebCodecs API implementation
//!
//! Provides video decoding functionality using FFmpeg.
//! See: https://w3c.github.io/webcodecs/#videodecoder-interface
//!
//! This file is the JS side: the class, its state and its callbacks. [`config`] says what a
//! VideoDecoderConfig means, [`worker`] runs the queued work on its own thread, and [`session`]
//! drives FFmpeg for it.

mod color;
mod config;
mod session;
mod worker;

use crate::ffi::AVCodecID;
use crate::webcodecs::bitstream::nal::to_framing;
use crate::webcodecs::bitstream::{NalFraming, is_key_frame};
use crate::webcodecs::codec_core::Codec;
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::encoded_video_chunk::InternalSlice;
use crate::webcodecs::error::{throw_data_error, throw_type_error_unit, type_error};
use crate::webcodecs::event_target::{self, CodecEventState};
use crate::webcodecs::webidl::{FromDictionary, Instance, promise};
use crate::webcodecs::{CodecState, EncodedVideoChunk, EncodedVideoChunkType, VideoDecoderConfig};
pub(crate) use config::DEVICES;
use config::{DecoderPlan, invalid_config};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;
use session::DecoderSession;
use std::cell::Cell;
use worker::DecoderWork;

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

/// Result of isConfigSupported per WebCodecs spec
#[napi(object)]
pub struct VideoDecoderSupport {
  /// Whether the configuration is supported
  pub supported: bool,
  /// The configuration that was checked
  pub config: VideoDecoderConfig,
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
  codec: Codec<DecoderWork>,
  /// The next chunk has to be a key frame
  key_chunk_required: Cell<bool>,
  /// Codec and NAL unit framing of the last config, to check that a key chunk is one. `None` when
  /// that config is not supported.
  chunk_format: Cell<Option<(AVCodecID, NalFraming)>>,
}

#[napi]
impl VideoDecoder {
  /// Create a new VideoDecoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (frame: VideoFrame) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
      key_chunk_required: Cell::new(true),
      chunk_format: Cell::new(None),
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
  /// On a configured decoder, the frames of every chunk decoded before come out before the new
  /// config takes effect.
  ///
  /// `hardwareAcceleration: 'prefer-hardware'` uses the platform's decoder where there is one, and
  /// software otherwise. `'no-preference'` uses software.
  #[napi]
  pub fn configure(&self, env: Env, config: VideoDecoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-videodecoder-configure
    if let Some(message) = invalid_config(&config) {
      return throw_type_error_unit(&env, &message);
    }
    self.codec.check_open(&env, "configure")?;
    let plan = DecoderPlan::resolve(&config);
    // From now on, not from when the worker gets to it
    self.key_chunk_required.set(true);
    let format = plan.as_ref().ok().map(|plan| (plan.codec, plan.framing));
    self.chunk_format.set(format);
    self.codec.configure(&env, plan)
  }

  /// Decode an encoded video chunk
  #[napi]
  pub fn decode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "EncodedVideoChunk")] chunk: Instance<EncodedVideoChunk>,
  ) -> Result<()> {
    self.codec.check_configured(&env, "decode")?;
    if self.key_chunk_required.get() {
      if let Some(message) = self.key_chunk_error(&chunk) {
        return throw_data_error(&env, message);
      }
      self.key_chunk_required.set(false);
    }
    self.codec.process(&env, chunk.inner.clone())
  }

  /// Why the first chunk after configure() or flush() is no key frame, if it is not one.
  fn key_chunk_error(&self, chunk: &EncodedVideoChunk) -> Option<&'static str> {
    const REQUIRED: &str = "A key frame is required after configure() or flush().";
    let guard = chunk.inner.read().ok()?;
    let chunk = guard.as_ref()?;
    if chunk.chunk_type != EncodedVideoChunkType::Key {
      return Some(REQUIRED);
    }
    let (codec, framing) = self.chunk_format.get()?;
    let data = to_framing(chunk.data.as_slice(), framing);
    (is_key_frame(codec, &data, framing) == Some(false)).then_some(
      "An EncodedVideoChunk was marked as type `key` but wasn't a key frame. A key frame is \
       required after configure() or flush().",
    )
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
  /// W3C WebCodecs spec: Throws TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi(ts_args_type = "config: VideoDecoderConfig")]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: Unknown,
  ) -> Result<PromiseRaw<'env, VideoDecoderSupport>> {
    promise(env, || {
      let config = VideoDecoderConfig::convert(config)?;
      // https://w3c.github.io/webcodecs/#dom-videodecoder-isconfigsupported
      if let Some(message) = invalid_config(&config) {
        return Err(type_error(&message));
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
    })
  }

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: VideoDecoderEventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<VideoDecoderEventListenerOptions>,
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
