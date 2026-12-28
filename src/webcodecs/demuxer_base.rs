//! Demuxer Base - Shared types and traits for container demuxers
//!
//! Mp4Demuxer, WebMDemuxer and MkvDemuxer are the same class for different
//! containers. `demuxer_members!` gives each of them its members, over the shared
//! `DemuxerInner`.

use crate::codec::demuxer::{DemuxerContext, InputContainer, MediaType, StreamInfo};
use crate::codec::io_buffer::{BufferInput, Cancellable, FileInput, InputStream};
use crate::codec::picture_times::{ENOUGH_PICTURES, MOST_REORDERED};
use crate::codec::{CodecError, CodecResult, EncodedData, Packet};
use crate::ffi::avutil::av_rescale_q;
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVRational};
use crate::webcodecs::bitstream::change::LaterDescription;
use crate::webcodecs::bitstream::h264::Avcc;
use crate::webcodecs::bitstream::{self, NalFraming, reorder_depth};
use crate::webcodecs::buffer_source::{self, NewUint8Array};
use crate::webcodecs::container_codec::{aac_frame, codec_string, description, display_aspect};
pub use crate::webcodecs::demuxer_object::DemuxerInit;
use crate::webcodecs::demuxer_object::{Calls, DemuxerObject, PendingOutput, Rejection, Working};
use crate::webcodecs::encoded_audio_chunk::{
  EncodedAudioChunk, EncodedAudioChunkInner, EncodedAudioChunkType,
};
use crate::webcodecs::encoded_video_chunk::{
  EncodedVideoChunk, EncodedVideoChunkInner, EncodedVideoChunkType,
};
use crate::webcodecs::error::{codec_error, construct, failed, type_error};
use crate::webcodecs::external_memory::Reporting;
use crate::webcodecs::orientation::Orientation;
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use futures::FutureExt;
use futures::future::{Either, pending, select};
use futures::stream::{FuturesUnordered, StreamExt};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::ops::Deref;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{oneshot, watch};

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

fn callback_active_error() -> Error {
  failed("Cannot iterate while a callback demux operation is in progress")
}

/// What to do with a URL, for the error of a file that could not be opened. A file may have such a
/// name.
fn url_advice(path: &str) -> &'static str {
  let is_scheme = |scheme: &str| {
    // One letter is a drive of Windows
    scheme.len() > 1
      && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
      && scheme
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
  };
  match path.split_once("://") {
    Some((scheme, _)) if scheme.eq_ignore_ascii_case("file") => {
      ". load() takes file names only, fileURLToPath() turns a file: URL into one"
    }
    Some((scheme, _)) if is_scheme(scheme) => {
      ". load() takes file names only, use loadBuffer() for downloaded data"
    }
    _ => "",
  }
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
  /// Track type. Chunks only come from the video and audio tracks.
  #[napi(ts_type = "'video' | 'audio' | 'subtitle' | 'data'")]
  pub track_type: String,
  /// Codec string (WebCodecs format)
  pub codec: String,
  /// When the track ends, in microseconds from zero, if the file says it. WebM and MKV only say when
  /// the whole file ends.
  pub duration: Option<i64>,
  /// Coded width (video only, and only when it is known)
  pub coded_width: Option<u32>,
  /// Coded height (video only, and only when it is known)
  pub coded_height: Option<u32>,
  /// Sample rate (audio only)
  pub sample_rate: Option<u32>,
  /// Number of channels (audio only)
  pub number_of_channels: Option<u32>,
}

/// Video decoder configuration exposed to JavaScript
#[napi(object, object_from_js = false)]
pub struct DemuxerVideoDecoderConfig {
  /// Codec string
  pub codec: String,
  /// Coded width. Missing, like codedHeight, when nothing tells the size: that is the case for
  /// some codecs that VideoDecoder does not support.
  pub coded_width: Option<u32>,
  /// Coded height
  pub coded_height: Option<u32>,
  /// Codec-specific description data (avcC/hvcC)
  #[napi(ts_type = "Uint8Array")]
  pub description: Option<NewUint8Array>,
  /// Colour space, when the container or the bitstream says it
  #[napi(ts_type = "ColorSpaceOutput")]
  pub color_space: Option<VideoColorSpaceInit>,
  /// With displayAspectHeight the ratio in which a picture is shown, before it is rotated. Only
  /// there when the pixels are not square, or when only the container says that they are.
  pub display_aspect_width: Option<u32>,
  /// See displayAspectWidth
  pub display_aspect_height: Option<u32>,
  /// Clockwise rotation in degrees that the pictures are shown with: 90, 180 or 270
  pub rotation: Option<u32>,
  /// `true` when the pictures are shown mirrored, after the rotation
  pub flip: Option<bool>,
}

/// Audio decoder configuration exposed to JavaScript
#[napi(object, object_from_js = false)]
pub struct DemuxerAudioDecoderConfig {
  /// Codec string
  pub codec: String,
  /// Sample rate
  pub sample_rate: u32,
  /// Number of channels
  pub number_of_channels: u32,
  /// Codec-specific description data
  #[napi(ts_type = "Uint8Array")]
  pub description: Option<NewUint8Array>,
}

/// A chunk from either selected track, the value that async iteration yields:
/// `{ chunkType: 'video', videoChunk }` or `{ chunkType: 'audio', audioChunk }`.
pub enum DemuxerChunk {
  Video(EncodedVideoChunk),
  Audio(EncodedAudioChunk),
}

impl ToNapiValue for DemuxerChunk {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let mut obj = Object::new(&Env::from_raw(env))?;
    match val {
      Self::Video(chunk) => {
        obj.set("chunkType", "video")?;
        obj.set("videoChunk", Reporting(chunk))?;
      }
      Self::Audio(chunk) => {
        obj.set("chunkType", "audio")?;
        obj.set("audioChunk", Reporting(chunk))?;
      }
    }

    Ok(obj.raw())
  }
}

/// The most output callbacks that may be at work at once
const MAX_PENDING_OUTPUTS: usize = 64;

/// What is read at once for a demux session: going to a blocking thread takes longer than reading a
/// small packet.
const READ_AHEAD_PACKETS: usize = 32;
const READ_AHEAD_BYTES: usize = 1 << 20;

/// What load() reads at most, after what FFmpeg needs, to find a video that starts long after the audio.
/// These are more than a minute of one track. The bytes are enough for the pictures of 200 Mbit/s that
/// show whether they are even.
const LATE_VIDEO_PACKETS: usize = 4096;
const LATE_VIDEO_BYTES: usize = 16 << 20;

/// What seek() reads at most to find where the video starts. The packets of the other tracks can come
/// before it, a second of them in FFmpeg's MP4 demuxer.
const SEEK_AHEAD_PACKETS: usize = 512;
const SEEK_AHEAD_BYTES: usize = 16 << 20;

/// How far from the target seek() looks first for a request that leads to the right key frame of an MP4
/// file, in microseconds
const SEEK_MARGIN: i64 = 500_000;

/// How often seek() tries at most to find the right key frame. A search in the margin takes about 20
/// tries.
const SEEK_ROUNDS: usize = 100;

/// How many pictures that decoding cannot start from seek() skips at most, one after the other, and how
/// many bytes it reads for that: hours of H.264 with intra refresh. That takes some seconds at most.
const MOST_DELTAS: usize = 10_000;
const MOST_DELTA_BYTES: u64 = 256 << 20;

/// How often FFmpeg seeks to the same place at most, because it read more of the index of an MP4 file.
const SEEK_REPEATS: usize = 8;

/// The longest that seek() lets the JS thread wait for one read of the input. A file without an
/// index has to be read up to the target, however long that takes.
const SEEK_LIMIT: Duration = Duration::from_secs(1);

/// Wait for a result until `reads`, the number of reads that began, stays the same for `limit`.
fn wait_while_reading<T>(
  result: &mpsc::Receiver<T>,
  limit: Duration,
  reads: impl Fn() -> u64,
) -> std::result::Result<T, RecvTimeoutError> {
  let mut seen = reads();
  loop {
    match result.recv_timeout(limit) {
      Err(RecvTimeoutError::Timeout) => {
        let now = reads();
        if now == seen {
          return Err(RecvTimeoutError::Timeout);
        }
        seen = now;
      }
      result => return result,
    }
  }
}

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
  /// How many reads of the input have begun
  reads: Arc<AtomicU64>,
  /// Ends with the last task of `in_order`
  last_task: Mutex<Option<oneshot::Receiver<()>>>,
  /// Resolved on the JS thread when the previous async iterator chunk settles, preserving strict
  /// FIFO JS settlement order across queued iterator reads and letting a subsequent `demux()` /
  /// `demuxAsync()` clone-wait without hiding the tail from later iterator calls.
  last_iterator_settled: Mutex<Option<watch::Receiver<bool>>>,
  pub(crate) calls: Arc<Calls>,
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

  /// Video and audio
  fn selected_tracks(&self) -> [Option<i32>; 2] {
    [self.selected_video_track, self.selected_audio_track]
  }

  fn stream(&self, index: Option<i32>) -> Option<&StreamInfo> {
    self.streams.iter().find(|s| Some(s.index) == index)
  }
}

/// What a loaded demuxer reads
struct Source {
  demuxer: DemuxerContext,
  container: InputContainer,
  /// The last descriptions that packets brought, by stream. A stream without one has
  /// had only the description of its decoder config. An error says why its packets do not fit that.
  new_descriptions: HashMap<i32, NewDescription>,
  /// Whether the decode times of the video chunks are right, see `leaves_room`
  keeps_dts: bool,
  /// Not for a pipe, which can take long for the next packet while JS could have the first.
  can_read_ahead: bool,
  /// What `read_ahead` found: packets with their streams, then maybe the end or an error
  ahead: VecDeque<std::result::Result<Option<(Packet, i32)>, CodecError>>,
}

impl Source {
  fn open(input: impl InputStream + 'static, container: InputContainer) -> CodecResult<Self> {
    let mut source = Self {
      can_read_ahead: input.is_seekable(),
      demuxer: DemuxerContext::open(input, container)?,
      container,
      new_descriptions: HashMap::new(),
      keeps_dts: false,
      ahead: VecDeque::new(),
    };
    source.find_even_durations();
    Ok(source)
  }

  /// See whether the first pictures come at even times, in a video of which the file leaves out the
  /// durations. FFmpeg has read some already. A pipe can take long for more, but in a file the video can
  /// start long after the audio.
  fn find_even_durations(&mut self) {
    let mut is_whole = false;
    let videos = self.demuxer.streams().iter().map(|stream| stream.index);
    let videos = videos.filter(|index| self.demuxer.is_without_rate(*index));
    let mut found: HashMap<_, _> = videos.map(|index| (index, 0)).collect();
    let (mut packets, mut bytes) = (0, 0);
    loop {
      let is_free = self.demuxer.has_first_packet() || self.demuxer.is_at_end();
      let can_go_on = self.can_read_ahead
        && packets < LATE_VIDEO_PACKETS
        && bytes < LATE_VIDEO_BYTES
        && found.values().any(|count| *count < ENOUGH_PICTURES);
      if found.is_empty() || !is_free && !can_go_on {
        break;
      }
      let read = self.demuxer.read_packet();
      let packet = match &read {
        Ok(Some((packet, stream))) => {
          let is_shown = self.demuxer.is_shown(packet);
          Some((packet.as_slice().len(), *stream, is_shown))
        }
        _ => None,
      };
      self.ahead.push_back(read);
      let Some((size, stream, is_shown)) = packet else {
        is_whole = true;
        break;
      };
      if !is_free {
        packets += 1;
        bytes += size;
      }
      if let Some(count) = found.get_mut(&stream)
        && is_shown
      {
        *count += 1;
      }
    }
    let first = self.ahead.iter().flatten().flatten();
    let reordered = |stream: &StreamInfo| match stream.codec_id {
      _ if is_whole => None,
      AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1 => Some(0),
      codec => {
        let description = stream.extradata.as_deref();
        let depth = description.and_then(|data| reorder_depth(codec, data));
        Some(depth.map_or(MOST_REORDERED, usize::from))
      }
    };
    self.demuxer.find_even_durations(first, reordered);
  }

  /// Read up to `count` packets for the calls of `next_chunk` to come. For JS nothing changes: the
  /// end, an error and the selection of tracks count when `next_chunk` gets there.
  fn read_ahead(&mut self, count: usize) {
    if !self.can_read_ahead || !self.ahead.is_empty() {
      return;
    }
    self.read_ahead_until(count, READ_AHEAD_BYTES, |_, _| false);
  }

  /// Read until `is_last` says so of a packet and its stream, there are `count` packets or `most_bytes`
  /// of them, or no more come.
  fn read_ahead_until(
    &mut self,
    count: usize,
    most_bytes: usize,
    is_last: impl Fn(&Packet, i32) -> bool,
  ) {
    let mut bytes = 0;
    while self.ahead.len() < count && bytes < most_bytes {
      let read = self.demuxer.read_packet();
      let size = match &read {
        Ok(Some((packet, stream))) if !is_last(packet, *stream) => Some(packet.as_slice().len()),
        _ => None,
      };
      self.ahead.push_back(read);
      let Some(size) = size else { break };
      bytes += size;
    }
  }

  /// Drop what was read ahead, but not the descriptions in it: FFmpeg names one only when it differs
  /// from that of the packet that it read before.
  fn forget_ahead(&mut self) {
    for (packet, stream_index) in std::mem::take(&mut self.ahead)
      .into_iter()
      .flatten()
      .flatten()
    {
      self.note_description(&packet, stream_index);
    }
  }

  /// Remember the description that a packet brings, if any.
  fn note_description(&mut self, packet: &Packet, stream_index: i32) {
    if let Some(stream) = self.demuxer.get_stream(stream_index)
      && let Some(change) = new_description(packet, stream)
    {
      self.new_descriptions.insert(stream_index, change);
    }
  }

  /// Whether `next_chunk` has a chunk without reading
  fn has_chunk(&self, status: &DemuxerStatus) -> bool {
    let selected = status.selected_tracks();
    let mut packets = self.ahead.iter().flatten().flatten();
    packets.any(|(_, stream)| selected.contains(&Some(*stream)))
  }

  /// Read the next chunk of a selected track, or `None` at the end.
  fn next_chunk(&mut self, status: &Mutex<DemuxerStatus>) -> Result<Option<DemuxerChunk>> {
    loop {
      let ahead = self.ahead.pop_front();
      let packet = ahead.unwrap_or_else(|| self.demuxer.read_packet());
      let packet = packet.map_err(|e| status.lock().fail(format!("Demuxer error: {e}")))?;
      let Some((mut packet, stream_index)) = packet else {
        return Ok(None);
      };
      self.note_description(&packet, stream_index);
      // A stream that appeared after the header, and that no track stands for
      let Some(stream) = self.demuxer.get_stream(stream_index) else {
        continue;
      };
      let [video, audio] = status.lock().selected_tracks();
      if Some(stream_index) == video {
        let change = self.new_descriptions.get(&stream_index);
        let change = change.map(|change| change.as_ref().map_err(failed));
        let change = change.transpose()?;
        if packet.is_key() && !is_key_frame(&packet, stream, change) {
          packet.clear_key();
        }
        if packet.is_key() {
          let record = change.map(LaterDescription::record);
          let record = record.or(stream.extradata.as_deref());
          self.keeps_dts = leaves_room(&packet, stream.codec_id, record);
        }
        if let Some(change) = change {
          fit_decoder_config(&mut packet, change)?;
        }
        self.demuxer.complete_duration(&mut packet);
        return Ok(Some(DemuxerChunk::Video(video_chunk(
          packet,
          stream.time_base,
          self.keeps_dts,
        ))));
      }
      if Some(stream_index) == audio {
        return Ok(Some(DemuxerChunk::Audio(audio_chunk(packet, stream))));
      }
    }
  }

  /// Seek to the last key frame at or before `timestamp`, in microseconds.
  fn seek(&mut self, video_track: Option<i32>, timestamp: i64) -> CodecResult<()> {
    // FFmpeg is not called again after an error
    if let Some(error) = self.ahead.pop_back_if(|read| read.is_err()) {
      error?;
    }
    let stream_index = video_track.unwrap_or(-1);
    let timestamp = match video_track {
      Some(_) => timestamp,
      None => timestamp.saturating_add(self.audio_is_late()),
    };
    // FFmpeg takes a time in the stream's time base, or in microseconds when no
    // stream is named
    let stream = self.demuxer.get_stream(stream_index);
    let time_base = stream.map(|s| s.time_base);
    let is_h264 = stream.is_some_and(|s| s.codec_id == AVCodecID::H264);
    let units = |time| time_base.map_or(time, |time_base| to_units(time, time_base));
    let mut target = units(timestamp);
    let bytes_before = self.demuxer.bytes_read();
    for _ in 0..MOST_DELTAS {
      if video_track.is_some() && self.container == InputContainer::IsoBmff && self.can_read_ahead {
        self.seek_mp4(stream_index, target, units(SEEK_MARGIN))?;
      } else {
        self.demuxer.seek(stream_index, target)?;
        self.forget_ahead();
        if is_h264 && self.can_read_ahead {
          self.read_ahead_until(SEEK_AHEAD_PACKETS, SEEK_AHEAD_BYTES, |_, stream| {
            stream == stream_index
          });
        }
      }
      // The container can call pictures key frames that decoding cannot start from, for example every
      // refresh of a stream with intra refresh
      match self.delta_at(stream_index) {
        Some(time) if is_h264 && time <= target => target = time.saturating_sub(1),
        _ => return Ok(()),
      }
      if self.demuxer.bytes_read() - bytes_before > MOST_DELTA_BYTES {
        break;
      }
    }
    // Decoding can start at the first one
    let first = self.demuxer.key_frame_after(stream_index, i64::MIN);
    self.demuxer.seek(stream_index, first.unwrap_or(0))?;
    self.forget_ahead();
    Ok(())
  }

  /// The time of the last packet that was read ahead, if it is of this video and decoding cannot
  /// start there.
  fn delta_at(&self, stream_index: i32) -> Option<i64> {
    let Some(Ok(Some((packet, index)))) = self.ahead.back() else {
      return None;
    };
    let stream = self.demuxer.get_stream(stream_index)?;
    let brought = new_description(packet, stream);
    let change = brought
      .as_ref()
      .or_else(|| self.new_descriptions.get(&stream_index));
    let change = change.and_then(|change| change.as_ref().ok());
    let is_key = packet.is_key() && is_key_frame(packet, stream, change);
    (*index == stream_index && !is_key).then(|| packet_time(packet))
  }

  /// By how many microseconds the timestamps of FFmpeg are later than those of the chunks of a file
  /// with only audio.
  fn audio_is_late(&self) -> i64 {
    let streams = self.demuxer.streams().iter();
    let late = streams.map(|stream| to_microseconds(stream.late, stream.time_base));
    late.max().unwrap_or(0)
  }

  /// Seek to the last key frame that is shown at or before `target`.
  ///
  /// FFmpeg's MP4 demuxer finds a key frame by its decode time, earlier than asked by a time that it
  /// does not tell. So it can find one that is shown after the target, or miss the right one. Then
  /// look for the latest request that leads to one that is not shown too late.
  fn seek_mp4(&mut self, stream_index: i32, target: i64, margin: i64) -> CodecResult<()> {
    let first = self.demuxer.key_frame_after(stream_index, i64::MIN);
    let (mut low, mut high) = (None, None);
    // Key frames that are decoded from here on are shown after the target
    let mut late = target.saturating_add(1);
    let mut request = target;
    // The same request can lead elsewhere later, when FFmpeg has read more of the index. So the
    // latest one is made twice before the search ends.
    let mut is_sure = false;
    for _ in 0..SEEK_ROUNDS {
      let Some((pts, dts)) = self.key_frame_at(stream_index, request)? else {
        // FFmpeg is not called again after an error
        if request == target || self.ahead.back().is_some_and(|read| read.is_err()) {
          return Ok(());
        }
        break;
      };
      let index_is_whole = !self.demuxer.index_grows();
      // Longer if pictures wait longer to be shown
      let margin = margin.max(pts.saturating_sub(dts).saturating_mul(4));
      if pts > target {
        if first == Some(dts) {
          return Ok(());
        }
        is_sure = high == Some(request);
        high = Some(request);
        low = low.filter(|low| *low < request);
        late = late.min(dts);
        request = match low {
          Some(low) => low + request.saturating_sub(low) / 2,
          // The key frame right before that one is most likely it. A small step does not make FFmpeg
          // read a part of the index that is missing.
          None if request == target && index_is_whole => dts.min(request).saturating_sub(1),
          None => request.saturating_sub(margin),
        };
        continue;
      }
      low = Some(request);
      high = high.filter(|high| *high > request);
      // FFmpeg went back by this at most. So as much after the target, it finds every key frame that
      // is decoded before the target.
      let reach = target.saturating_add(request.saturating_sub(dts));
      let next = self.demuxer.key_frame_after(stream_index, dts);
      let is_last = next.is_none_or(|next| next >= late);
      request = match high {
        _ if is_last && index_is_whole => return Ok(()),
        None if is_last && request >= reach => return Ok(()),
        None if index_is_whole || request >= reach => request.saturating_add(margin),
        None => reach,
        Some(high) if high.saturating_sub(request) > 1 => {
          request + high.saturating_sub(request) / 2
        }
        Some(_) if index_is_whole || is_sure => return Ok(()),
        Some(high) => high,
      };
    }
    self.key_frame_at(stream_index, low.unwrap_or(request))?;
    Ok(())
  }

  /// Seek, and read up to the first packet of the stream. Returns its presentation and decode
  /// timestamp.
  fn key_frame_at(&mut self, stream_index: i32, request: i64) -> CodecResult<Option<(i64, i64)>> {
    let is_video = |_: &Packet, stream| stream == stream_index;
    for _ in 0..SEEK_REPEATS {
      let index_size = self.demuxer.index_size();
      self.demuxer.seek(stream_index, request)?;
      self.forget_ahead();
      self.read_ahead_until(SEEK_AHEAD_PACKETS, SEEK_AHEAD_BYTES, is_video);
      // When FFmpeg reads more of the index, the position that it had found can be wrong, and the
      // packet can have the time of another one
      if self.demuxer.index_size() == index_size
        || self.ahead.back().is_some_and(|read| read.is_err())
      {
        break;
      }
    }
    Ok(match self.ahead.back() {
      Some(Ok(Some((key, stream)))) if *stream == stream_index => {
        Some((key.pts(), key.dts())).filter(|(_, dts)| *dts != AV_NOPTS_VALUE)
      }
      _ => None,
    })
  }
}

impl DemuxerInner {
  fn new(container: InputContainer, calls: Calls) -> Self {
    Self {
      container,
      status: Mutex::new(DemuxerStatus {
        state: DemuxerState::Unloaded,
        loading: false,
        streams: Vec::new(),
        duration: None,
        selected_video_track: None,
        selected_audio_track: None,
        callback_demux_active: false,
      }),
      source: Mutex::new(None),
      closed: watch::Sender::new(false),
      reads: Arc::default(),
      last_task: Mutex::new(None),
      last_iterator_settled: Mutex::new(None),
      calls: Arc::new(calls),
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
    if !is_used
      && let Some(mut source) = self.source.try_lock()
      && source.take().is_some()
    {
      self.calls.release_input(None);
    }
  }

  /// The result of `work`, or `None` when the demuxer is closed before it is done.
  async fn until_closed<T>(&self, work: impl Future<Output = T>) -> Option<T> {
    let mut closed = self.closed.subscribe();
    match select(pin!(work), pin!(closed.wait_for(|&closed| closed))).await {
      Either::Left((result, _)) => Some(result),
      Either::Right(_) => None,
    }
  }

  /// Run `task` on a blocking thread. Returns `None` when the demuxer is closed before it is
  /// done: a read from a pipe can take forever.
  async fn run_until_closed<T: Send + 'static>(
    self: Arc<Self>,
    task: impl FnOnce(&Self) -> Result<T> + Send + 'static,
  ) -> Option<Result<T>> {
    let inner = self.clone();
    self.until_closed(run_blocking(move || task(&inner))).await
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
    self.spawn_load(env, format!("'{path}'"), None, move || {
      FileInput::open(&path).map_err(|error| format!("{error}{}", url_advice(&path)))
    })
  }

  /// `loadBuffer(data)`
  ///
  /// `data` must be a `Uint8Array`. Its bytes are copied on the JS thread,
  /// because JS can detach or resize the buffer while the demuxer still reads
  /// it.
  fn load_buffer<'env>(
    self: &Arc<Self>,
    env: &'env Env,
    data: Unknown,
    object: &DemuxerObject,
  ) -> Result<PromiseRaw<'env, ()>> {
    // SAFETY: `data` is an argument of the current native call.
    let source = unsafe { buffer_source::inspect_uint8_array(env.raw(), data.raw()) };
    let source = source.map_err(|error| type_error(&error.reason))?;
    if !self.begin_load() {
      return env.spawn_future(async { Err::<(), _>(already_loaded_error()) });
    }
    match source.to_vec() {
      Ok(bytes) => {
        let generation = object.report_input(bytes.len());
        let spawned = self.spawn_load(env, "buffer".into(), Some(generation), move || {
          Ok(BufferInput::new(bytes))
        });
        if spawned.is_err() {
          self.status.lock().loading = false;
          object.report_input(0);
        }
        spawned
      }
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
    source: String,
    input_generation: Option<u64>,
    open: impl FnOnce() -> std::result::Result<I, String> + Send + 'static,
  ) -> Result<PromiseRaw<'env, ()>> {
    let load = self.clone().run_until_closed(move |inner| {
      let closed = inner.closed.subscribe();
      let reads = inner.reads.clone();
      let opened = open()
        .map_err(CodecError::Container)
        .and_then(|input| {
          // Asked at the start of every read
          let input = Cancellable::new(input, move || {
            reads.fetch_add(1, Ordering::Relaxed);
            *closed.borrow()
          });
          Source::open(input, inner.container)
        })
        .map_err(|e| failed(format!("Failed to open {source}: {e}")));
      inner.finish_load(opened, input_generation)
    });
    env.spawn_future(async {
      load
        .await
        .unwrap_or_else(|| Err(closed_while_loading_error()))
    })
  }

  /// Take the source that a load has opened.
  fn finish_load(&self, opened: Result<Source>, input_generation: Option<u64>) -> Result<()> {
    let result = self.with_source(|source| {
      let mut status = self.status.lock();
      status.loading = false;
      if status.state == DemuxerState::Closed {
        return Err(closed_while_loading_error());
      }
      let opened = opened?;
      let demuxer = &opened.demuxer;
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
      *source = Some(opened);
      Ok(())
    });
    if result.is_err()
      && let Some(generation) = input_generation
    {
      self.calls.release_input(Some(generation));
    }
    result
  }

  // ------------------------------------------------------------------------
  // What JavaScript asks for
  // ------------------------------------------------------------------------

  /// Get all tracks
  pub fn tracks(&self) -> Vec<DemuxerTrackInfo> {
    self.status.lock().streams.iter().map(track_info).collect()
  }

  /// When the last video or audio ends, in microseconds from zero. `null` when the file does not say it.
  pub fn duration(&self) -> Option<i64> {
    self.status.lock().duration
  }

  /// Get video decoder configuration for the selected video track
  pub fn video_decoder_config(&self) -> Option<DemuxerVideoDecoderConfig> {
    let status = self.status.lock();
    let stream = status.stream(status.selected_video_track)?;
    let (display_aspect_width, display_aspect_height) = display_aspect(stream).unzip();
    let matrix = stream.display_matrix.as_ref();
    let Orientation { rotation, flip } = matrix
      .map(Orientation::from_display_matrix)
      .unwrap_or_default();
    Some(DemuxerVideoDecoderConfig {
      codec: codec_string(stream),
      coded_width: stream.width,
      coded_height: stream.height,
      description: description(stream).map(NewUint8Array::from),
      color_space: stream.color.to_webcodecs(),
      display_aspect_width,
      display_aspect_height,
      rotation: (rotation != 0).then_some(rotation.into()),
      flip: flip.then_some(true),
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
      description: description(stream).map(NewUint8Array::from),
    })
  }

  /// Select the track of a type by index
  pub fn select_track(&self, index: u32, media_type: MediaType) -> Result<()> {
    let mut status = self.status.lock();
    match &status.state {
      DemuxerState::Closed => return Err(closed_error()),
      DemuxerState::Failed(reason) => return Err(failed(reason)),
      _ => {}
    }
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
  /// are done. The input can stall in any of them, so a blocking thread does it, and the JS thread
  /// waits for it only so long.
  pub fn seek(self: &Arc<Self>, timestamp: i64) -> Result<()> {
    {
      let status = self.status.lock();
      if status.callback_demux_active {
        return Err(failed(
          "Cannot seek while a callback demux operation is in progress",
        ));
      }
      status.check_loaded()?;
    }
    let waits = Arc::new(AtomicBool::new(true));
    let still_wanted = waits.clone();
    let (done, result) = mpsc::channel();
    self.in_order(move |inner| {
      if still_wanted.swap(false, Ordering::Relaxed) {
        let _ = done.send(inner.seek_source(timestamp));
      }
      Ok(())
    });
    let limit = SEEK_LIMIT.as_secs();
    let reads = || self.reads.load(Ordering::Relaxed);
    match wait_while_reading(&result, SEEK_LIMIT, reads) {
      Ok(result) => result,
      Err(RecvTimeoutError::Timeout) if waits.swap(false, Ordering::Relaxed) => Err(failed(
        format!("Cannot seek: a read of the input has not finished within {limit} s"),
      )),
      Err(RecvTimeoutError::Timeout) => Err(failed(format!(
        "Seek has not finished: a read of the input has not finished within {limit} s. Reads wait for it"
      ))),
      Err(RecvTimeoutError::Disconnected) => Err(closed_error()),
    }
  }

  fn seek_source(&self, timestamp: i64) -> Result<()> {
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

  /// Read the next chunk of the selected tracks, or `None` at the end, and then up to `ahead`
  /// packets for the next calls. Blocks.
  fn read_chunk(&self, ahead: usize) -> Result<Option<DemuxerChunk>> {
    self.with_source(|source| {
      let chunk = self.chunk_from(source);
      if let (Ok(Some(_)), Some(source)) = (&chunk, source) {
        source.read_ahead(ahead);
      }
      chunk
    })
  }

  /// The next chunk, if it was read ahead. Any thread
  pub(crate) fn take_chunk(&self) -> Option<Result<DemuxerChunk>> {
    let chunk = {
      let mut source = self.source.try_lock()?;
      {
        let status = self.status.lock();
        if !source.as_ref()?.has_chunk(&status) {
          return None;
        }
      }
      self.chunk_from(&mut source)
    };
    self.drop_unused_source();
    chunk.transpose()
  }

  fn chunk_from(&self, source: &mut Option<Source>) -> Result<Option<DemuxerChunk>> {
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
  }

  /// Run `task` on a blocking thread, after those that were asked for before. The result is None
  /// when the demuxer is closed before it is done.
  fn in_order<T: Send + 'static>(
    self: &Arc<Self>,
    task: impl FnOnce(&Self) -> Result<T> + Send + 'static,
  ) -> oneshot::Receiver<Option<Result<T>>> {
    let (done, over) = oneshot::channel::<()>();
    let last_task = self.last_task.lock().replace(over);
    let inner = self.clone();
    let (send, result) = oneshot::channel();
    spawn(async move {
      if let Some(last_task) = last_task {
        // Nothing is ever sent: it is over when the other end is dropped
        let _ = last_task.await;
      }
      let result = inner.run_until_closed(task).await;
      drop(done);
      let _ = send.send(result);
    });
    result
  }

  /// Whether a task that `in_order` started is not over yet
  fn is_task_waiting(&self) -> bool {
    let mut last_task = self.last_task.lock();
    // One that said that it is over must not be asked again
    last_task.take_if(|over| over.try_recv() == Err(TryRecvError::Closed));
    last_task.is_some()
  }

  /// Whether an earlier async iterator result is still waiting to settle on the JS thread.
  fn is_iterator_settling(&self) -> bool {
    let mut last = self.last_iterator_settled.lock();
    last.take_if(|rx| *rx.borrow() || rx.has_changed().is_err());
    last.is_some()
  }

  /// Read a chunk for the async iterator. Every chunk and EOF read chains its JS settlement behind
  /// earlier pending iterator reads before calling into Node-API, preserving strict FIFO JS order
  /// even under re-entrant `async_hooks` promise callbacks without blocking synchronous `seek()`.
  pub fn next_chunk<'env>(
    self: &Arc<Self>,
    env: &'env Env,
  ) -> Result<PromiseRaw<'env, SettledChunk>> {
    // Start before napi-rs makes the promise: JS can run there, and its seek() waits for this read.
    let waiting = self.is_task_waiting();
    let settling = self.is_iterator_settling();
    let early = {
      let status = self.status.lock();
      if let Err(error) = status.check_loaded() {
        Some(Err(error))
      } else if status.callback_demux_active {
        Some(Err(callback_active_error()))
      } else if status.state == DemuxerState::EndOfStream && !waiting {
        Some(Ok(None))
      } else {
        None
      }
    };
    if !settling && let Some(result) = early {
      return settled_promise(env, result);
    }
    // Reserve settlement order BEFORE env.spawn_future() creates the JS Promise, so even a
    // re-entrant `async_hooks.init` / `promiseResolve` calling `next()` chains strictly after us.
    let (done, wait) = watch::channel(false);
    let prev_settled = self.last_iterator_settled.lock().replace(wait);
    let chunk = match early {
      Some(result) => Either::Left(result),
      None => match (!waiting).then(|| self.take_chunk()).flatten() {
        Some(chunk) => Either::Left(chunk.map(Some)),
        None => Either::Right(self.in_order(|inner| inner.read_chunk(READ_AHEAD_PACKETS))),
      },
    };
    // No chunk after close(), nor when the runtime ends with the env
    let future = async move {
      let result = match chunk {
        Either::Left(chunk) => chunk,
        Either::Right(chunk) => {
          let chunk = chunk.await.ok().flatten();
          chunk.unwrap_or_else(|| Err(closed_error()))
        }
      };
      if let Some(mut prev) = prev_settled {
        let _ = prev.wait_for(|done| *done).await;
      }
      Ok(SettledChunk {
        result,
        _delivered: Some(done),
      })
    };
    env.spawn_future(future)
  }

  /// `demux()` and `demuxAsync()`: read up to `max_packets` chunks and pass them
  /// to the callbacks.
  fn demux(
    self: &Arc<Self>,
    object: &DemuxerObject,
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
    let (done, over) = oneshot::channel::<()>();
    let wait_for = self.last_task.lock().replace(over);
    // Clone rather than take so subsequent iterator calls in the same turn still chain after any
    // earlier pending iterator result.
    let wait_settled = {
      let mut last = self.last_iterator_settled.lock();
      last.take_if(|rx| *rx.borrow() || rx.has_changed().is_err());
      last.clone()
    };
    let session = Session {
      inner: self.clone(),
      _done: done,
    };
    let working = object.work(self.calls.clone());
    Ok(session.run(
      working,
      wait_for,
      wait_settled,
      max_packets.unwrap_or(u32::MAX),
    ))
  }

  /// Read chunks and pass them on one by one. No packet is read that was not asked for.
  async fn deliver_chunks(
    self: &Arc<Self>,
    max_packets: u32,
    outputs: &mut PendingOutputs,
  ) -> std::result::Result<(), Failure> {
    let mut left = max_packets;
    while left > 0 {
      let chunk = match self.take_chunk() {
        Some(chunk) => chunk?,
        None => {
          let inner = self.clone();
          let ahead = READ_AHEAD_PACKETS.min(left as usize - 1);
          match run_blocking(move || inner.read_chunk(ahead)).await? {
            Some(chunk) => chunk,
            None => break,
          }
        }
      };
      let passed_on = self.calls.output(chunk, left).await?;
      left -= passed_on.count;
      outputs.promises.extend(passed_on.pending);
      outputs.settle().await?;
    }
    Ok(())
  }
}

/// A demux()/demuxAsync() call that owns the packet stream. No thread waits for JS in it.
struct Session {
  inner: Arc<DemuxerInner>,
  /// Dropped after `Session::drop` clears `callback_demux_active`, releasing `last_task`.
  _done: oneshot::Sender<()>,
}

impl Session {
  async fn run(
    self,
    working: Working,
    wait_for: Option<oneshot::Receiver<()>>,
    wait_settled: Option<watch::Receiver<bool>>,
    max_packets: u32,
  ) -> Result<()> {
    let inner = self.inner.clone();
    let mut outputs = PendingOutputs::default();
    let deliver = async {
      if let Some(previous) = wait_for {
        let _ = previous.await;
      }
      if let Some(mut settled) = wait_settled {
        let _ = settled.wait_for(|done| *done).await;
        // Wait one JS-thread turn after the final iterator promise settled so its microtasks run
        // before callback delivery starts.
        inner.calls.fence().await;
      }
      inner.deliver_chunks(max_packets, &mut outputs).await
    };
    let result = match inner.until_closed(deliver).await {
      Some(result) if !*inner.closed.borrow() => result,
      // Ending it with close() is not a failure
      _ => return Ok(()),
    };
    drop(self);
    if let Err(Failure::Demux(error) | Failure::Callback(Rejection { error, .. })) = &result {
      inner.calls.error(error).await;
    }
    let mut promises = outputs.promises;
    if !promises.is_empty() {
      // Demuxing is over, but not what the callbacks do with the last chunks
      tokio::spawn(async move {
        let _working = working;
        while let Some(Some(settled)) = inner.until_closed(promises.next()).await {
          if let Ok(Err(rejection)) = settled {
            inner.calls.error(&rejection.error).await;
          }
        }
      });
    }
    result.map_err(|failure| match failure {
      Failure::Demux(error) | Failure::Callback(Rejection { error, .. }) => error,
    })
  }
}

/// Why a demux() call ended early
enum Failure {
  Demux(Error),
  Callback(Rejection),
}

impl From<Error> for Failure {
  fn from(error: Error) -> Self {
    Self::Demux(error)
  }
}

impl Drop for Session {
  fn drop(&mut self) {
    {
      let mut status = self.inner.status.lock();
      status.callback_demux_active = false;
      // A limited batch can be followed by another one
      if status.state == DemuxerState::Demuxing {
        status.state = DemuxerState::Ready;
      }
    }
    self.inner.drop_unused_source();
  }
}

/// What the output callbacks still work on
#[derive(Default)]
struct PendingOutputs {
  promises: FuturesUnordered<PendingOutput>,
  /// Promises that were collected. JS cannot know, so they stay pending.
  forgotten: usize,
}

impl PendingOutputs {
  /// See how the promises turned out. When many are not settled yet, wait: the chunks would pile
  /// up in memory.
  async fn settle(&mut self) -> std::result::Result<(), Failure> {
    loop {
      let settled = if self.promises.len() + self.forgotten < MAX_PENDING_OUTPUTS {
        match self.promises.next().now_or_never().flatten() {
          Some(settled) => settled,
          None => return Ok(()),
        }
      } else {
        match self.promises.next().await {
          Some(settled) => settled,
          None => pending().await,
        }
      };
      match settled {
        Ok(result) => result.map_err(Failure::Callback)?,
        Err(_) => self.forgotten += 1,
      }
    }
  }
}

// ============================================================================
// The JavaScript classes
// ============================================================================

/// A demuxer as its class holds it, on the JS thread
pub struct Demuxer {
  inner: Arc<DemuxerInner>,
  object: Rc<DemuxerObject>,
}

impl Demuxer {
  /// `this` is the object under construction.
  pub fn new(
    env: &Env,
    this: This,
    class: &str,
    container: InputContainer,
    init: DemuxerInit,
  ) -> Result<Self> {
    let make = || DemuxerObject::new(env, this.object, class, init);
    let (object, calls) = construct(env, make)?;
    let inner = Arc::new(DemuxerInner::new(container, calls));
    object.set_inner(&inner);
    Ok(Self { inner, object })
  }

  pub fn load_buffer<'env>(&self, env: &'env Env, data: Unknown) -> Result<PromiseRaw<'env, ()>> {
    self.inner.load_buffer(env, data, &self.object)
  }

  pub fn demux(
    &self,
    max_packets: Option<u32>,
  ) -> Result<impl Future<Output = Result<()>> + Send + 'static> {
    self.inner.demux(&self.object, max_packets)
  }

  pub fn close(&self, env: &Env) {
    self.inner.close();
    self.object.close(env);
  }
}

impl Deref for Demuxer {
  type Target = Arc<DemuxerInner>;

  fn deref(&self) -> &Self::Target {
    &self.inner
  }
}

/// Run `task` on a blocking thread: FFmpeg reads and waits there.
pub async fn run_blocking<T: Send + 'static>(
  task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
  tokio::task::spawn_blocking(task)
    .await
    .map_err(|e| Error::from_reason(format!("Task error: {}", e)))?
}

/// Resolve or reject an iterator chunk promise synchronously on the JS thread without spawning a
/// worker task, preserving exact FIFO microtask order for ready chunks.
fn settled_promise<'env>(
  env: &'env Env,
  result: Result<Option<DemuxerChunk>>,
) -> Result<PromiseRaw<'env, SettledChunk>> {
  let (mut deferred, mut promise) = (std::ptr::null_mut(), std::ptr::null_mut());
  napi::check_status!(unsafe {
    napi::sys::napi_create_promise(env.raw(), &mut deferred, &mut promise)
  })?;
  match result {
    Ok(chunk) => match unsafe { ToNapiValue::to_napi_value(env.raw(), chunk) } {
      Ok(value) => unsafe {
        let _ = napi::sys::napi_resolve_deferred(env.raw(), deferred, value);
      },
      Err(error) => unsafe {
        let _ = napi::sys::napi_reject_deferred(
          env.raw(),
          deferred,
          super::error::error_value(env, error),
        );
      },
    },
    Err(error) => unsafe {
      let _ =
        napi::sys::napi_reject_deferred(env.raw(), deferred, super::error::error_value(env, error));
    },
  }
  Ok(PromiseRaw::new(env.raw(), promise))
}

/// Wrapper around `Result<Option<DemuxerChunk>>` whose `ToNapiValue` releases `_delivered` on the
/// JS thread right as the iterator's promise settles (whether resolved or rejected), so subsequent
/// iterator results and callback demuxing run strictly after earlier queued iterator handlers.
pub struct SettledChunk {
  result: Result<Option<DemuxerChunk>>,
  _delivered: Option<watch::Sender<bool>>,
}

impl ToNapiValue for SettledChunk {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    let SettledChunk { result, _delivered } = val;
    // SAFETY: delegates to Option<DemuxerChunk>'s ToNapiValue on the JS thread
    let value = result.and_then(|chunk| unsafe { ToNapiValue::to_napi_value(env, chunk) });
    if let Some(done) = _delivered {
      done.send_replace(true);
    }
    value
  }
}

/// The members of a demuxer class. The classes differ in their name, their
/// documentation and the container they accept.
macro_rules! demuxer_members {
  ($class:ident, $init:ident, $container:expr) => {
    pub type $init = DemuxerInit;

    #[napi]
    impl $class {
      /// Create a demuxer. It reads nothing before `load()` or `loadBuffer()`.
      #[napi(catch_unwind, constructor)]
      pub fn new(env: Env, this: This, init: $init) -> Result<Self> {
        $crate::webcodecs::webidl::check_new::<Self>(&env, &this)?;
        Ok(Self {
          inner: Demuxer::new(&env, this, stringify!($class), $container, init)?,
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
      pub fn load<'env>(&self, env: &'env Env, path: Unknown) -> Result<PromiseRaw<'env, ()>> {
        webidl::promise(env, || {
          let path = webidl::StrictString::from_unknown(path)?;
          self.inner.load_file(env, path.0)
        })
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
        webidl::promise(env, || self.inner.load_buffer(env, data))
      }

      /// The next chunk for the async iterator, null at the end. class_shape.js makes the iterator
      /// and takes this method away from the class. Not `#[napi(async_iterator)]`: there `next()`
      /// has a pointer to the demuxer that does not keep it alive.
      #[napi(catch_unwind, skip_typescript)]
      pub fn next_chunk<'env>(
        &self,
        env: &'env Env,
      ) -> Result<PromiseRaw<'env, $crate::webcodecs::demuxer_base::SettledChunk>> {
        webidl::no_promise_when_env_ends(env, self.inner.next_chunk(env))
      }

      /// Get all tracks
      #[napi(catch_unwind, getter)]
      pub fn tracks(&self) -> Vec<DemuxerTrackInfo> {
        self.inner.tracks()
      }

      /// When the last video or audio ends, in microseconds from zero. `null` when the file does not
      /// say it.
      #[napi(catch_unwind, getter)]
      pub fn duration(&self) -> Option<i64> {
        self.inner.duration()
      }

      /// Get video decoder configuration for the selected video track
      #[napi(catch_unwind, getter)]
      pub fn video_decoder_config(&self) -> Option<DemuxerVideoDecoderConfig> {
        self.inner.video_decoder_config()
      }

      /// Get audio decoder configuration for the selected audio track
      #[napi(catch_unwind, getter)]
      pub fn audio_decoder_config(&self) -> Option<DemuxerAudioDecoderConfig> {
        self.inner.audio_decoder_config()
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
      /// Each chunk is passed on after the output callback has returned for the one
      /// before. A callback that needs longer can return a promise: when 64 of
      /// them are pending, no more chunks come until one is settled. A
      /// promise that is rejected ends demuxing with an error, like an exception.
      #[napi(catch_unwind, ts_args_type = "count?: number | undefined | null")]
      pub fn demux(&self, env: &Env, count: Option<webidl::UnsignedLong>) -> Result<()> {
        let session = self.inner.demux(count.map(|count| count.0))?;
        // The promise that nobody gets keeps the process alive until the end
        let promise = env.spawn_future(async move {
          // The error callback has already been told of any failure
          let _ = session.await;
          Ok(())
        });
        $crate::webcodecs::error::unless_env_ends(env, promise.map(|_| ()), || ())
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
        count: Unknown,
      ) -> Result<PromiseRaw<'env, ()>> {
        webidl::promise(env, || {
          let count = Option::<webidl::UnsignedLong>::from_unknown(count)?;
          let session = self.inner.demux(count.map(|count| count.0));
          env.spawn_future(async move { session?.await })
        })
      }

      /// Seek to a timestamp in microseconds
      ///
      /// The next chunk of the video track is the last key frame that is shown at or before it.
      #[napi(catch_unwind, ts_args_type = "timestampUs: number")]
      pub fn seek(&self, timestamp_us: webidl::LongLong) -> Result<()> {
        self.inner.seek(timestamp_us.0)
      }

      /// Close the demuxer and release resources
      #[napi(catch_unwind)]
      pub fn close(&self, env: &Env) {
        self.inner.close(env);
      }

      /// The state: `"unloaded"`, `"ready"`, `"demuxing"`, `"ended"`, `"failed"` or `"closed"`
      ///
      /// After an error of FFmpeg it is `"failed"`: `demux()`, `demuxAsync()`, `seek()` and the
      /// async iterator report that error again, and only `close()` is of use.
      #[napi(catch_unwind, getter, ts_return_type = "DemuxerState")]
      pub fn state(&self) -> String {
        self.inner.state_string().to_string()
      }
    }
  };
}

pub(crate) use demuxer_members;

// ============================================================================
// Helper Functions
// ============================================================================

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

/// Whether the decode time of a key picture leaves room for all pictures that the stream may show
/// before others that come first.
///
/// FFmpeg's MP4 demuxer ignores the last two composition offsets when it looks how far decode times
/// have to be moved for the negative ones. If a single picture is reordered, its decode time is then
/// later than its presentation. A muxer finds better times without these.
fn leaves_room(key: &Packet, codec_id: AVCodecID, description: Option<&[u8]>) -> bool {
  key.dts() < key.pts() || description.and_then(|record| reorder_depth(codec_id, record)) == Some(0)
}

/// A description that a packet brings, or why it cannot be used
type NewDescription = std::result::Result<LaterDescription, String>;

/// The description that a packet brings, if any
fn new_description(packet: &Packet, stream: &StreamInfo) -> Option<NewDescription> {
  let current = packet.new_extradata()?;
  let first = description(stream)?;
  Some(LaterDescription::new(stream.codec_id, &first, current))
}

/// Whether decoding can start at a packet that FFmpeg marks as a key frame.
///
/// For H.264 with one reference frame, FFmpeg marks every picture of intra slices, whatever the
/// container says. The pictures after it can still refer to some before it.
fn is_key_frame(packet: &Packet, stream: &StreamInfo, change: Option<&LaterDescription>) -> bool {
  let (codec, data) = (stream.codec_id, packet.as_slice());
  if codec != AVCodecID::H264 {
    return true;
  }
  let first = || Some(Avcc::parse(stream.extradata.as_deref()?)?.length_size);
  let length_size = change
    .and_then(LaterDescription::length_size)
    .or_else(first);
  let framing = length_size.map_or(NalFraming::AnnexB, NalFraming::LengthPrefixed);
  let framing = bitstream::stream_framing(codec, data, framing);
  bitstream::is_key_frame(codec, data, framing)
}

fn video_chunk(packet: Packet, time_base: (i32, i32), keeps_dts: bool) -> EncodedVideoChunk {
  let chunk_type = if packet.is_key() {
    EncodedVideoChunkType::Key
  } else {
    EncodedVideoChunkType::Delta
  };
  let dts = packet.dts();
  let dts_us = (keeps_dts && dts != AV_NOPTS_VALUE).then(|| to_microseconds(dts, time_base));
  EncodedVideoChunk::from(EncodedVideoChunkInner {
    chunk_type,
    timestamp_us: to_microseconds(packet_time(&packet), time_base),
    duration_us: packet_duration(&packet, time_base),
    dts_us,
    data: EncodedData::Packet(packet),
  })
}

fn audio_chunk(packet: Packet, stream: &StreamInfo) -> EncodedAudioChunk {
  let timestamp = packet_time(&packet).saturating_sub(stream.late);
  let timestamp = to_microseconds(timestamp, stream.time_base);
  EncodedAudioChunk::from(EncodedAudioChunkInner {
    chunk_type: EncodedAudioChunkType::Key,
    timestamp_us: timestamp.saturating_add(priming_rounding(stream)),
    duration_us: packet_duration(&packet, stream.time_base).or_else(|| aac_duration(stream)),
    // The timestamp counts it already.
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

/// The last time in the units of a stream that is at or before `time` once `to_microseconds` has
/// rounded it, so that the timestamp of a chunk leads back to that chunk.
fn to_units(time: i64, time_base: (i32, i32)) -> i64 {
  let (num @ 1.., den @ 1..) = time_base else {
    return time;
  };
  let (time, den) = (i128::from(time), i128::from(den));
  let unit = 1_000_000 * i128::from(num);
  // It rounds towards zero
  saturate(if time < 0 {
    (time * den).div_euclid(unit)
  } else {
    ((time + 1) * den - 1).div_euclid(unit)
  })
}

/// The presentation time of a packet in units of its stream. FFmpeg may know only the
/// decode time, or (in a broken file) neither, which becomes 0.
fn packet_time(packet: &Packet) -> i64 {
  let known = [packet.pts(), packet.dts()]
    .into_iter()
    .find(|&timestamp| timestamp != AV_NOPTS_VALUE);
  known.unwrap_or(0)
}

fn packet_duration(packet: &Packet, time_base: (i32, i32)) -> Option<i64> {
  (packet.duration() > 0).then(|| to_microseconds(packet.duration(), time_base))
}

/// How long a frame of AAC lasts, if the description says it. FFmpeg only knows it when it had one to
/// decode while it opened the file.
fn aac_duration(stream: &StreamInfo) -> Option<i64> {
  if stream.codec_id != AVCodecID::Aac {
    return None;
  }
  let (samples, rate) = aac_frame(stream.extradata.as_deref()?)?;
  let (num, den) = stream.time_base;
  // In units, as FFmpeg does it
  let units =
    (i64::from(samples) * i64::from(den)).checked_div(i64::from(rate) * i64::from(num))?;
  (units > 0).then(|| to_microseconds(units, stream.time_base))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_result_is_waited_for_as_long_as_the_input_goes_on() {
    let (done, result) = mpsc::channel();
    let asked = AtomicU64::new(0);
    // The input reads on until the result is there.
    let reads = || {
      let count = asked.fetch_add(1, Ordering::Relaxed);
      if count == 5 {
        done.send("sought").unwrap();
      }
      count
    };
    let limit = Duration::from_millis(1);
    assert_eq!(wait_while_reading(&result, limit, reads), Ok("sought"));
    let stalled = wait_while_reading(&result, limit, || 7);
    assert_eq!(stalled, Err(RecvTimeoutError::Timeout));
    drop(done);
    let closed = wait_while_reading(&result, limit, || 7);
    assert_eq!(closed, Err(RecvTimeoutError::Disconnected));
  }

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
  fn a_timestamp_leads_back_to_its_chunk() {
    let time_bases = [
      (1, 24_000),
      (1001, 30_000),
      (1, 90_000),
      (1, 1000),
      (1, 1_000_000),
    ];
    for time_base in time_bases {
      for units in (-200..200).chain([1 << 40]) {
        let time = to_microseconds(units, time_base);
        assert_eq!(to_units(time, time_base), units, "{time_base:?}");
        assert!(to_microseconds(to_units(time - 1, time_base), time_base) < time);
      }
    }
    // Several units in a microsecond: all of them are at that time
    assert_eq!(to_units(5, (1, 10_000_000)), 59);
    assert_eq!(to_units(1000, (1, 0)), 1000);
    assert_eq!(to_units(i64::MAX, (1, i32::MAX)), i64::MAX);
    assert_eq!(to_units(i64::MIN, (1, i32::MAX)), i64::MIN);
  }

  #[test]
  fn packet_time_prefers_pts() {
    let mut packet = Packet::new().unwrap();
    assert_eq!(packet_time(&packet), 0);
    packet.set_dts(60);
    assert_eq!(packet_time(&packet), 60);
    packet.set_pts(90);
    assert_eq!(packet_time(&packet), 90);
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
