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
mod types;
mod worker;

use std::cell::Cell;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::UnknownReturnValue;
use napi_derive::napi;

use crate::webcodecs::codec_core::Codec;
use crate::webcodecs::codec_object::CodecInit;
use crate::webcodecs::error::{throw_data_error, throw_type_error_unit, type_error};
use crate::webcodecs::event_target::{self, CodecEventState};
use crate::webcodecs::webidl::{FromDictionary, Instance, promise};
use crate::webcodecs::{VideoEncoderConfig, VideoFrame, VideoPixelFormat};

pub(crate) use hardware::devices as hardware_devices;
use output::Orientation;
pub use types::*;
use worker::{EncodeRequest, EncoderWork};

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
  codec: Codec<EncoderWork>,
  /// Orientation of the first frame encoded after configure(). Encoding a frame with a
  /// different one throws a non-fatal DataError.
  session_orientation: Cell<Option<Orientation>>,
}

#[napi]
impl VideoEncoder {
  /// Create a new VideoEncoder with init dictionary (per WebCodecs spec)
  ///
  /// @param init - Init dictionary containing output and error callbacks
  #[napi(constructor)]
  pub fn new(
    env: Env,
    this: This,
    #[napi(
      ts_arg_type = "{ output: (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => void, error: (error: DOMException) => void }"
    )]
    init: CodecInit,
  ) -> Result<Self> {
    Ok(Self {
      codec: Codec::new(&env, this, init)?,
      session_orientation: Cell::new(None),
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
  /// On a configured encoder, the chunks of every frame encoded before come out before the new
  /// config takes effect. If only `bitrate` or `framerate` change, encoders that can do so take
  /// them without a key frame.
  #[napi]
  pub fn configure(&self, env: Env, config: VideoEncoderConfig) -> Result<()> {
    // https://w3c.github.io/webcodecs/#dom-videoencoder-configure
    if let Some(message) = config::type_error(&config) {
      return throw_type_error_unit(&env, message);
    }
    self.codec.check_open(&env, "configure")?;
    // The next frame may have another orientation, whenever the worker gets to this config.
    self.session_orientation.set(None);
    self.codec.configure(&env, config::resolve(&config))
  }

  /// Encode a frame
  #[napi]
  pub fn encode(
    &self,
    env: Env,
    #[napi(ts_arg_type = "VideoFrame")] frame: Instance<VideoFrame>,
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

    self.codec.check_configured(&env, "encode")?;
    // W3C spec: the first frame encoded after configure() establishes the
    // session orientation; a frame with a different orientation is rejected
    // with a non-fatal DataError (thrown synchronously, before queueing).
    if self.session_orientation.get().unwrap_or(orientation) != orientation {
      return throw_data_error(
        &env,
        "Frame orientation differs from the session orientation",
      );
    }
    self.session_orientation.set(Some(orientation));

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
    self.codec.process(&env, request)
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

  // ============================================================================
  // EventTarget interface (W3C DOM spec)
  // ============================================================================

  /// Add an event listener for the specified event type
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
    ts_args_type = "eventType: string, callback: (event: Event) => unknown, options?: EventListenerOptions | undefined | null"
  )]
  pub fn remove_event_listener(
    &self,
    env: Env,
    event_type: String,
    callback: FunctionRef<Unknown<'static>, UnknownReturnValue>,
    options: Option<EventListenerOptions>,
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

  /// Check if a configuration is supported
  /// Returns a Promise that resolves with support information
  ///
  /// W3C WebCodecs spec: Throws TypeError for invalid configs,
  /// returns { supported: false } for valid but unsupported configs.
  #[napi(ts_args_type = "config: VideoEncoderConfig")]
  pub fn is_config_supported<'env>(
    env: &'env Env,
    config: Unknown,
  ) -> Result<PromiseRaw<'env, VideoEncoderSupport>> {
    promise(env, || {
      let config = VideoEncoderConfig::convert(config)?;
      // https://w3c.github.io/webcodecs/#dom-videoencoder-isconfigsupported
      if let Some(message) = config::type_error(&config) {
        return Err(type_error(message));
      }
      env.spawn_future(async move {
        Ok(VideoEncoderSupport {
          supported: config::resolve(&config).is_ok(),
          config,
        })
      })
    })
  }
}
