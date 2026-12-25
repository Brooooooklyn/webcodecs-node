//! Muxer Base - Shared implementation of the container muxers
//!
//! Mp4Muxer, WebMMuxer and MkvMuxer are the same class for different
//! containers. `muxer_members!` gives each of them its members, over the shared
//! `MuxerInner`.

use crate::codec::decode_order::ChunkTimes;
use crate::codec::io_buffer::StreamingBuffer;
use crate::codec::muxer::{ContainerFormat, Layout, MuxerContext, MuxerOutput};
use crate::codec::{CodecError, Packet};
use crate::ffi::pkt_flag;
use crate::webcodecs::buffer_source::uint8_array_of;
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunk;
use crate::webcodecs::encoded_video_chunk::{EncodedVideoChunk, EncodedVideoChunkType};
use crate::webcodecs::error::{codec_error, failed};
use crate::webcodecs::external_memory::{ExternalMemory, Keeper};
use crate::webcodecs::muxer_config::{
  AudioTrackConfig, EncodedAudioChunkMetadataJs, EncodedVideoChunkMetadataJs, MuxerOptions,
  VideoTrackConfig, audio_codec_id, check_audio_config, video_codec_id,
};
use crate::webcodecs::muxer_track::{
  AudioTrack, Ready, Stream, Target, Track, TrackKind, VideoTrack,
};
use napi::bindgen_prelude::*;
use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard};

/// Default size of a streaming read
const DEFAULT_CHUNK_SIZE: u32 = 256 * 1024;

/// How much media may wait for a chunk of another track, in microseconds
const MAX_WAIT: i64 = 10_000_000;

/// Muxer state machine
#[derive(Debug, Clone, PartialEq, Eq)]
enum MuxerState {
  /// Initial state - tracks can be added
  ConfiguringTracks,
  /// Tracks configured, accepting chunks
  Muxing,
  /// Finalized - no more operations allowed
  Finalized,
  /// The output is beyond repair. All that the muxer still does is to say why.
  Failed(String),
}

/// Alpha side data as FFmpeg wants it: a big-endian BlockAddID, 1 for alpha,
/// then the encoded picture. Chunks of other encoders have only the picture,
/// which never starts with a zero byte.
fn block_additional(alpha: &[u8]) -> Cow<'_, [u8]> {
  const ALPHA_ID: [u8; 8] = 1u64.to_be_bytes();
  if alpha.starts_with(&ALPHA_ID) {
    Cow::Borrowed(alpha)
  } else {
    Cow::Owned([&ALPHA_ID, alpha].concat())
  }
}

/// Packets that came before the header could be written. It needs the first chunk of every track: that
/// brings the description, and shows how the track starts.
#[derive(Default)]
struct Waiting {
  packets: Vec<Ready>,
  /// Of their data
  bytes: usize,
}

impl Waiting {
  fn extend(&mut self, ready: Vec<Ready>) {
    self.bytes += ready
      .iter()
      .map(|ready| ready.packet.as_slice().len())
      .sum::<usize>();
    self.packets.extend(ready);
  }
}

/// Internal state of a muxer
pub struct MuxerInner {
  target: Target,
  options: MuxerOptions,
  muxer: MuxerContext,
  state: MuxerState,
  /// Where `read()` takes the output from (for streaming mode)
  streaming: Option<StreamingBuffer>,
  video: Option<VideoTrack>,
  audio: Option<AudioTrack>,
  waiting: Waiting,
  header_written: bool,
  /// The track that got the last packets, and the time of the first of them
  alone: Option<(TrackKind, i64)>,
  /// What V8 knows of the output that JS did not get yet
  memory: ExternalMemory,
}

impl MuxerInner {
  pub fn new(format: ContainerFormat, options: MuxerOptions) -> Result<Self> {
    if format == ContainerFormat::Mp4 && options.streaming.is_some() {
      if options.fast_start {
        return Err(failed(
          "fastStart is not compatible with streaming mode. Use fragmented: true for streaming.",
        ));
      }
      if !options.fragmented {
        return Err(failed(
          "An MP4 file can only be streamed in fragments. Use fragmented: true for streaming.",
        ));
      }
    }
    let output = match &options.streaming {
      Some(streaming) => {
        let chunk_size = streaming.buffer_capacity.unwrap_or(DEFAULT_CHUNK_SIZE);
        MuxerOutput::Streaming(chunk_size as usize)
      }
      None => MuxerOutput::Buffer,
    };
    let mut muxer = MuxerContext::new(format, output)
      .map_err(|e| failed(format!("Failed to create muxer: {e}")))?;
    Ok(Self {
      target: Target {
        format,
        fragmented: options.fragmented,
      },
      options,
      streaming: muxer.streaming_buffer(),
      muxer,
      state: MuxerState::ConfiguringTracks,
      video: None,
      audio: None,
      waiting: Waiting::default(),
      header_written: false,
      alone: None,
      memory: ExternalMemory::default(),
    })
  }

  /// The first error, if the output is beyond repair.
  fn check_alive(&self) -> Result<()> {
    match &self.state {
      MuxerState::Failed(reason) => Err(failed(reason)),
      _ => Ok(()),
    }
  }

  fn check_accepts_tracks(&self) -> Result<()> {
    self.check_alive()?;
    if self.state != MuxerState::ConfiguringTracks {
      return Err(failed("Cannot add track after muxing has started"));
    }
    Ok(())
  }

  /// Add a video track to the muxer
  pub fn add_video_track(&mut self, config: VideoTrackConfig) -> Result<()> {
    let codec_id = video_codec_id(self.target.format, &config.codec)?;
    self.check_accepts_tracks()?;
    if self.video.is_some() {
      return Err(failed("Video track already added"));
    }
    self.video = Some(VideoTrack::new(self.target, codec_id, config)?);
    Ok(())
  }

  /// Add an audio track to the muxer
  pub fn add_audio_track(&mut self, config: AudioTrackConfig) -> Result<()> {
    let codec_id = audio_codec_id(self.target.format, &config.codec)?;
    self.check_accepts_tracks()?;
    if self.audio.is_some() {
      return Err(failed("Audio track already added"));
    }
    check_audio_config(self.target.format, codec_id, &config)?;
    self.audio = Some(AudioTrack::new(self.target, codec_id, config));
    Ok(())
  }

  fn check_accepts_chunks(&self) -> Result<()> {
    self.check_alive()?;
    if self.state == MuxerState::Finalized {
      return Err(failed("Muxer is not in muxing state"));
    }
    Ok(())
  }

  /// Add an encoded video chunk to the muxer
  pub fn add_video_chunk(
    &mut self,
    chunk: &EncodedVideoChunk,
    metadata: Option<&EncodedVideoChunkMetadataJs>,
  ) -> Result<()> {
    self.check_accepts_chunks()?;
    if self.video.is_none() {
      return Err(failed("No video track added"));
    }
    let timestamp = chunk.timestamp();
    let times = ChunkTimes {
      pts: timestamp,
      dts: chunk.inner.dts_us,
      duration: chunk.duration().unwrap_or(0),
    };
    let alpha = metadata
      .and_then(|metadata| metadata.alpha_side_data.as_deref())
      .filter(|data| !data.is_empty());
    if alpha.is_some() && self.target.is_mp4() {
      return Err(failed(
        "An MP4 file cannot hold alphaSideData. Use WebM or MKV instead",
      ));
    }
    let mut packet = chunk.inner.data.to_packet().map_err(codec_error)?;
    if packet.is_empty() {
      return self.skip_empty(TrackKind::Video, timestamp);
    }
    if let Some(alpha) = alpha {
      packet
        .add_matroska_blockadditional(&block_additional(alpha))
        .map_err(codec_error)?;
    }
    if chunk.chunk_type() == EncodedVideoChunkType::Key {
      packet.set_flags(packet.flags() | pkt_flag::KEY);
    }
    self.check_wait(TrackKind::Video, timestamp)?;

    let video = self
      .video
      .as_mut()
      .ok_or_else(|| failed("No video track added"))?;
    let config = metadata.and_then(|metadata| metadata.decoder_config.as_ref());
    let step = video.step(self.target, packet, times, config)?;
    let ready = video.take(step, &mut self.muxer);
    self.write(ready)
  }

  /// Add an encoded audio chunk to the muxer
  pub fn add_audio_chunk(
    &mut self,
    chunk: &EncodedAudioChunk,
    metadata: Option<&EncodedAudioChunkMetadataJs>,
  ) -> Result<()> {
    self.check_accepts_chunks()?;
    if self.audio.is_none() {
      return Err(failed("No audio track added"));
    }
    let timestamp = chunk.timestamp();
    let times = ChunkTimes {
      pts: timestamp,
      dts: None,
      duration: chunk.duration().unwrap_or(0),
    };
    let mut packet = chunk.inner.data.to_packet().map_err(codec_error)?;
    if packet.is_empty() {
      return self.skip_empty(TrackKind::Audio, timestamp);
    }
    // Every audio packet decodes on its own, as far as containers care. OR so
    // that the flags of the packet survive.
    packet.set_flags(packet.flags() | pkt_flag::KEY);
    self.check_wait(TrackKind::Audio, timestamp)?;

    let audio = self
      .audio
      .as_mut()
      .ok_or_else(|| failed("No audio track added"))?;
    let config = metadata.and_then(|metadata| metadata.decoder_config.as_ref());
    let step = audio.step(self.target, packet, times, chunk.inner.delay_us, config)?;
    let ready = audio.take(step, &mut self.muxer);
    self.write(ready)
  }

  /// Leave out a chunk without data. There is nothing to store, and FFmpeg takes some of them for
  /// an end signal.
  fn skip_empty(&mut self, kind: TrackKind, timestamp: i64) -> Result<()> {
    let kind = kind.name();
    tracing::warn!(target: "webcodecs", "The {kind} chunk with timestamp {timestamp} is empty: left it out");
    self.state = MuxerState::Muxing;
    Ok(())
  }

  /// Refuse a chunk in a stream that cannot start, instead of collecting it.
  fn check_wait(&self, kind: TrackKind, timestamp: i64) -> Result<()> {
    if !self.is_streaming() || self.header_written {
      return Ok(());
    }
    let oldest = self
      .waiting
      .packets
      .first()
      .map_or(timestamp, |ready| ready.time);
    match self.undescribed() {
      Some(missing) if missing != kind && timestamp.saturating_sub(oldest) > MAX_WAIT => {
        Err(failed(format!(
          "The file header cannot be written, and more than {} s of media wait for it: the {} track has neither a chunk nor a description",
          MAX_WAIT / 1_000_000,
          missing.name()
        )))
      }
      _ => Ok(()),
    }
  }

  /// Write the packets that are ready, or keep them until the header can be written.
  fn write(&mut self, ready: std::result::Result<Vec<Ready>, CodecError>) -> Result<()> {
    self.state = MuxerState::Muxing;
    let ready = ready.map_err(|error| self.fail(format!("Failed to add chunk: {error}")))?;
    if self.header_written {
      return self.write_all(ready);
    }
    self.waiting.extend(ready);
    // One track may go far ahead, and the other never come. But a header that lacks a
    // description is of no use.
    let packets = &self.waiting.packets;
    let waits_long = match (packets.first(), packets.last()) {
      (Some(oldest), Some(newest)) => newest.time.saturating_sub(oldest.time) > MAX_WAIT,
      _ => false,
    };
    if self.has_first_chunks() || waits_long && self.undescribed().is_none() {
      self.start()?;
    }
    Ok(())
  }

  /// Whether a packet of every track waits.
  fn has_first_chunks(&self) -> bool {
    self
      .tracks()
      .all(|track| track.has_chunks && !track.times.is_holding())
  }

  fn tracks(&self) -> impl Iterator<Item = &Track> {
    let video = self.video.iter().map(|video| &video.track);
    video.chain(self.audio.iter().map(|audio| &audio.track))
  }

  fn tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
    let video = self.video.iter_mut().map(|video| &mut video.track);
    video.chain(self.audio.iter_mut().map(|audio| &mut audio.track))
  }

  fn track(&self, kind: TrackKind) -> Option<&Track> {
    self.tracks().find(|track| track.kind == kind)
  }

  /// The track that keeps the header from being written, if any.
  fn undescribed(&self) -> Option<TrackKind> {
    self
      .tracks()
      .find(|track| !self.target.has_late_header() && !track.is_described())
      .map(|track| track.kind)
  }

  /// Take the packets that are held back, before the header or the end is written.
  fn release(&mut self, more: bool) -> Result<Vec<Ready>> {
    let released: std::result::Result<Vec<_>, _> =
      self.tracks_mut().map(|track| track.release(more)).collect();
    // Their chunks were checked when they came
    let released =
      released.map_err(|error| self.fail(format!("Failed to order chunks: {error:?}")));
    Ok(released?.into_iter().flatten().collect())
  }

  /// Write the header, then the packets that waited for it.
  fn start(&mut self) -> Result<()> {
    // The header says when each track starts
    let released = self.release(true)?;
    self.waiting.extend(released);
    if let Err(error) = self.write_header() {
      return Err(self.fail(format!(
        "Failed to write header, which a broken codec description can cause: {error}"
      )));
    }
    let waiting = std::mem::take(&mut self.waiting);
    self.write_all(waiting.packets)
  }

  fn write_header(&mut self) -> std::result::Result<(), CodecError> {
    let target = self.target;
    let layout = match target.format {
      ContainerFormat::Mp4 if target.fragmented => Layout::FragmentedMp4 {
        // Without a stream nobody reads a fragment before the end
        timed: self.is_streaming() || self.video.is_none(),
        // A stream has no end to look for the index at, which would grow in memory
        skip_index: self.is_streaming(),
      },
      ContainerFormat::Mp4 => Layout::Mp4 {
        fast_start: self.options.fast_start,
        // A track that has no chunk so far can still start there
        before_zero: self
          .video
          .as_ref()
          .is_some_and(|video| !video.track.has_chunks)
          || self
            .waiting
            .packets
            .iter()
            .any(|ready| ready.kind == TrackKind::Video && ready.packet.pts() < 0),
      },
      ContainerFormat::WebM | ContainerFormat::Mkv => Layout::Matroska {
        live: self.options.live,
      },
    };

    let mut indexes = Vec::new();
    // When the first packet of each track is decoded, or will be
    let mut starts = Vec::new();
    let first = |kind: TrackKind| {
      let packets = self
        .waiting
        .packets
        .iter()
        .filter(move |ready| ready.kind == kind);
      packets.map(|ready| ready.packet.dts()).min()
    };
    let invalid = |error: Error| CodecError::InvalidConfig(error.reason.clone());
    if let Some(video) = &mut self.video {
      let start = match first(TrackKind::Video) {
        Some(start) => start,
        None => {
          let start = video.start_without_chunks(target).map_err(invalid)?;
          video.track.times.units(start)
        }
      };
      starts.push(start.min(0));
      indexes.push(self.muxer.add_video_stream(&video.stream_config())?);
    }
    if let Some(audio) = &mut self.audio {
      let start = match first(TrackKind::Audio) {
        Some(start) => start,
        None => {
          let start = audio.start_without_chunks(target).map_err(invalid)?;
          audio.track.times.units(start)
        }
      };
      starts.push(start.min(0));
      indexes.push(self.muxer.add_audio_stream(&audio.stream_config())?);
    }
    self.muxer.write_header(layout, &starts)?;
    self.header_written = true;

    // Matroska has no time before zero. When a packet starts earlier, all tracks move.
    let offset = |kind| self.track(kind).map_or(0, |track| track.times.offset());
    let shift = if target.is_mp4() {
      0
    } else {
      let times = self.waiting.packets.iter();
      let first = times
        .map(|ready| ready.packet.pts().saturating_add(offset(ready.kind)))
        .min();
      first.unwrap_or(0).min(0).saturating_neg()
    };
    // Matroska has no decode timestamps either, and Chromium's MSE wants blocks in order
    let audio_offset = offset(TrackKind::Audio);
    for (index, start) in indexes.into_iter().zip(starts) {
      let time_base = self.muxer.time_base(index);
      let track = self
        .tracks_mut()
        .find(|track| track.stream.is_none())
        .filter(|track| time_base == Some(track.times.time_base()))
        .ok_or_else(|| {
          CodecError::InvalidState(format!("stream {index} has the time base {time_base:?}"))
        })?;
      let is_matroska = !target.is_mp4();
      if target.fragmented {
        track.times.set_start(start);
      } else if is_matroska {
        track.times.set_start(-track.times.offset() - shift);
      }
      track.stream = Some(Stream {
        index,
        shift,
        lead: if is_matroska && track.kind == TrackKind::Video {
          audio_offset
        } else {
          0
        },
      });
    }
    Ok(())
  }

  fn write_all(&mut self, packets: Vec<Ready>) -> Result<()> {
    for Ready {
      kind,
      time,
      mut packet,
    } in packets
    {
      let stream = self.track(kind).and_then(|track| track.stream.as_ref());
      let Some(&Stream { index, shift, lead }) = stream else {
        return Err(failed("The track is not in the file"));
      };
      packet.set_stream_index(index);
      packet.set_pts(packet.pts() + shift);
      packet.set_dts(packet.dts() + shift - lead);
      let written = self.write_packet(kind, time, &mut packet);
      written.map_err(|error| self.fail(format!("Failed to write packet: {error}")))?;
    }
    Ok(())
  }

  fn write_packet(
    &mut self,
    kind: TrackKind,
    time: i64,
    packet: &mut Packet,
  ) -> std::result::Result<(), CodecError> {
    self.muxer.write_packet(packet)?;
    // FFmpeg keeps the packets of one track until the other one has some too. It has a limit, but
    // not when the other one is VP8 or VP9.
    let since = match self.alone {
      Some((track, since)) if track == kind => since,
      _ => self.alone.insert((kind, time)).1,
    };
    if time.saturating_sub(since) > MAX_WAIT {
      self.muxer.write_queued()?;
    }
    Ok(())
  }

  /// Remember why the output is beyond repair. What a streaming muxer has written can still be read.
  fn fail(&mut self, reason: String) -> Error {
    self.waiting = Waiting::default();
    self.muxer.take_buffer();
    self.state = MuxerState::Failed(reason.clone());
    failed(reason)
  }

  /// Leave out a track that nothing is known of, so that the other still makes
  /// a file. An MP4 file leaves out empty tracks by itself.
  fn drop_undescribed(&mut self) -> Result<()> {
    // One of two at most: the other has the chunks
    let Some(kind) = self.undescribed() else {
      return Ok(());
    };
    if self.waiting.packets.is_empty() {
      return Err(failed("Cannot finalize: no chunk was added"));
    }
    tracing::warn!(
      target: "webcodecs",
      "The {} track got no chunk and has no description, so the file goes without it",
      kind.name()
    );
    match kind {
      TrackKind::Video => self.video = None,
      TrackKind::Audio => self.audio = None,
    }
    Ok(())
  }

  /// Flush any buffered data
  pub fn flush(&mut self) -> Result<()> {
    self.check_alive()?;
    if self.state != MuxerState::Muxing {
      return Ok(());
    }
    if self.is_streaming() {
      let held = self.release(true)?;
      self.write(Ok(held))?;
    }
    if !self.header_written {
      // Without a stream nobody reads it before the end, and more chunks tell more
      let is_holding = self.tracks().any(|track| track.times.is_holding());
      if self.waiting.packets.is_empty() || is_holding {
        return Ok(());
      }
      if let Some(kind) = self.undescribed() {
        return Err(failed(format!(
          "Cannot write the file header yet: the {} track has neither a chunk nor a description",
          kind.name()
        )));
      }
      self.start()?;
    }
    if self.target.fragmented {
      // For the packet that starts the next fragment
      self.tracks_mut().for_each(|track| track.times.leave_room());
    }
    let last_audio = self.track(TrackKind::Audio).and_then(|track| {
      let stream = track.stream.as_ref()?;
      Some((stream.index, track.times.last()? + stream.shift))
    });
    let flushed = self.muxer.flush(last_audio);
    flushed.map_err(|error| self.fail(format!("Failed to flush: {error}")))
  }

  /// Write the end of the file. Returns the length for `take_file`.
  fn finish(&mut self) -> Result<usize> {
    self.check_alive()?;
    if self.state == MuxerState::Finalized {
      return match self.muxer.buffer_len() {
        0 => Err(failed("Muxer already finalized")),
        // There was no memory for the array
        length => Ok(length),
      };
    }
    if self.video.is_none() && self.audio.is_none() {
      return Err(failed("No tracks added to muxer"));
    }

    let held = self.release(false)?;
    if self.header_written {
      self.write_all(held)?;
    } else {
      self.waiting.extend(held);
      self.drop_undescribed()?;
      self.start()?;
    }
    if let Err(error) = self.muxer.write_trailer() {
      return Err(self.fail(format!("Failed to finalize: {error}")));
    }
    self.state = MuxerState::Finalized;
    if let Some(streaming) = &self.streaming {
      streaming.finish();
    }
    Ok(self.muxer.buffer_len())
  }

  /// Move the file into `file`, which has the length that `finish` returned.
  fn take_file(&mut self, mut file: &mut [u8]) -> Result<()> {
    if self.muxer.buffer_len() != file.len() {
      return Err(failed("Muxer already finalized"));
    }
    for block in self.muxer.take_buffer().into_iter().flatten() {
      let (now, later) = file.split_at_mut(block.len());
      now.copy_from_slice(&block);
      file = later;
    }
    Ok(())
  }

  fn streaming(&self) -> Result<&StreamingBuffer> {
    self
      .streaming
      .as_ref()
      .ok_or_else(|| failed("Not in streaming mode"))
  }

  pub fn is_streaming(&self) -> bool {
    self.streaming.is_some()
  }

  /// How many bytes `take_chunk` gives. None if there are none yet
  fn next_chunk(&self) -> Result<Option<usize>> {
    let length = self.streaming()?.next_chunk();
    if length.is_none() {
      // Nothing comes after a failure, which must not look like the end of the file
      self.check_alive()?;
    }
    Ok(length)
  }

  /// Move bytes into `chunk`, which has the length that `next_chunk` returned.
  fn take_chunk(&self, chunk: &mut [u8]) -> Result<()> {
    let streaming = self.streaming()?;
    if streaming.len() < chunk.len() {
      return Err(failed("The data was read already"));
    }
    streaming.read_exact(chunk);
    Ok(())
  }

  /// Tell V8 what a muxer keeps that nobody closes.
  fn report_memory(&mut self) {
    let written = match &self.streaming {
      Some(streaming) => streaming.len(),
      None => self.muxer.buffer_len(),
    };
    let bytes = written + self.waiting.bytes;
    self.memory.update(Keeper::Open, bytes);
  }

  /// Check if streaming is finished (EOF reached)
  pub fn is_streaming_finished(&self) -> Result<bool> {
    Ok(self.streaming()?.is_eof())
  }

  /// Get current state as string
  pub fn state_string(&self) -> &'static str {
    match self.state {
      MuxerState::ConfiguringTracks => "configuring",
      MuxerState::Muxing => "muxing",
      MuxerState::Finalized => "finalized",
      MuxerState::Failed(_) => "failed",
    }
  }
}

// ============================================================================
// The classes
// ============================================================================

/// What a muxer class holds. `None` once it is closed.
pub type SharedMuxer = Mutex<Option<MuxerInner>>;

pub fn lock_muxer(muxer: &SharedMuxer) -> Result<MutexGuard<'_, Option<MuxerInner>>> {
  muxer.lock().map_err(|_| failed("Lock poisoned"))
}

/// Run `f` on a muxer that is not closed.
pub fn with_muxer<T>(
  muxer: &SharedMuxer,
  f: impl FnOnce(&mut MuxerInner) -> Result<T>,
) -> Result<T> {
  let mut guard = lock_muxer(muxer)?;
  let muxer = guard.as_mut().ok_or_else(|| failed("Muxer is closed"))?;
  let result = f(muxer);
  muxer.report_memory();
  result
}

/// Write the end of the file and return it, or an empty array in streaming mode: read() has the rest.
/// The file is only taken once there is an array, so that finalize() can try it again.
pub fn finalize<'env>(muxer: &SharedMuxer, env: &'env Env) -> Result<Unknown<'env>> {
  let length = with_muxer(muxer, MuxerInner::finish)?;
  uint8_array_of(env, length, |file| {
    with_muxer(muxer, |muxer| muxer.take_file(file))
  })
}

/// Read what there is in streaming mode.
pub fn read<'env>(muxer: &SharedMuxer, env: &'env Env) -> Result<Option<Unknown<'env>>> {
  let Some(length) = with_muxer(muxer, |muxer| muxer.next_chunk())? else {
    return Ok(None);
  };
  uint8_array_of(env, length, |chunk| {
    with_muxer(muxer, |muxer| muxer.take_chunk(chunk))
  })
  .map(Some)
}

/// The members of a muxer class. The class itself is `struct $class { inner:
/// SharedMuxer }`, outside of the macro so that its documentation reaches
/// `index.d.ts`. The option and config types convert into the shared ones.
macro_rules! muxer_members {
  ($class:ident, $format:expr, $options:ident, $video_config:ident, $audio_config:ident) => {
    #[napi]
    impl $class {
      /// Create a muxer. Its tracks come first, then the chunks.
      #[napi(catch_unwind, constructor)]
      pub fn new(env: Env, this: This, options: Option<$options>) -> Result<Self> {
        $crate::webcodecs::webidl::check_new::<Self>(&env, &this)?;
        let inner = MuxerInner::new($format, options.unwrap_or_default().into())?;
        Ok(Self {
          inner: Mutex::new(Some(inner)),
        })
      }

      /// Add a video track to the muxer
      ///
      /// Must be called before adding any chunks.
      #[napi(catch_unwind)]
      pub fn add_video_track(&self, config: $video_config) -> Result<()> {
        with_muxer(&self.inner, |muxer| muxer.add_video_track(config.into()))
      }

      /// Add an audio track to the muxer
      ///
      /// Must be called before adding any chunks.
      #[napi(catch_unwind)]
      pub fn add_audio_track(&self, config: $audio_config) -> Result<()> {
        with_muxer(&self.inner, |muxer| muxer.add_audio_track(config.into()))
      }

      /// Add an encoded video chunk to the muxer
      ///
      /// Chunks come in decode order, as from a VideoEncoder's output callback.
      /// Pass the metadata of that callback too: the decoderConfig of the first
      /// chunk brings the codec description and the colour space.
      #[napi(catch_unwind)]
      pub fn add_video_chunk(
        &self,
        #[napi(ts_arg_type = "EncodedVideoChunk")] chunk: Instance<EncodedVideoChunk>,
        metadata: Option<EncodedVideoChunkMetadataJs>,
      ) -> Result<()> {
        with_muxer(&self.inner, |muxer| {
          muxer.add_video_chunk(&chunk, metadata.as_ref())
        })
      }

      /// Add an encoded audio chunk to the muxer
      ///
      /// The chunk and its metadata come from an AudioEncoder's output callback.
      #[napi(catch_unwind)]
      pub fn add_audio_chunk(
        &self,
        #[napi(ts_arg_type = "EncodedAudioChunk")] chunk: Instance<EncodedAudioChunk>,
        metadata: Option<EncodedAudioChunkMetadataJs>,
      ) -> Result<()> {
        with_muxer(&self.inner, |muxer| {
          muxer.add_audio_chunk(&chunk, metadata.as_ref())
        })
      }

      /// Write everything that was added so far
      ///
      /// Only needed in streaming mode, to read it at once: this ends the
      /// fragment (MP4) or cluster (WebM and Matroska), which otherwise takes
      /// about a second of media. The file header is written by then, so a
      /// track without a chunk has to have its description in the track config.
      #[napi(catch_unwind)]
      pub fn flush(&self) -> Result<()> {
        with_muxer(&self.inner, MuxerInner::flush)
      }

      /// Finalize the muxer and return the file
      ///
      /// After calling this, no more chunks can be added.
      /// In streaming mode the result is empty, and `read()` returns the rest.
      #[napi(catch_unwind, ts_return_type = "Uint8Array")]
      pub fn finalize<'env>(&self, env: &'env Env) -> Result<Unknown<'env>> {
        $crate::webcodecs::muxer_base::finalize(&self.inner, env)
      }

      /// Read available data from streaming buffer (streaming mode only)
      ///
      /// Returns available data, or null if no data is ready yet.
      /// Returns empty Uint8Array when streaming is finished. After a failure, returns what
      /// was written before it, then throws the error of the failure.
      #[napi(catch_unwind, ts_return_type = "Uint8Array | null")]
      pub fn read<'env>(&self, env: &'env Env) -> Result<Option<Unknown<'env>>> {
        $crate::webcodecs::muxer_base::read(&self.inner, env)
      }

      /// Check if muxer is in streaming mode
      #[napi(catch_unwind, getter)]
      pub fn is_streaming(&self) -> Result<bool> {
        with_muxer(&self.inner, |muxer| Ok(muxer.is_streaming()))
      }

      /// Check if streaming is finished (streaming mode only)
      #[napi(catch_unwind, getter)]
      pub fn is_finished(&self) -> Result<bool> {
        with_muxer(&self.inner, |muxer| muxer.is_streaming_finished())
      }

      /// Close the muxer and release resources
      ///
      /// This is called automatically when the muxer is garbage collected,
      /// but can be called explicitly to release resources early.
      #[napi(catch_unwind)]
      pub fn close(&self) -> Result<()> {
        *lock_muxer(&self.inner)? = None;
        Ok(())
      }

      /// The current state of the muxer: 'configuring', 'muxing', 'finalized', 'closed', or
      /// 'failed' after an error that broke the file. All methods except close() then throw
      /// this error. Other errors only refuse a chunk, and the muxer goes on.
      #[napi(catch_unwind, getter, ts_return_type = "MuxerState")]
      pub fn state(&self) -> Result<String> {
        let state = match lock_muxer(&self.inner)?.as_ref() {
          Some(muxer) => muxer.state_string(),
          None => "closed",
        };
        Ok(state.to_string())
      }
    }
  };
}

pub(crate) use muxer_members;
