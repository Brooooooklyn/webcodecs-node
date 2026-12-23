//! Demuxer Base - Shared types and traits for container demuxers
//!
//! Mp4Demuxer, WebMDemuxer and MkvDemuxer are the same class for different
//! containers. `demuxer_members!` gives each of them its members, over the shared
//! `DemuxerInner`.

use crate::codec::demuxer::{DemuxerContext, InputContainer, MediaType, StreamInfo};
use crate::codec::io_buffer::{BufferInput, Cancellable, FileInput, InputStream};
use crate::codec::{CodecError, EncodedData, Packet};
use crate::ffi::avutil::av_rescale_q;
use crate::ffi::{AV_NOPTS_VALUE, AVRational};
use crate::webcodecs::bitstream::change::LaterDescription;
use crate::webcodecs::buffer_source;
use crate::webcodecs::container_codec::{codec_string, description};
use crate::webcodecs::encoded_audio_chunk::{
  EncodedAudioChunk, EncodedAudioChunkInner, EncodedAudioChunkType,
};
use crate::webcodecs::encoded_video_chunk::{
  EncodedVideoChunk, EncodedVideoChunkInner, EncodedVideoChunkType,
};
use crate::webcodecs::error::{throw_as_native_error, type_error};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use crate::webcodecs::webidl::{Dictionary, FromDictionary, dictionary_arguments, nullable};
use futures::FutureExt;
use futures::executor::block_on;
use futures::future::{self, BoxFuture, select};
use futures::stream::{FuturesUnordered, StreamExt};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, UnknownReturnValue};
use napi_derive::napi;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::HashMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

// ============================================================================
// Callback Type Aliases
// ============================================================================

/// A callback that the demuxer calls from its own thread. Chunks wait in a queue of this size.
type Callback<T, Return> = Arc<ThreadsafeFunction<T, Return, T, Status, false, true, 64>>;

/// The most output callbacks that may be at work at once
const MAX_PENDING_OUTPUTS: usize = 64;

/// What an output callback returned: a promise, when it is not done yet
struct OutputResult(Option<Promise<UnknownReturnValue>>);

impl FromNapiValue for OutputResult {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let mut is_promise = false;
    check_status!(unsafe { napi::sys::napi_is_promise(env, value, &mut is_promise) })?;
    let promise = is_promise.then(|| unsafe { Promise::from_napi_value(env, value) });
    promise.transpose().map(Self)
  }
}

// ============================================================================
// Shared State Types
// ============================================================================

/// Demuxer state machine
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DemuxerState {
  /// Initial state - not yet loaded
  Unloaded,
  /// File/buffer loaded, ready to demux
  Ready,
  /// Currently demuxing
  Demuxing,
  /// All packets read
  EndOfStream,
  /// FFmpeg could not read on, for this reason. It is not asked again.
  Failed(String),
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
      DemuxerState::Failed(_) => "failed",
      DemuxerState::Closed => "closed",
    }
  }
}

fn already_loaded_error() -> Error {
  failed("Demuxer already loaded. Call close() first.")
}

fn closed_error() -> Error {
  failed("Demuxer is closed")
}

fn closed_while_loading_error() -> Error {
  failed("Demuxer was closed before it finished loading")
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
// Constructor options
// ============================================================================

/// The dictionary that every demuxer constructor takes.
#[derive(Clone)]
pub struct DemuxerInit {
  video_output: Option<Callback<EncodedVideoChunk, OutputResult>>,
  audio_output: Option<Callback<EncodedAudioChunk, OutputResult>>,
  error: Callback<Error, UnknownReturnValue>,
}

/// A thread-safe handle to a callback. It does not keep the process alive.
fn thread_safe<T, Return>(callback: Unknown) -> Result<Callback<T, Return>>
where
  T: ToNapiValue + JsValuesTupleIntoVec + 'static,
  Return: FromNapiValue + 'static,
{
  if callback.get_type()? != ValueType::Function {
    return Err(type_error("The provided value is not a function."));
  }
  unsafe { callback.cast::<Function<T, Return>>() }?
    .build_threadsafe_function()
    .callee_handled::<false>()
    .weak::<true>()
    .max_queue_size::<64>()
    .build()
    .map(Arc::new)
}

impl FromDictionary<'_> for DemuxerInit {
  const NAME: &'static str = "DemuxerInit";

  fn read(init: &Dictionary) -> Result<Self> {
    // Chunks without a callback are dropped
    let audio_output = init.get("audioOutput", nullable(thread_safe))?;
    let error = init.require("error", thread_safe)?;
    let video_output = init.get("videoOutput", nullable(thread_safe))?;
    Ok(Self {
      video_output: video_output.flatten(),
      audio_output: audio_output.flatten(),
      error,
    })
  }
}

dictionary_arguments!(DemuxerInit);

// ============================================================================
// DemuxerInner - Shared demuxer implementation
// ============================================================================

/// A demuxer, shared by its class and the threads that read for it
///
/// Reading may take as long as the input likes. So `source` is locked meanwhile, and what
/// JavaScript asks for is in `status`, which is only ever locked for a moment. No lock is held
/// while a callback runs. When both are locked, `source` comes first.
pub struct DemuxerInner {
  /// What the class reads. Any other input is an error.
  container: InputContainer,
  status: Mutex<DemuxerStatus>,
  /// `None` before a load, and once closed
  source: Mutex<Option<Source>>,
  /// Turns true with close(), for reads that are under way
  closed: watch::Sender<bool>,
  /// Ends with the last read that the async iterator was asked for
  last_read: Mutex<Option<oneshot::Receiver<()>>>,
}

struct DemuxerStatus {
  state: DemuxerState,
  /// Whether a load runs
  loading: bool,
  streams: Vec<StreamInfo>,
  /// Microseconds
  duration: Option<i64>,
  selected_video_track: Option<i32>,
  selected_audio_track: Option<i32>,
  /// None once closed. A callback often refers to its demuxer, and neither is
  /// collected for as long as the callback is held here.
  callbacks: Option<DemuxerInit>,
  /// Whether a demux()/demuxAsync() session owns the packet stream. Its
  /// callbacks run after the packet was read, so two sessions could deliver
  /// their chunks in the wrong order.
  callback_demux_active: bool,
}

impl DemuxerStatus {
  /// Why FFmpeg cannot be asked for anything in this state.
  fn check_loaded(&self) -> Result<()> {
    match &self.state {
      DemuxerState::Unloaded => Err(failed("Demuxer is not ready. Call load() first.")),
      DemuxerState::Failed(reason) => Err(failed(reason)),
      DemuxerState::Closed => Err(closed_error()),
      _ => Ok(()),
    }
  }

  /// Why no packet can be read in this state.
  fn check_readable(&self) -> Result<()> {
    self.check_loaded()?;
    if self.state == DemuxerState::EndOfStream {
      return Err(failed(
        "Demuxer is at the end of the stream. Call seek() to read again.",
      ));
    }
    Ok(())
  }

  /// FFmpeg failed, which may have left anything in its context. Remember why.
  fn fail(&mut self, reason: String) -> Error {
    if self.state != DemuxerState::Closed {
      self.state = DemuxerState::Failed(reason.clone());
    }
    failed(reason)
  }

  fn stream(&self, index: Option<i32>) -> Option<&StreamInfo> {
    self.streams.iter().find(|s| Some(s.index) == index)
  }
}

/// What a loaded demuxer reads
struct Source {
  demuxer: DemuxerContext,
  /// The last descriptions that packets brought, by stream. A stream without one has
  /// had only the description of its decoder config. An error says why its packets do not fit that.
  new_descriptions: HashMap<i32, std::result::Result<LaterDescription, String>>,
}

impl Source {
  /// Read the next chunk of a selected track, or `None` at the end.
  fn next_chunk(&mut self, status: &Mutex<DemuxerStatus>) -> Result<Option<DemuxerChunk>> {
    loop {
      let packet = self.demuxer.read_packet();
      let packet = packet.map_err(|e| status.lock().fail(format!("Demuxer error: {e}")))?;
      let Some((mut packet, stream_index)) = packet else {
        return Ok(None);
      };
      // A stream that appeared after the header, and that no track stands for
      let Some(stream) = self.demuxer.get_stream(stream_index) else {
        continue;
      };
      if let Some(current) = packet.new_extradata()
        && let Some(first) = description(stream)
      {
        let change = LaterDescription::new(stream.codec_id, &first, current);
        self.new_descriptions.insert(stream_index, change);
      }
      let (video, audio) = {
        let status = status.lock();
        (status.selected_video_track, status.selected_audio_track)
      };
      if Some(stream_index) == video {
        if let Some(change) = self.new_descriptions.get(&stream_index) {
          let change = change.as_ref().map_err(failed)?;
          fit_decoder_config(&mut packet, change)?;
        }
        return Ok(Some(DemuxerChunk::Video(video_chunk(
          packet,
          stream.time_base,
        ))));
      }
      if Some(stream_index) == audio {
        return Ok(Some(DemuxerChunk::Audio(audio_chunk(packet, stream))));
      }
    }
  }

  /// Seek to the last key frame before `timestamp`, in microseconds.
  fn seek(
    &mut self,
    video_track: Option<i32>,
    timestamp: i64,
  ) -> std::result::Result<(), CodecError> {
    let stream_index = video_track.unwrap_or(-1);
    // FFmpeg takes a time in the stream's time base, or in microseconds when no
    // stream is named
    let time_base = self.demuxer.get_stream(stream_index).map(|s| s.time_base);
    let timestamp = match time_base {
      Some((num @ 1.., den @ 1..)) => {
        saturate(i128::from(timestamp) * i128::from(den) / (1_000_000 * i128::from(num)))
      }
      _ => timestamp,
    };
    self.demuxer.seek(stream_index, timestamp, true)
  }
}

impl DemuxerInner {
  pub fn new(container: InputContainer, init: DemuxerInit) -> Self {
    Self {
      container,
      status: Mutex::new(DemuxerStatus {
        state: DemuxerState::Unloaded,
        loading: false,
        streams: Vec::new(),
        duration: None,
        selected_video_track: None,
        selected_audio_track: None,
        callbacks: Some(init),
        callback_demux_active: false,
      }),
      source: Mutex::new(None),
      closed: watch::Sender::new(false),
      last_read: Mutex::new(None),
    }
  }

  /// Run `f` with the source, once no other thread reads it.
  fn with_source<T>(&self, f: impl FnOnce(&mut Option<Source>) -> T) -> T {
    let result = f(&mut self.source.lock());
    self.drop_unused_source();
    result
  }

  /// Release the input of a demuxer that is closed or broken. While another thread reads it, this
  /// is left to that thread, which gets here when it is done.
  fn drop_unused_source(&self) {
    let is_used = !matches!(
      self.status.lock().state,
      DemuxerState::Closed | DemuxerState::Failed(_)
    );
    if !is_used && let Some(mut source) = self.source.try_lock() {
      *source = None;
    }
  }

  /// Resolves once close() was called.
  fn closed(&self) -> impl Future<Output = ()> + Send + 'static {
    let mut closed = self.closed.subscribe();
    async move {
      let _ = closed.wait_for(|&closed| closed).await;
    }
  }

  /// Run `task` on a blocking thread. Returns `None` when the demuxer is closed before it is
  /// done: a read from a pipe can take forever.
  async fn run_until_closed<T: Send + 'static>(
    self: Arc<Self>,
    task: impl FnOnce(&Self) -> Result<T> + Send + 'static,
  ) -> Option<Result<T>> {
    let closed = pin!(self.closed());
    match select(pin!(run_blocking(move || task(&self))), closed).await {
      future::Either::Left((result, _)) => Some(result),
      future::Either::Right(_) => None,
    }
  }

  // ------------------------------------------------------------------------
  // Loading
  // ------------------------------------------------------------------------

  /// Reserve the demuxer for one load. A call that cannot succeed (another load
  /// runs, a source is loaded, or the demuxer is closed) is rejected before it
  /// copies its input.
  fn begin_load(&self) -> bool {
    let mut status = self.status.lock();
    status.state == DemuxerState::Unloaded && !std::mem::replace(&mut status.loading, true)
  }

  /// `load(path)`
  pub fn load_file<'env>(
    self: &Arc<Self>,
    env: &'env Env,
    path: String,
  ) -> Result<PromiseRaw<'env, ()>> {
    if !self.begin_load() {
      return env.spawn_future(async { Err::<(), _>(already_loaded_error()) });
    }
    self.spawn_load(env, "file", move || FileInput::open(&path))
  }

  /// `loadBuffer(data)`
  ///
  /// `data` must be a `Uint8Array`. Its bytes are copied on the JS thread,
  /// because JS can detach or resize the buffer while the demuxer still reads
  /// it.
  pub fn load_buffer<'env>(
    self: &Arc<Self>,
    env: &'env Env,
    data: Unknown,
  ) -> Result<PromiseRaw<'env, ()>> {
    // SAFETY: `data` is an argument of the current native call.
    let source = unsafe { buffer_source::inspect_uint8_array(env.raw(), data.raw()) };
    let source = source.map_err(|error| throw_as_native_error(env, type_error(&error.reason)))?;
    if !self.begin_load() {
      return env.spawn_future(async { Err::<(), _>(already_loaded_error()) });
    }
    match source.to_vec() {
      Ok(bytes) => self.spawn_load(env, "buffer", move || Ok(BufferInput::new(bytes))),
      Err(error) => {
        self.status.lock().loading = false;
        Err(error)
      }
    }
  }

  /// Open a source on a blocking thread. When that fails, a later load may try
  /// again.
  fn spawn_load<'env, I: InputStream + 'static>(
    self: &Arc<Self>,
    env: &'env Env,
    source: &'static str,
    open: impl FnOnce() -> io::Result<I> + Send + 'static,
  ) -> Result<PromiseRaw<'env, ()>> {
    let load = self.clone().run_until_closed(move |inner| {
      let closed = inner.closed.subscribe();
      let opened = open()
        .map_err(|e| CodecError::Container(e.to_string()))
        .and_then(|input| {
          let input = Cancellable::new(input, move || *closed.borrow());
          DemuxerContext::open(input, inner.container)
        })
        .map_err(|e| failed(format!("Failed to open {source}: {e}")));
      inner.finish_load(opened)
    });
    env.spawn_future(async {
      load
        .await
        .unwrap_or_else(|| Err(closed_while_loading_error()))
    })
  }

  /// Take the source that a load has opened.
  fn finish_load(&self, opened: Result<DemuxerContext>) -> Result<()> {
    self.with_source(|source| {
      let mut status = self.status.lock();
      status.loading = false;
      if status.state == DemuxerState::Closed {
        return Err(closed_while_loading_error());
      }
      let demuxer = opened?;
      // Cover art is a video stream to FFmpeg, but not something to play
      let first = |media_type| {
        let mut streams = demuxer.streams().iter();
        streams
          .find(|s| s.media_type == media_type && !s.attached_picture)
          .map(|s| s.index)
      };
      status.selected_video_track = first(MediaType::Video);
      status.selected_audio_track = first(MediaType::Audio);
      status.streams = demuxer.streams().to_vec();
      status.duration = demuxer.duration_us();
      status.state = DemuxerState::Ready;
      *source = Some(Source {
        demuxer,
        new_descriptions: HashMap::new(),
      });
      Ok(())
    })
  }

  // ------------------------------------------------------------------------
  // What JavaScript asks for
  // ------------------------------------------------------------------------

  /// Get all tracks
  pub fn tracks(&self) -> Vec<DemuxerTrackInfo> {
    self.status.lock().streams.iter().map(track_info).collect()
  }

  /// Get container duration in microseconds
  pub fn duration(&self) -> Option<i64> {
    self.status.lock().duration
  }

  /// Get video decoder configuration for the selected video track
  pub fn video_decoder_config(&self) -> Option<DemuxerVideoDecoderConfig> {
    let status = self.status.lock();
    let stream = status.stream(status.selected_video_track)?;
    Some(DemuxerVideoDecoderConfig {
      codec: codec_string(stream),
      coded_width: stream.width.unwrap_or(0),
      coded_height: stream.height.unwrap_or(0),
      description: description(stream).map(Uint8Array::new),
      color_space: stream.color.to_webcodecs(),
    })
  }

  /// Get audio decoder configuration for the selected audio track
  pub fn audio_decoder_config(&self) -> Option<DemuxerAudioDecoderConfig> {
    let status = self.status.lock();
    let stream = status.stream(status.selected_audio_track)?;
    Some(DemuxerAudioDecoderConfig {
      codec: codec_string(stream),
      sample_rate: stream.sample_rate.unwrap_or(0),
      number_of_channels: stream.channels.unwrap_or(0),
      description: description(stream).map(Uint8Array::new),
    })
  }

  /// Select the track of a type by index
  pub fn select_track(&self, index: u32, media_type: MediaType) -> Result<()> {
    let mut status = self.status.lock();
    let status = &mut *status;
    let (selected, name) = match media_type {
      MediaType::Audio => (&mut status.selected_audio_track, "an audio"),
      _ => (&mut status.selected_video_track, "a video"),
    };
    let mut streams = status.streams.iter();
    match streams.find(|stream| i64::from(stream.index) == i64::from(index)) {
      Some(stream) if stream.media_type == media_type => *selected = Some(stream.index),
      Some(_) => return Err(failed(format!("Track {index} is not {name} track"))),
      None => return Err(failed(format!("Track {index} not found"))),
    }
    Ok(())
  }

  /// Get current state as string
  pub fn state_string(&self) -> &'static str {
    self.status.lock().state.as_str()
  }

  /// Seek to a timestamp in microseconds, once the reads that the async iterator was asked for
  /// are done.
  pub fn seek(&self, timestamp: i64) -> Result<()> {
    if self.status.lock().callback_demux_active {
      return Err(failed(
        "Cannot seek while a callback demux operation is in progress",
      ));
    }
    let last_read = self.last_read.lock().take();
    if let Some(last_read) = last_read {
      let _ = block_on(last_read);
    }
    self.with_source(|source| {
      let video_track = {
        let status = self.status.lock();
        status.check_loaded()?;
        status.selected_video_track
      };
      let sought = match source {
        Some(source) => source.seek(video_track, timestamp),
        None => return Err(closed_error()),
      };
      let mut status = self.status.lock();
      sought.map_err(|error| {
        let reason = format!("Seek failed: {error}");
        match error {
          // Nothing broke, there is only nothing to seek to
          CodecError::Container(_) => failed(reason),
          _ => status.fail(reason),
        }
      })?;
      if status.state == DemuxerState::EndOfStream {
        status.state = DemuxerState::Ready;
      }
      Ok(())
    })
  }

  /// Close the demuxer and release resources. Does not wait for a read.
  pub fn close(&self) {
    {
      let mut status = self.status.lock();
      status.state = DemuxerState::Closed;
      status.callbacks = None;
      status.streams.clear();
      status.duration = None;
      status.selected_video_track = None;
      status.selected_audio_track = None;
    }
    self.closed.send_replace(true);
    self.drop_unused_source();
  }

  // ------------------------------------------------------------------------
  // Reading
  // ------------------------------------------------------------------------

  /// Read the next chunk of the selected tracks, or `None` at the end. Blocks.
  fn read_chunk(&self) -> Result<Option<DemuxerChunk>> {
    self.with_source(|source| {
      {
        let mut status = self.status.lock();
        if status.state == DemuxerState::EndOfStream {
          return Ok(None);
        }
        status.check_readable()?;
        status.state = DemuxerState::Demuxing;
      }
      let result = match source {
        Some(source) => source.next_chunk(&self.status),
        None => Ok(None),
      };
      let mut status = self.status.lock();
      match (&result, &status.state) {
        // The read gave up for that reason
        (Err(_), DemuxerState::Closed) => status.check_readable()?,
        (Ok(None), DemuxerState::Demuxing) => status.state = DemuxerState::EndOfStream,
        _ => {}
      }
      result
    })
  }

  /// Read a chunk for the async iterator. Calls get their chunks in the order in
  /// which they are made, though each one reads on some other thread.
  pub fn next_chunk(
    self: &Arc<Self>,
  ) -> impl Future<Output = Result<Option<DemuxerChunk>>> + Send + 'static {
    let (done, read) = oneshot::channel::<()>();
    let last_read = self.last_read.lock().replace(read);
    let inner = self.clone();
    let (send, chunk) = oneshot::channel();
    // Start before napi-rs makes the promise: JS can run there, and its seek() waits for this read.
    spawn(async move {
      if let Some(last_read) = last_read {
        // Nothing is ever sent: it is over when the other end is dropped
        let _ = last_read.await;
      }
      let chunk = inner.run_until_closed(|inner| inner.read_chunk()).await;
      drop(done);
      let _ = send.send(chunk);
    });
    // No chunk after close(), nor when the runtime ends with the env
    async move {
      chunk
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| Err(closed_error()))
    }
  }

  /// `demux()` and `demuxAsync()`: read up to `max_packets` chunks and pass them
  /// to the callbacks.
  pub fn demux(
    self: &Arc<Self>,
    max_packets: Option<u32>,
  ) -> Result<impl Future<Output = Result<()>> + Send + 'static> {
    {
      let mut status = self.status.lock();
      if status.callback_demux_active {
        return Err(failed("A demux operation is already in progress"));
      }
      // An async iterator leaves the state at Demuxing between its reads
      status.check_readable()?;
      status.callback_demux_active = true;
    }
    let session = self
      .clone()
      .run_until_closed(move |inner| inner.demux_with_callbacks(max_packets.unwrap_or(u32::MAX)));
    // Ending it with close() is not a failure
    Ok(async { session.await.unwrap_or(Ok(())) })
  }

  fn demux_with_callbacks(&self, max_packets: u32) -> Result<()> {
    let mut outputs = PendingOutputs::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
      self.deliver_chunks(max_packets, &mut outputs)
    }))
    .unwrap_or_else(|payload| {
      let reason = panic_payload_message(payload.as_ref());
      Err(failed(format!("Demux worker panicked: {reason}")))
    });

    let callbacks = {
      let mut status = self.status.lock();
      status.callback_demux_active = false;
      // A limited batch can be followed by another one
      if status.state == DemuxerState::Demuxing {
        status.state = DemuxerState::Ready;
      }
      status.callbacks.clone()
    };
    self.drop_unused_source();

    let Some(callbacks) = callbacks else {
      // close() ended the session, which is not a failure to report
      return Ok(());
    };
    if let Err(error) = &result {
      block_on(report(&callbacks, error));
    }
    if !outputs.is_empty() {
      // Demuxing is over, but not what the callbacks do with the last chunks
      spawn(async move {
        while let Some(output) = outputs.next().await {
          if let Err(error) = output {
            report(&callbacks, &error).await;
          }
        }
      });
    }
    result
  }

  /// Read and pass on chunks one by one. JavaScript takes each before the next is
  /// read.
  fn deliver_chunks(&self, max_packets: u32, outputs: &mut PendingOutputs) -> Result<()> {
    for _ in 0..max_packets {
      let next = self.read_chunk();
      let Some(callbacks) = self.status.lock().callbacks.clone() else {
        break;
      };
      let result = match next? {
        Some(DemuxerChunk::Video(chunk)) => deliver("Video", callbacks.video_output, chunk),
        Some(DemuxerChunk::Audio(chunk)) => deliver("Audio", callbacks.audio_output, chunk),
        None => break,
      };
      outputs.extend(result?);
      self.settle(outputs)?;
    }
    Ok(())
  }

  /// See how the promises of the output callbacks turned out. When many are not
  /// settled yet, wait: the chunks would pile up in memory.
  fn settle(&self, outputs: &mut PendingOutputs) -> Result<()> {
    loop {
      let output = if outputs.len() < MAX_PENDING_OUTPUTS {
        outputs.next().now_or_never().flatten()
      } else {
        match block_on(select(outputs.next(), pin!(self.closed()))) {
          future::Either::Left((output, _)) => output,
          future::Either::Right(_) => None,
        }
      };
      match output {
        Some(output) => output?,
        None => return Ok(()),
      };
    }
  }
}

/// What the output callbacks still work on
type PendingOutputs = FuturesUnordered<BoxFuture<'static, Result<()>>>;

fn failed(message: impl Into<String>) -> Error {
  Error::new(Status::GenericFailure, message.into())
}

/// Call an output callback and wait until it returns. Returns what it still works on, if anything.
fn deliver<T>(
  kind: &'static str,
  callback: Option<Callback<T, OutputResult>>,
  chunk: T,
) -> Result<Option<BoxFuture<'static, Result<()>>>>
where
  T: ToNapiValue + JsValuesTupleIntoVec + 'static,
{
  let Some(callback) = callback else {
    return Ok(None);
  };
  let output_error = move |reason: &str| failed(format!("{kind} output callback failed: {reason}"));
  match block_on(callback.call_async(chunk)) {
    Ok(OutputResult(promise)) => Ok(promise.map(|promise| {
      let settled = promise.map(move |result| match result {
        Ok(_) => Ok(()),
        Err(error) => Err(output_error(&error.reason)),
      });
      settled.boxed()
    })),
    // napi reports an exception, which Node.js has already handed to
    // 'uncaughtException', only as a call that never returned
    Err(error) if error.status == Status::GenericFailure => {
      Err(output_error("it threw an exception"))
    }
    Err(error) => Err(output_error(&error.to_string())),
  }
}

/// Tell the error callback.
async fn report(callbacks: &DemuxerInit, error: &Error) {
  let call = callbacks.error.call_async(failed(error.reason.clone()));
  if let Err(error) = call.await {
    tracing::warn!(target: "webcodecs", "The error callback of a demuxer failed: {error}");
  }
}

// ============================================================================
// The JavaScript classes
// ============================================================================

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
  ($class:ident, $init:ident, $container:expr) => {
    pub type $init = DemuxerInit;

    impl AsyncGenerator for $class {
      type Yield = DemuxerChunk;
      type Next = ();
      type Return = ();

      fn next(
        &mut self,
        _value: Option<Self::Next>,
      ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
        self.inner.next_chunk()
      }
    }

    #[napi]
    impl $class {
      /// Create a demuxer. It reads nothing before `load()` or `loadBuffer()`.
      #[napi(catch_unwind, constructor)]
      pub fn new(env: Env, this: This, init: $init) -> Result<Self> {
        $crate::webcodecs::webidl::check_new::<Self>(&env, &this)?;
        Ok(Self {
          inner: Arc::new(DemuxerInner::new($container, init)),
        })
      }

      /// Load a file
      ///
      /// `path` is always the name of a local file. It is never read as a URL.
      #[napi(
        catch_unwind,
        ts_args_type = "path: string",
        ts_return_type = "Promise<void>"
      )]
      pub fn load<'env>(
        &self,
        env: &'env Env,
        path: webidl::StrictString,
      ) -> Result<PromiseRaw<'env, ()>> {
        self.inner.load_file(env, path.0)
      }

      /// Load a file that is already in memory
      ///
      /// The bytes are copied when this is called, so the caller may reuse,
      /// detach or resize the buffer afterwards.
      #[napi(
        catch_unwind,
        ts_args_type = "data: Uint8Array",
        ts_return_type = "Promise<void>"
      )]
      pub fn load_buffer<'env>(
        &self,
        env: &'env Env,
        data: Unknown,
      ) -> Result<PromiseRaw<'env, ()>> {
        self.inner.load_buffer(env, data)
      }

      /// Get all tracks
      #[napi(catch_unwind, getter)]
      pub fn tracks(&self) -> Result<Vec<DemuxerTrackInfo>> {
        Ok(self.inner.tracks())
      }

      /// Get container duration in microseconds
      #[napi(catch_unwind, getter)]
      pub fn duration(&self) -> Result<Option<i64>> {
        Ok(self.inner.duration())
      }

      /// Get video decoder configuration for the selected video track
      #[napi(catch_unwind, getter)]
      pub fn video_decoder_config(&self) -> Result<Option<DemuxerVideoDecoderConfig>> {
        Ok(self.inner.video_decoder_config())
      }

      /// Get audio decoder configuration for the selected audio track
      #[napi(catch_unwind, getter)]
      pub fn audio_decoder_config(&self) -> Result<Option<DemuxerAudioDecoderConfig>> {
        Ok(self.inner.audio_decoder_config())
      }

      /// Select a video track by index
      #[napi(catch_unwind, ts_args_type = "trackIndex: number")]
      pub fn select_video_track(&self, track_index: webidl::UnsignedLong) -> Result<()> {
        self.inner.select_track(track_index.0, MediaType::Video)
      }

      /// Select an audio track by index
      #[napi(catch_unwind, ts_args_type = "trackIndex: number")]
      pub fn select_audio_track(&self, track_index: webidl::UnsignedLong) -> Result<()> {
        self.inner.select_track(track_index.0, MediaType::Audio)
      }

      /// Start demuxing packets
      ///
      /// If count is specified, reads up to that many packets.
      /// Otherwise, reads all packets until end of stream.
      ///
      /// Each chunk is read after the output callback has returned for the one
      /// before. A callback that needs longer can return a promise: when 64 of
      /// them are pending, no more chunks are read until one is settled. A
      /// promise that is rejected ends demuxing with an error, like an exception.
      #[napi(catch_unwind, ts_args_type = "count?: number | undefined | null")]
      pub fn demux(&self, env: &Env, count: Option<webidl::UnsignedLong>) -> Result<()> {
        let session = self.inner.demux(count.map(|count| count.0))?;
        // The promise that nobody gets keeps the process alive until the end
        env.spawn_future(async move {
          // The error callback has already been told of any failure
          let _ = session.await;
          Ok(())
        })?;
        Ok(())
      }

      /// Demux packets asynchronously (awaitable version of demux)
      ///
      /// If count is specified, reads up to that many packets.
      /// Otherwise, reads all packets until end of stream.
      /// Returns a Promise that resolves when all chunks were passed to the
      /// output callbacks. It does not wait for promises that these returned.
      ///
      /// This method is useful when you want to wait for demuxing to finish
      /// before proceeding with other operations.
      ///
      /// Note: For streaming use cases, prefer the async iterator pattern:
      /// `for await (const chunk of demuxer) { ... }`
      #[napi(
        catch_unwind,
        ts_args_type = "count?: number | undefined | null",
        ts_return_type = "Promise<void>"
      )]
      pub fn demux_async<'env>(
        &self,
        env: &'env Env,
        count: Option<webidl::UnsignedLong>,
      ) -> Result<PromiseRaw<'env, ()>> {
        let session = self.inner.demux(count.map(|count| count.0));
        env.spawn_future(async move { session?.await })
      }

      /// Seek to a timestamp in microseconds
      #[napi(catch_unwind, ts_args_type = "timestampUs: number")]
      pub fn seek(&self, timestamp_us: webidl::LongLong) -> Result<()> {
        self.inner.seek(timestamp_us.0)
      }

      /// Close the demuxer and release resources
      #[napi(catch_unwind)]
      pub fn close(&self) -> Result<()> {
        self.inner.close();
        Ok(())
      }

      /// The state: `"unloaded"`, `"ready"`, `"demuxing"`, `"ended"`, `"failed"` or `"closed"`
      ///
      /// After an error of FFmpeg it is `"failed"`: `demux()`, `demuxAsync()`, `seek()` and the
      /// async iterator report that error again, and only `close()` is of use.
      #[napi(catch_unwind, getter)]
      pub fn state(&self) -> Result<String> {
        Ok(self.inner.state_string().to_string())
      }
    }
  };
}

pub(crate) use demuxer_members;

// ============================================================================
// Helper Functions
// ============================================================================

pub(crate) fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
  if let Some(message) = payload.downcast_ref::<&str>() {
    (*message).to_string()
  } else if let Some(message) = payload.downcast_ref::<String>() {
    message.clone()
  } else {
    "unknown panic payload".to_string()
  }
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

/// Make a packet of a stream whose description changed fit the decoder config,
/// which has the first one. Every key chunk brings the parameter sets, since a
/// decoder may start at any of them, and also those with the first description,
/// since a seek goes back to them.
fn fit_decoder_config(packet: &mut Packet, change: &LaterDescription) -> Result<()> {
  let codec_error = |error: CodecError| failed(error.to_string());
  let data = change.fit(packet.as_slice(), packet.is_key());
  if let Some(data) = data.map_err(failed)? {
    *packet = packet.with_data(&data).map_err(codec_error)?;
  }
  // For a muxer
  if packet.new_extradata().is_some() {
    packet
      .set_new_extradata(change.record())
      .map_err(codec_error)?;
  }
  Ok(())
}

fn video_chunk(packet: Packet, time_base: (i32, i32)) -> EncodedVideoChunk {
  let chunk_type = if packet.is_key() {
    EncodedVideoChunkType::Key
  } else {
    EncodedVideoChunkType::Delta
  };
  let dts = packet.dts();
  let dts_us = (dts != AV_NOPTS_VALUE).then(|| to_microseconds(dts, time_base));
  EncodedVideoChunk::from(EncodedVideoChunkInner {
    chunk_type,
    timestamp_us: packet_timestamp(&packet, time_base),
    duration_us: packet_duration(&packet, time_base),
    dts_us,
    data: EncodedData::Packet(packet),
  })
}

fn audio_chunk(packet: Packet, stream: &StreamInfo) -> EncodedAudioChunk {
  let timestamp = packet_timestamp(&packet, stream.time_base);
  EncodedAudioChunk::from(EncodedAudioChunkInner {
    chunk_type: EncodedAudioChunkType::Key,
    timestamp_us: timestamp.saturating_add(priming_rounding(stream)),
    duration_us: packet_duration(&packet, stream.time_base),
    // Containers take the delay off.
    delay_us: Some(0),
    data: EncodedData::Packet(packet),
  })
}

/// Microseconds that FFmpeg takes too much off the timestamps of an audio stream. It takes off the
/// encoder's delay in units of the stream, which are milliseconds in Matroska.
fn priming_rounding(stream: &StreamInfo) -> i64 {
  let time_base = AVRational::new(stream.time_base.0, stream.time_base.1);
  let (0.., Some(rate @ 1..)) = (stream.priming, stream.sample_rate) else {
    return 0;
  };
  if time_base.num < 1 || time_base.den < 1 {
    return 0;
  }
  let sample_time = AVRational::new(1, rate as i32);
  // SAFETY: only computes
  unsafe {
    let taken = av_rescale_q(stream.priming.into(), sample_time, time_base);
    let exact = av_rescale_q(stream.priming.into(), sample_time, AVRational::MICROSECONDS);
    av_rescale_q(taken, time_base, AVRational::MICROSECONDS) - exact
  }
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
