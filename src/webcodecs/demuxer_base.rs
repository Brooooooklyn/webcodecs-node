//! Demuxer Base - Shared types and traits for container demuxers
//!
//! Mp4Demuxer, WebMDemuxer and MkvDemuxer are the same class for different
//! containers. `demuxer_members!` gives each of them its members, over the shared
//! `DemuxerInner`.

use crate::codec::Packet;
use crate::codec::demuxer::{DemuxerContext, InputContainer, MediaType, StreamInfo};
use crate::ffi::AV_NOPTS_VALUE;
use crate::webcodecs::buffer_source;
use crate::webcodecs::container_codec::{codec_string, description};
use crate::webcodecs::encoded_audio_chunk::{
  EncodedAudioChunk, EncodedAudioChunkInit, EncodedAudioChunkType,
};
use crate::webcodecs::encoded_video_chunk::{EncodedVideoChunk, EncodedVideoChunkType};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use futures::executor::block_on;
use napi::bindgen_prelude::*;
use napi::threadsafe_function::{
  ThreadsafeFunction, ThreadsafeFunctionCallMode, UnknownReturnValue,
};
use napi_derive::napi;
use std::any::Any;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

// ============================================================================
// Callback Type Aliases
// ============================================================================

/// Type alias for video output callback
pub type VideoOutputCallback = Arc<
  ThreadsafeFunction<
    EncodedVideoChunk,
    UnknownReturnValue,
    EncodedVideoChunk,
    Status,
    false,
    true,
    64,
  >,
>;

/// Type alias for audio output callback
pub type AudioOutputCallback = Arc<
  ThreadsafeFunction<
    EncodedAudioChunk,
    UnknownReturnValue,
    EncodedAudioChunk,
    Status,
    false,
    true,
    64,
  >,
>;

/// Type alias for error callback
pub type ErrorCallback =
  Arc<ThreadsafeFunction<Error, UnknownReturnValue, Error, Status, false, true, 64>>;

// ============================================================================
// Shared State Types
// ============================================================================

/// Demuxer state machine
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemuxerState {
  /// Initial state - not yet loaded
  Unloaded,
  /// File/buffer loaded, ready to demux
  Ready,
  /// Currently demuxing
  Demuxing,
  /// All packets read
  EndOfStream,
  /// Closed
  Closed,
}

impl DemuxerState {
  /// Convert state to string representation
  pub fn as_str(&self) -> &'static str {
    match self {
      DemuxerState::Unloaded => "unloaded",
      DemuxerState::Ready => "ready",
      DemuxerState::Demuxing => "demuxing",
      DemuxerState::EndOfStream => "ended",
      DemuxerState::Closed => "closed",
    }
  }
}

/// Whether a demuxer still takes a source, readable without its mutex.
///
/// The JS thread claims it when it accepts a `load()` or `loadBuffer()` call,
/// so a call that cannot succeed (another load still running, a source already
/// loaded, or the demuxer closed) is rejected at once, without waiting for the
/// mutex and without copying its input. A load that fails while the demuxer is
/// still unloaded gives the claim back; `close()` keeps it claimed.
#[derive(Clone, Default)]
pub struct LoadClaim(Arc<AtomicBool>);

impl LoadClaim {
  fn try_claim(&self) -> bool {
    self
      .0
      .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
      .is_ok()
  }

  fn set(&self, claimed: bool) {
    self.0.store(claimed, Ordering::Release);
  }
}

fn already_loaded_error() -> Error {
  Error::new(
    Status::GenericFailure,
    "Demuxer already loaded. Call close() first.",
  )
}

// ============================================================================
// JavaScript-facing Types
// ============================================================================

/// Track information exposed to JavaScript
#[napi(object)]
#[derive(Debug, Clone)]
pub struct DemuxerTrackInfo {
  /// Track index
  pub index: i32,
  /// Track type ("video" or "audio")
  pub track_type: String,
  /// Codec string (WebCodecs format)
  pub codec: String,
  /// Duration in microseconds
  pub duration: Option<i64>,
  /// Coded width (video only)
  pub coded_width: Option<u32>,
  /// Coded height (video only)
  pub coded_height: Option<u32>,
  /// Sample rate (audio only)
  pub sample_rate: Option<u32>,
  /// Number of channels (audio only)
  pub number_of_channels: Option<u32>,
}

/// Video decoder configuration exposed to JavaScript
#[napi(object)]
pub struct DemuxerVideoDecoderConfig {
  /// Codec string
  pub codec: String,
  /// Coded width
  pub coded_width: u32,
  /// Coded height
  pub coded_height: u32,
  /// Codec-specific description data (avcC/hvcC)
  pub description: Option<Uint8Array>,
  /// Colour space, when the container or the bitstream says it
  pub color_space: Option<VideoColorSpaceInit>,
}

/// Audio decoder configuration exposed to JavaScript
#[napi(object)]
pub struct DemuxerAudioDecoderConfig {
  /// Codec string
  pub codec: String,
  /// Sample rate
  pub sample_rate: u32,
  /// Number of channels
  pub number_of_channels: u32,
  /// Codec-specific description data
  pub description: Option<Uint8Array>,
}

/// A chunk from either selected track, the value that async iteration yields:
/// `{ chunkType: 'video', videoChunk }` or `{ chunkType: 'audio', audioChunk }`.
pub enum DemuxerChunk {
  Video(EncodedVideoChunk),
  Audio(EncodedAudioChunk),
}

impl ToNapiValue for DemuxerChunk {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    use napi::sys;

    // Create empty object
    let mut raw_obj: sys::napi_value = std::ptr::null_mut();
    let status = unsafe { sys::napi_create_object(env, &mut raw_obj) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(
        Status::GenericFailure,
        "Failed to create object",
      ));
    }

    let mut obj = unsafe { Object::from_napi_value(env, raw_obj)? };

    match val {
      Self::Video(chunk) => {
        obj.set("chunkType", "video")?;
        obj.set("videoChunk", chunk)?;
      }
      Self::Audio(chunk) => {
        obj.set("chunkType", "audio")?;
        obj.set("audioChunk", chunk)?;
      }
    }

    unsafe { Object::to_napi_value(env, obj) }
  }
}

// ============================================================================
// DemuxerFormat Trait - Format-specific behavior
// ============================================================================

/// What sets one demuxer class apart from the others.
pub trait DemuxerFormat: Send + Sync + 'static {
  /// The container it reads. Any other input is an error.
  const CONTAINER: InputContainer;
}

// ============================================================================
// Constructor options
// ============================================================================

/// The dictionary that every demuxer constructor takes.
pub struct DemuxerInit {
  video_output: Option<VideoOutputCallback>,
  audio_output: Option<AudioOutputCallback>,
  error: ErrorCallback,
}

/// A thread-safe handle to a callback. Its queue is bounded, so a slow consumer
/// slows the demuxer down instead of piling up chunks.
fn thread_safe<T: ToNapiValue + JsValuesTupleIntoVec + 'static>(
  callback: Function<T, UnknownReturnValue>,
) -> Result<Arc<ThreadsafeFunction<T, UnknownReturnValue, T, Status, false, true, 64>>> {
  callback
    .build_threadsafe_function()
    .callee_handled::<false>()
    .weak::<true>()
    .max_queue_size::<64>()
    .build()
    .map(Arc::new)
}

impl FromNapiValue for DemuxerInit {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let init = unsafe { Object::from_napi_value(env, value)? };

    // A value that is not a function counts as no callback
    let video_output = init
      .get_named_property::<Option<Function<EncodedVideoChunk, UnknownReturnValue>>>("videoOutput")
      .unwrap_or_default()
      .map(thread_safe)
      .transpose()?;
    let audio_output = init
      .get_named_property::<Option<Function<EncodedAudioChunk, UnknownReturnValue>>>("audioOutput")
      .unwrap_or_default()
      .map(thread_safe)
      .transpose()?;

    let Ok(error) = init.get_named_property::<Function<Error, UnknownReturnValue>>("error") else {
      let message = "error callback is required";
      Env::from_raw(env).throw_type_error(message, None)?;
      return Err(Error::new(Status::InvalidArg, message));
    };

    Ok(Self {
      video_output,
      audio_output,
      error: thread_safe(error)?,
    })
  }
}

// ============================================================================
// DemuxerInner - Generic demuxer implementation
// ============================================================================

/// Internal state for generic demuxer
pub struct DemuxerInner<F: DemuxerFormat> {
  /// FFmpeg demuxer context
  pub demuxer: Option<DemuxerContext>,
  /// Current state
  pub state: DemuxerState,
  /// Parsed track information
  pub tracks: Vec<DemuxerTrackInfo>,
  /// Selected video track index
  pub selected_video_track: Option<i32>,
  /// Selected audio track index
  pub selected_audio_track: Option<i32>,
  /// Video output callback
  pub video_callback: Option<VideoOutputCallback>,
  /// Audio output callback
  pub audio_callback: Option<AudioOutputCallback>,
  /// Error callback
  pub error_callback: ErrorCallback,
  /// Whether a callback-based demux()/demuxAsync() session currently owns the
  /// packet stream. FFmpeg packet reads are serialized by the mutex, but the
  /// JavaScript callbacks happen after that mutex is released. Without an
  /// explicit session guard, two callers can therefore enqueue adjacent
  /// packets in the opposite order.
  callback_demux_active: bool,
  /// Set while a load runs, after a source is loaded, and after close().
  load_claim: LoadClaim,
  /// Phantom data for format type
  _format: PhantomData<F>,
}

impl<F: DemuxerFormat> DemuxerInner<F> {
  /// Create a new demuxer inner state
  pub fn new(init: DemuxerInit) -> Self {
    Self {
      demuxer: None,
      state: DemuxerState::Unloaded,
      tracks: Vec::new(),
      selected_video_track: None,
      selected_audio_track: None,
      video_callback: init.video_output,
      audio_callback: init.audio_output,
      error_callback: init.error,
      callback_demux_active: false,
      load_claim: LoadClaim::default(),
      _format: PhantomData,
    }
  }

  /// Reserve the packet stream for one callback-based demux session.
  pub fn begin_callback_demux(&mut self) -> Result<()> {
    if self.callback_demux_active {
      return Err(Error::new(
        Status::GenericFailure,
        "A demux operation is already in progress",
      ));
    }

    // Async iteration reads one packet at a time and leaves the shared state in
    // Demuxing after yielding. It does not own a persistent callback session,
    // so a callback demux may resume from that idle iterator state.
    if self.state != DemuxerState::Ready && self.state != DemuxerState::Demuxing {
      return Err(Error::new(
        Status::GenericFailure,
        "Demuxer is not ready for a callback demux operation",
      ));
    }

    self.callback_demux_active = true;
    Ok(())
  }

  /// Release a callback-based demux session. A count-limited batch remains
  /// usable for a later batch, while EOF and close keep their terminal states.
  fn finish_callback_demux(&mut self) {
    self.callback_demux_active = false;
    if self.state == DemuxerState::Demuxing {
      self.state = DemuxerState::Ready;
    }
  }

  /// The claim that `load()` and `loadBuffer()` take on the JS thread.
  pub fn load_claim(&self) -> LoadClaim {
    self.load_claim.clone()
  }

  /// Fails unless no source was loaded yet (and the demuxer is not closed).
  fn check_unloaded(&self) -> Result<()> {
    if self.state != DemuxerState::Unloaded {
      return Err(already_loaded_error());
    }
    Ok(())
  }

  /// Load from a file path
  pub fn load_file(&mut self, path: &str) -> Result<()> {
    self.check_unloaded()?;

    let demuxer = DemuxerContext::open_file(path, F::CONTAINER).map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to open file: {}", e),
      )
    })?;

    self.finish_load(demuxer);
    Ok(())
  }

  /// Load from a buffer
  ///
  /// Takes a copy: the demuxer reads it on worker threads for as long as it is
  /// open, so it must never point into a JS buffer that JS can detach or resize.
  pub fn load_buffer(&mut self, data: Vec<u8>) -> Result<()> {
    self.check_unloaded()?;

    let demuxer = DemuxerContext::open_buffer(data, F::CONTAINER).map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to open buffer: {}", e),
      )
    })?;

    self.finish_load(demuxer);
    Ok(())
  }

  /// Complete the load process (shared between file and buffer loading)
  fn finish_load(&mut self, demuxer: DemuxerContext) {
    // Cover art is a video stream to FFmpeg, but not something to play
    let first = |media_type| {
      let mut streams = demuxer.streams().iter();
      streams
        .find(|s| s.media_type == media_type && !s.attached_picture)
        .map(|s| s.index)
    };
    let selected_video_track = first(MediaType::Video);
    let selected_audio_track = first(MediaType::Audio);
    let tracks = demuxer.streams().iter().map(track_info).collect();

    self.demuxer = Some(demuxer);
    self.tracks = tracks;
    self.selected_video_track = selected_video_track;
    self.selected_audio_track = selected_audio_track;
    self.state = DemuxerState::Ready;
  }

  /// Get all tracks
  pub fn get_tracks(&self) -> Vec<DemuxerTrackInfo> {
    self.tracks.clone()
  }

  /// Get container duration in microseconds
  pub fn get_duration(&self) -> Option<i64> {
    self.demuxer.as_ref().and_then(|d| d.duration_us())
  }

  /// Get video decoder configuration for the selected video track
  pub fn get_video_decoder_config(&self) -> Option<DemuxerVideoDecoderConfig> {
    let demuxer = self.demuxer.as_ref()?;
    let video_index = self.selected_video_track?;

    demuxer
      .get_stream(video_index)
      .map(|s| DemuxerVideoDecoderConfig {
        codec: codec_string(s),
        coded_width: s.width.unwrap_or(0),
        coded_height: s.height.unwrap_or(0),
        description: description(s).map(Uint8Array::new),
        color_space: s.color.to_webcodecs(),
      })
  }

  /// Get audio decoder configuration for the selected audio track
  pub fn get_audio_decoder_config(&self) -> Option<DemuxerAudioDecoderConfig> {
    let demuxer = self.demuxer.as_ref()?;
    let audio_index = self.selected_audio_track?;

    demuxer
      .get_stream(audio_index)
      .map(|s| DemuxerAudioDecoderConfig {
        codec: codec_string(s),
        sample_rate: s.sample_rate.unwrap_or(0),
        number_of_channels: s.channels.unwrap_or(0),
        description: description(s).map(Uint8Array::new),
      })
  }

  /// Select a video track by index
  pub fn select_video_track(&mut self, track_index: i32) -> Result<()> {
    let track = self.tracks.iter().find(|t| t.index == track_index);
    match track {
      Some(t) if t.track_type == "video" => {
        self.selected_video_track = Some(track_index);
        Ok(())
      }
      Some(_) => Err(Error::new(
        Status::GenericFailure,
        format!("Track {} is not a video track", track_index),
      )),
      None => Err(Error::new(
        Status::GenericFailure,
        format!("Track {} not found", track_index),
      )),
    }
  }

  /// Select an audio track by index
  pub fn select_audio_track(&mut self, track_index: i32) -> Result<()> {
    let track = self.tracks.iter().find(|t| t.index == track_index);
    match track {
      Some(t) if t.track_type == "audio" => {
        self.selected_audio_track = Some(track_index);
        Ok(())
      }
      Some(_) => Err(Error::new(
        Status::GenericFailure,
        format!("Track {} is not an audio track", track_index),
      )),
      None => Err(Error::new(
        Status::GenericFailure,
        format!("Track {} not found", track_index),
      )),
    }
  }

  /// Seek to a timestamp in microseconds
  pub fn seek(&mut self, timestamp_us: i64) -> Result<()> {
    if self.callback_demux_active {
      return Err(Error::new(
        Status::GenericFailure,
        "Cannot seek while a callback demux operation is in progress",
      ));
    }

    let stream_index = self.selected_video_track.unwrap_or(-1);

    let demuxer = self
      .demuxer
      .as_mut()
      .ok_or_else(|| Error::new(Status::GenericFailure, "Demuxer not loaded"))?;

    // FFmpeg takes a time in the stream's time base, or in microseconds when no
    // stream is named
    let timestamp = match demuxer.get_stream(stream_index).map(|s| s.time_base) {
      Some((num @ 1.., den @ 1..)) => {
        let ticks = i128::from(timestamp_us) * i128::from(den) / (1_000_000 * i128::from(num));
        saturate(ticks)
      }
      _ => timestamp_us,
    };

    demuxer
      .seek(stream_index, timestamp, true)
      .map_err(|e| Error::new(Status::GenericFailure, format!("Seek failed: {}", e)))?;

    // Reset state to ready for more demuxing
    if self.state == DemuxerState::EndOfStream {
      self.state = DemuxerState::Ready;
    }

    Ok(())
  }

  /// Read the next chunk from the demuxer for async iteration
  ///
  /// Returns `Ok(Some(chunk))` for video/audio packets, `Ok(None)` for EOF,
  /// or `Err` for errors. Packets from unselected tracks are skipped.
  ///
  /// This is a blocking operation and should be called from a blocking context
  /// (e.g., `tokio::task::spawn_blocking`).
  pub fn read_next_chunk(&mut self) -> Result<Option<DemuxerChunk>> {
    if self.state != DemuxerState::Ready
      && self.state != DemuxerState::Demuxing
      && self.state != DemuxerState::EndOfStream
    {
      return Err(Error::new(
        Status::GenericFailure,
        "Demuxer is not ready. Call load() first.",
      ));
    }

    // If we've reached end of stream, return None
    if self.state == DemuxerState::EndOfStream {
      return Ok(None);
    }

    let Some(demuxer) = self.demuxer.as_mut() else {
      self.state = DemuxerState::EndOfStream;
      return Ok(None);
    };
    self.state = DemuxerState::Demuxing;

    loop {
      let Some((packet, stream_index)) = demuxer
        .read_packet()
        .map_err(|e| Error::new(Status::GenericFailure, format!("Demuxer error: {e}")))?
      else {
        self.state = DemuxerState::EndOfStream;
        return Ok(None);
      };
      // A stream that is not selected, or one that appeared after the header
      // and that no track stands for
      let Some(stream) = demuxer.get_stream(stream_index) else {
        continue;
      };
      if Some(stream_index) == self.selected_video_track {
        return Ok(Some(DemuxerChunk::Video(video_chunk(
          packet,
          stream.time_base,
        ))));
      }
      if Some(stream_index) == self.selected_audio_track {
        return audio_chunk(packet, stream.time_base).map(|chunk| Some(DemuxerChunk::Audio(chunk)));
      }
    }
  }

  /// Close the demuxer and release resources
  pub fn close(&mut self) {
    self.demuxer = None;
    self.tracks.clear();
    self.selected_video_track = None;
    self.selected_audio_track = None;
    self.callback_demux_active = false;
    self.state = DemuxerState::Closed;
    // A closed demuxer never takes a source again.
    self.load_claim.set(true);
  }

  /// Get current state as string
  pub fn state_string(&self) -> &'static str {
    self.state.as_str()
  }
}

// ============================================================================
// The JavaScript classes
// ============================================================================

/// Lock a demuxer's state.
pub fn lock_inner<F: DemuxerFormat>(
  inner: &Mutex<DemuxerInner<F>>,
) -> Result<MutexGuard<'_, DemuxerInner<F>>> {
  inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))
}

/// Run `task` on a blocking thread: FFmpeg reads and waits there.
pub async fn run_blocking<T: Send + 'static>(
  task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
  tokio::task::spawn_blocking(task)
    .await
    .map_err(|e| Error::new(Status::GenericFailure, format!("Task error: {}", e)))?
}

/// The members of a demuxer class. The classes differ in their name, their
/// documentation and the container they accept.
macro_rules! demuxer_members {
  ($class:ident, $init:ident) => {
    pub type $init = DemuxerInit;

    impl AsyncGenerator for $class {
      type Yield = DemuxerChunk;
      type Next = ();
      type Return = ();

      fn next(
        &mut self,
        _value: Option<Self::Next>,
      ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
        let inner = self.inner.clone();
        run_blocking(move || lock_inner(&inner)?.read_next_chunk())
      }
    }

    #[napi]
    impl $class {
      /// Create a demuxer. It reads nothing before `load()` or `loadBuffer()`.
      #[napi(constructor)]
      pub fn new(init: $init) -> Result<Self> {
        let inner = DemuxerInner::new(init);
        Ok(Self {
          load_claim: inner.load_claim(),
          inner: Arc::new(Mutex::new(inner)),
        })
      }

      /// Load a file
      ///
      /// `path` is always the name of a local file. It is never read as a URL.
      #[napi(ts_return_type = "Promise<void>")]
      pub fn load<'env>(&self, env: &'env Env, path: String) -> Result<PromiseRaw<'env, ()>> {
        load_file_from_js(env, &self.inner, &self.load_claim, path)
      }

      /// Load a file that is already in memory
      ///
      /// The bytes are copied when this is called, so the caller may reuse,
      /// detach or resize the buffer afterwards.
      #[napi(ts_args_type = "data: Uint8Array", ts_return_type = "Promise<void>")]
      pub fn load_buffer<'env>(
        &self,
        env: &'env Env,
        data: Unknown,
      ) -> Result<PromiseRaw<'env, ()>> {
        load_buffer_from_js(env, &self.inner, &self.load_claim, data)
      }

      /// Get all tracks
      #[napi(getter)]
      pub fn tracks(&self) -> Result<Vec<DemuxerTrackInfo>> {
        Ok(lock_inner(&self.inner)?.get_tracks())
      }

      /// Get container duration in microseconds
      #[napi(getter)]
      pub fn duration(&self) -> Result<Option<i64>> {
        Ok(lock_inner(&self.inner)?.get_duration())
      }

      /// Get video decoder configuration for the selected video track
      #[napi(getter)]
      pub fn video_decoder_config(&self) -> Result<Option<DemuxerVideoDecoderConfig>> {
        Ok(lock_inner(&self.inner)?.get_video_decoder_config())
      }

      /// Get audio decoder configuration for the selected audio track
      #[napi(getter)]
      pub fn audio_decoder_config(&self) -> Result<Option<DemuxerAudioDecoderConfig>> {
        Ok(lock_inner(&self.inner)?.get_audio_decoder_config())
      }

      /// Select a video track by index
      #[napi]
      pub fn select_video_track(&self, track_index: i32) -> Result<()> {
        lock_inner(&self.inner)?.select_video_track(track_index)
      }

      /// Select an audio track by index
      #[napi]
      pub fn select_audio_track(&self, track_index: i32) -> Result<()> {
        lock_inner(&self.inner)?.select_audio_track(track_index)
      }

      /// Start demuxing packets
      ///
      /// If count is specified, reads up to that many packets.
      /// Otherwise, reads all packets until end of stream.
      #[napi]
      pub fn demux(&self, count: Option<u32>) -> Result<()> {
        lock_inner(&self.inner)?.begin_callback_demux()?;
        let inner = self.inner.clone();
        std::thread::spawn(move || {
          // The error callback has already been told of any failure
          let _ = demux_with_callbacks(&inner, count.unwrap_or(u32::MAX));
        });
        Ok(())
      }

      /// Demux packets asynchronously (awaitable version of demux)
      ///
      /// If count is specified, reads up to that many packets.
      /// Otherwise, reads all packets until end of stream.
      /// Returns a Promise that resolves when demuxing is complete.
      ///
      /// This method is useful when you want to wait for demuxing to finish
      /// before proceeding with other operations.
      ///
      /// Note: For streaming use cases, prefer the async iterator pattern:
      /// `for await (const chunk of demuxer) { ... }`
      #[napi]
      pub async fn demux_async(&self, count: Option<u32>) -> Result<()> {
        lock_inner(&self.inner)?.begin_callback_demux()?;
        let inner = self.inner.clone();
        run_blocking(move || demux_with_callbacks(&inner, count.unwrap_or(u32::MAX))).await
      }

      /// Seek to a timestamp in microseconds
      #[napi]
      pub fn seek(&self, timestamp_us: i64) -> Result<()> {
        lock_inner(&self.inner)?.seek(timestamp_us)
      }

      /// Close the demuxer and release resources
      #[napi]
      pub fn close(&self) -> Result<()> {
        lock_inner(&self.inner)?.close();
        Ok(())
      }

      /// Get the current state of the demuxer
      #[napi(getter)]
      pub fn state(&self) -> Result<String> {
        Ok(lock_inner(&self.inner)?.state_string().to_string())
      }
    }
  };
}

pub(crate) use demuxer_members;

// ============================================================================
// Helper Functions
// ============================================================================

/// `load(path)` for every demuxer.
pub fn load_file_from_js<'env, F: DemuxerFormat>(
  env: &'env Env,
  inner: &Arc<Mutex<DemuxerInner<F>>>,
  claim: &LoadClaim,
  path: String,
) -> Result<PromiseRaw<'env, ()>> {
  if !claim.try_claim() {
    return env.spawn_future(async move { Err::<(), _>(already_loaded_error()) });
  }
  spawn_load(env, inner, claim, move |demuxer| demuxer.load_file(&path))
}

/// `loadBuffer(data)` for every demuxer.
///
/// `data` must be a `Uint8Array`. Its bytes are copied on the JS thread,
/// because JS can detach or resize the buffer while the demuxer still reads
/// it. A call that will be rejected (another load still running, a source
/// already loaded, or the demuxer closed) is rejected before that copy, so it
/// does not first copy the whole input.
pub fn load_buffer_from_js<'env, F: DemuxerFormat>(
  env: &'env Env,
  inner: &Arc<Mutex<DemuxerInner<F>>>,
  claim: &LoadClaim,
  data: Unknown,
) -> Result<PromiseRaw<'env, ()>> {
  // Throws for a value that is not a Uint8Array, as before.
  // SAFETY: `data` is an argument of the current native call.
  let source = unsafe { buffer_source::inspect_uint8_array(env.raw(), data.raw())? };
  if !claim.try_claim() {
    return env.spawn_future(async move { Err::<(), _>(already_loaded_error()) });
  }
  // No demuxer mutex is held during the copy. A pre-import wrapper can close
  // the demuxer reentrantly, so release a failed copy's claim only if the state
  // is still unloaded. A successful copy is checked again by the blocking load.
  let bytes = match source.to_vec() {
    Ok(bytes) => bytes,
    Err(error) => {
      if inner
        .lock()
        .map(|guard| guard.state == DemuxerState::Unloaded)
        .unwrap_or(false)
      {
        claim.set(false);
      }
      return Err(error);
    }
  };
  spawn_load(env, inner, claim, move |demuxer| demuxer.load_buffer(bytes))
}

/// Run a claimed load on a blocking thread. When it fails and the demuxer is
/// still unloaded, give the claim back, so a later load may try again.
fn spawn_load<'env, F: DemuxerFormat>(
  env: &'env Env,
  inner: &Arc<Mutex<DemuxerInner<F>>>,
  claim: &LoadClaim,
  load: impl FnOnce(&mut DemuxerInner<F>) -> Result<()> + Send + 'static,
) -> Result<PromiseRaw<'env, ()>> {
  let inner = inner.clone();
  let claim = claim.clone();
  env.spawn_future(async move {
    run_blocking(move || {
      let mut guard = lock_inner(&inner)?;
      let result = load(&mut guard);
      if guard.state == DemuxerState::Unloaded {
        claim.set(false);
      }
      result
    })
    .await
  })
}

/// Read and dispatch packets without holding the demuxer mutex while a
/// JavaScript callback is queued. Callback queues are bounded, so a slow
/// consumer applies backpressure without making getters, seek(), or close()
/// wait behind the entire media stream.
pub fn demux_with_callbacks<F: DemuxerFormat>(
  inner: &Arc<Mutex<DemuxerInner<F>>>,
  max_packets: u32,
) -> Result<()> {
  let result = catch_unwind(AssertUnwindSafe(|| {
    demux_with_callbacks_inner(inner, max_packets)
  }));

  // Always release the session, including lock/callback errors and panics. A
  // panic while the mutex was held poisons it; recover the state and clear the
  // poison so the demuxer is not permanently bricked by one worker failure.
  match inner.lock() {
    Ok(mut guard) => guard.finish_callback_demux(),
    Err(poisoned) => {
      poisoned.into_inner().finish_callback_demux();
      inner.clear_poison();
    }
  }

  match result {
    Ok(result) => result,
    Err(payload) => {
      let message = format!(
        "Demux worker panicked: {}",
        panic_payload_message(payload.as_ref())
      );
      let error_callback = inner.lock().ok().and_then(|guard| {
        (guard.state != DemuxerState::Closed).then(|| guard.error_callback.clone())
      });
      if let Some(callback) = error_callback {
        let _ = callback.call(
          Error::new(Status::GenericFailure, message.clone()),
          ThreadsafeFunctionCallMode::Blocking,
        );
      }
      Err(Error::new(Status::GenericFailure, message))
    }
  }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
  if let Some(message) = payload.downcast_ref::<&str>() {
    (*message).to_string()
  } else if let Some(message) = payload.downcast_ref::<String>() {
    message.clone()
  } else {
    "unknown panic payload".to_string()
  }
}

fn demux_with_callbacks_inner<F: DemuxerFormat>(
  inner: &Arc<Mutex<DemuxerInner<F>>>,
  max_packets: u32,
) -> Result<()> {
  for _ in 0..max_packets {
    let (next, video_callback, audio_callback, error_callback) = {
      let mut guard = lock_inner(inner)?;
      let next = guard.read_next_chunk();
      (
        next,
        guard.video_callback.clone(),
        guard.audio_callback.clone(),
        guard.error_callback.clone(),
      )
    };

    match next {
      Ok(Some(chunk)) => {
        let (kind, result) = match chunk {
          DemuxerChunk::Video(chunk) => (
            "Video",
            video_callback.map(|callback| block_on(callback.call_async(chunk))),
          ),
          DemuxerChunk::Audio(chunk) => (
            "Audio",
            audio_callback.map(|callback| block_on(callback.call_async(chunk))),
          ),
        };
        if let Some(Err(error)) = result {
          let message = format!("{kind} output callback failed: {error}");
          let error = Error::new(Status::GenericFailure, message.clone());
          let _ = block_on(error_callback.call_async(error));
          return Err(Error::new(Status::GenericFailure, message));
        }
      }
      Ok(None) => break,
      Err(error) => {
        // close() is an intentional cancellation, not a demux failure. Avoid
        // surfacing the next read's state check through the error callback.
        let closed = inner
          .lock()
          .map(|guard| guard.state == DemuxerState::Closed)
          .unwrap_or(false);
        if closed {
          break;
        }

        let message = error.reason.clone();
        let _ = block_on(error_callback.call_async(error));
        return Err(Error::new(Status::GenericFailure, message));
      }
    }
  }

  Ok(())
}

/// What JavaScript sees of a stream.
fn track_info(stream: &StreamInfo) -> DemuxerTrackInfo {
  let track_type = match stream.media_type {
    MediaType::Video => "video",
    MediaType::Audio => "audio",
    MediaType::Subtitle => "subtitle",
    MediaType::Data => "data",
  };
  DemuxerTrackInfo {
    index: stream.index,
    track_type: track_type.to_string(),
    codec: codec_string(stream),
    duration: stream
      .duration
      .map(|duration| to_microseconds(duration, stream.time_base)),
    coded_width: stream.width,
    coded_height: stream.height,
    sample_rate: stream.sample_rate,
    number_of_channels: stream.channels,
  }
}

fn video_chunk(packet: Packet, time_base: (i32, i32)) -> EncodedVideoChunk {
  let chunk_type = if packet.is_key() {
    EncodedVideoChunkType::Key
  } else {
    EncodedVideoChunkType::Delta
  };
  let dts = packet.dts();
  let dts_us = (dts != AV_NOPTS_VALUE).then(|| to_microseconds(dts, time_base));
  let timestamp = packet_timestamp(&packet, time_base);
  let duration = packet_duration(&packet, time_base);
  EncodedVideoChunk::from_demux_packet(packet, chunk_type, timestamp, dts_us, duration)
}

fn audio_chunk(packet: Packet, time_base: (i32, i32)) -> Result<EncodedAudioChunk> {
  EncodedAudioChunk::new(EncodedAudioChunkInit {
    chunk_type: EncodedAudioChunkType::Key,
    timestamp: packet_timestamp(&packet, time_base),
    duration: packet_duration(&packet, time_base),
    data: Either::B(packet),
  })
}

fn saturate(value: i128) -> i64 {
  value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Convert `value` from a stream's time base to microseconds.
///
/// A file can hold any 64-bit time, so the result saturates.
fn to_microseconds(value: i64, time_base: (i32, i32)) -> i64 {
  match time_base {
    (num, den @ 1..) => saturate(i128::from(value) * 1_000_000 * i128::from(num) / i128::from(den)),
    _ => value,
  }
}

/// The presentation time of a packet in microseconds. FFmpeg may know only the
/// decode time, or (in a broken file) neither, which becomes 0.
fn packet_timestamp(packet: &Packet, time_base: (i32, i32)) -> i64 {
  let known = [packet.pts(), packet.dts()]
    .into_iter()
    .find(|&timestamp| timestamp != AV_NOPTS_VALUE);
  to_microseconds(known.unwrap_or(0), time_base)
}

fn packet_duration(packet: &Packet, time_base: (i32, i32)) -> Option<i64> {
  (packet.duration() > 0).then(|| to_microseconds(packet.duration(), time_base))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn timestamps_convert_to_microseconds() {
    assert_eq!(to_microseconds(90, (1, 30)), 3_000_000);
    assert_eq!(to_microseconds(1_000_000, (1, 1_000_000)), 1_000_000);
    // no usable time base
    assert_eq!(to_microseconds(1000, (1, 0)), 1000);
    // the product leaves 64 bits, the result does not
    assert_eq!(
      to_microseconds(1 << 60, (1, 1_000_000_000)),
      ((1i128 << 60) / 1000) as i64
    );
    assert_eq!(to_microseconds(i64::MAX, (1, 1)), i64::MAX);
    assert_eq!(to_microseconds(i64::MIN + 1, (i32::MAX, 1)), i64::MIN);
  }

  #[test]
  fn packet_timestamp_prefers_pts() {
    let mut packet = Packet::new().unwrap();
    assert_eq!(packet_timestamp(&packet, (1, 30)), 0);
    packet.set_dts(60);
    assert_eq!(packet_timestamp(&packet, (1, 30)), 2_000_000);
    packet.set_pts(90);
    assert_eq!(packet_timestamp(&packet, (1, 30)), 3_000_000);
  }

  #[test]
  fn demuxer_state_strings() {
    assert_eq!(DemuxerState::Unloaded.as_str(), "unloaded");
    assert_eq!(DemuxerState::Ready.as_str(), "ready");
    assert_eq!(DemuxerState::Demuxing.as_str(), "demuxing");
    assert_eq!(DemuxerState::EndOfStream.as_str(), "ended");
    assert_eq!(DemuxerState::Closed.as_str(), "closed");
  }
}
