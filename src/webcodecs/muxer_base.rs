//! Muxer Base - Shared implementation of the container muxers
//!
//! Mp4Muxer, WebMMuxer and MkvMuxer are the same class for different
//! containers. `muxer_members!` gives each of them its members, over the shared
//! `MuxerInner`.

use crate::codec::audio::OpusHead;
use crate::codec::decode_order::{DecodeOrder, TimeError, Timeline, TimelineRules};
use crate::codec::demuxer::StreamColor;
use crate::codec::io_buffer::StreamingBuffer;
use crate::codec::muxer::{
  AudioStreamConfig, ContainerFormat, Layout, MuxerContext, MuxerOutput, VideoStreamConfig,
};
use crate::codec::{CodecError, Packet};
use crate::ffi::avutil::av_rescale_q;
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVPixelFormat, AVRational, AVSampleFormat, pkt_flag};
use crate::webcodecs::bitstream::av1::is_av1c;
use crate::webcodecs::bitstream::codec_string::codec_of;
use crate::webcodecs::bitstream::hevc::{self, Hvcc};
use crate::webcodecs::bitstream::nal::{length_prefixed_nals, to_annexb};
use crate::webcodecs::bitstream::reorder_depth;
use crate::webcodecs::buffer_source::{BufferSourceCopy, Uint8ArrayCopy};
use crate::webcodecs::encoded_audio_chunk::EncodedAudioChunk;
use crate::webcodecs::encoded_video_chunk::{EncodedVideoChunk, EncodedVideoChunkType};
use crate::webcodecs::hevc_sample_entry::{HevcSampleEntry, Hvc1Context};
use crate::webcodecs::muxer_extradata::{
  AudioTrackParameters, adts_header_len, audio_extradata, bits_per_sample, needs_description,
  same_configuration, video_extradata,
};
use crate::webcodecs::video_frame::VideoColorSpaceInit;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard};

/// Default size of a streaming read
const DEFAULT_CHUNK_SIZE: u32 = 256 * 1024;

/// Duration of a frame that nothing tells the duration of, in microseconds
const DEFAULT_FRAME_DURATION: i64 = 33_333;

/// How much media may wait for a chunk of another track, in microseconds
const MAX_WAIT: i64 = 10_000_000;

fn failed(message: impl Into<String>) -> Error {
  Error::new(Status::GenericFailure, message.into())
}

// ============================================================================
// Shared State Types
// ============================================================================

/// Muxer state machine
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxerState {
  /// Initial state - tracks can be added
  ConfiguringTracks,
  /// Tracks configured, accepting chunks
  Muxing,
  /// Finalized - no more operations allowed
  Finalized,
}

impl MuxerState {
  /// Convert state to string representation
  fn as_str(self) -> &'static str {
    match self {
      MuxerState::ConfiguringTracks => "configuring",
      MuxerState::Muxing => "muxing",
      MuxerState::Finalized => "finalized",
    }
  }
}

// ============================================================================
// JavaScript-facing Metadata Types (shared across all muxers)
// ============================================================================

/// JavaScript-facing metadata type for video chunks
#[napi(object)]
#[derive(Default)]
pub struct EncodedVideoChunkMetadataJs {
  /// Decoder configuration from encoder
  pub decoder_config: Option<VideoDecoderConfigJs>,
  /// SVC output metadata
  pub svc: Option<SvcOutputMetadataJs>,
  /// The encoded alpha plane of a VP8 or VP9 chunk, which WebM and MKV files
  /// have next to the picture (BlockAdditions).
  #[napi(ts_type = "Uint8Array")]
  pub alpha_side_data: Option<Uint8ArrayCopy>,
}

/// JavaScript-facing decoder config type
#[napi(object)]
#[derive(Default)]
pub struct VideoDecoderConfigJs {
  /// Codec string
  pub codec: Option<String>,
  /// Codec-specific description
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<BufferSourceCopy>,
  /// Coded width
  pub coded_width: Option<u32>,
  /// Coded height
  pub coded_height: Option<u32>,
  /// Colour space, written into the container when this comes with the first chunk
  pub color_space: Option<VideoColorSpaceInit>,
}

/// JavaScript-facing SVC metadata
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct SvcOutputMetadataJs {
  /// Temporal layer ID
  pub temporal_layer_id: Option<u32>,
}

/// JavaScript-facing metadata type for audio chunks
#[napi(object)]
#[derive(Default)]
pub struct EncodedAudioChunkMetadataJs {
  /// Decoder configuration from encoder
  pub decoder_config: Option<AudioDecoderConfigJs>,
}

/// JavaScript-facing audio decoder config type
#[napi(object)]
#[derive(Default)]
pub struct AudioDecoderConfigJs {
  /// Codec string
  pub codec: Option<String>,
  /// Sample rate
  pub sample_rate: Option<u32>,
  /// Number of channels
  pub number_of_channels: Option<u32>,
  /// Codec-specific description
  #[napi(ts_type = "AllowSharedBufferSource")]
  pub description: Option<BufferSourceCopy>,
}

// ============================================================================
// Streaming Options
// ============================================================================

/// Streaming mode options for muxers
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct StreamingMuxerOptions {
  /// Maximum bytes returned by each streaming read (default: 256KB).
  /// Muxer writes are queued without blocking the JavaScript consumer.
  pub buffer_capacity: Option<u32>,
}

// ============================================================================
// Codecs of the containers
// ============================================================================

/// Parse the codec string of a video track that `format` can hold.
pub fn video_codec_id(format: ContainerFormat, codec: &str) -> Result<AVCodecID> {
  let codec_id = codec_of(codec).ok_or_else(|| failed(format!("Invalid codec string: {codec}")))?;
  match (format, codec_id) {
    (ContainerFormat::Mp4, AVCodecID::H264 | AVCodecID::Hevc | AVCodecID::Av1)
    | (ContainerFormat::WebM, AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1)
    | (ContainerFormat::Mkv, _) => Ok(codec_id),
    (ContainerFormat::Mp4, AVCodecID::Vp8 | AVCodecID::Vp9) => Err(failed(format!(
      "VP8/VP9 are not supported in MP4 container. Use WebM or MKV instead: {codec}"
    ))),
    (ContainerFormat::Mp4, _) => Err(failed(format!("Unsupported video codec for MP4: {codec}"))),
    (ContainerFormat::WebM, _) => Err(failed(format!(
      "Unsupported WebM video codec: {codec}. WebM supports VP8, VP9, and AV1."
    ))),
  }
}

/// Parse the codec string of an audio track that `format` can hold.
pub fn audio_codec_id(format: ContainerFormat, codec: &str) -> Result<AVCodecID> {
  let codec_id = match codec.to_lowercase().as_str() {
    // MPEG-4 names for MPEG-2 and MPEG-1 audio layer 3
    "mp4a.69" | "mp4a.6b" => Some(AVCodecID::Mp3),
    "aac" => Some(AVCodecID::Aac),
    codec if codec.starts_with("mp4a") => Some(AVCodecID::Aac),
    codec if codec.starts_with("mp3") => Some(AVCodecID::Mp3),
    "opus" => Some(AVCodecID::Opus),
    "flac" => Some(AVCodecID::Flac),
    "vorbis" => Some(AVCodecID::Vorbis),
    "alac" => Some(AVCodecID::Alac),
    "ac3" | "ac-3" => Some(AVCodecID::Ac3),
    "pcm-u8" => Some(AVCodecID::PcmU8),
    "pcm" | "pcm-s16" => Some(AVCodecID::PcmS16le),
    "pcm-s24" => Some(AVCodecID::PcmS24le),
    "pcm-s32" => Some(AVCodecID::PcmS32le),
    "pcm-f32" => Some(AVCodecID::PcmF32le),
    _ => None,
  };
  match (format, codec_id) {
    (
      ContainerFormat::Mp4,
      Some(codec_id @ (AVCodecID::Aac | AVCodecID::Opus | AVCodecID::Mp3 | AVCodecID::Flac)),
    )
    | (ContainerFormat::WebM, Some(codec_id @ (AVCodecID::Opus | AVCodecID::Vorbis)))
    | (ContainerFormat::Mkv, Some(codec_id)) => Ok(codec_id),
    (ContainerFormat::Mp4, Some(AVCodecID::Vorbis)) => Err(failed(
      "Vorbis is not supported in MP4 container. Use WebM or MKV instead",
    )),
    (ContainerFormat::Mp4, _) if codec.to_lowercase().starts_with("pcm") => Err(failed(
      "PCM audio is not supported in MP4 container. Use MKV or WAV instead",
    )),
    (ContainerFormat::Mp4, _) => Err(failed(format!("Unsupported audio codec for MP4: {codec}"))),
    (ContainerFormat::WebM, _) => Err(failed(format!(
      "Unsupported WebM audio codec: {codec}. WebM supports Opus and Vorbis."
    ))),
    (ContainerFormat::Mkv, None) => Err(failed(format!("Unsupported audio codec: {codec}"))),
  }
}

/// Samples in a packet, for the codecs where it is known up front
fn audio_frame_size(codec_id: AVCodecID) -> Option<u32> {
  match codec_id {
    AVCodecID::Aac => Some(1024),
    AVCodecID::Opus => Some(960), // 20ms at 48kHz
    AVCodecID::Mp3 => Some(1152),
    AVCodecID::Ac3 => Some(1536),
    _ => None,
  }
}

/// How the samples of a decoder for this codec look. Only PCM is stored that way.
fn sample_format(codec_id: AVCodecID) -> AVSampleFormat {
  match codec_id {
    AVCodecID::PcmU8 => AVSampleFormat::U8,
    AVCodecID::PcmS16le => AVSampleFormat::S16,
    AVCodecID::PcmS24le | AVCodecID::PcmS32le => AVSampleFormat::S32,
    AVCodecID::PcmF32le => AVSampleFormat::Flt,
    _ => AVSampleFormat::Fltp,
  }
}

// ============================================================================
// Tracks
// ============================================================================

/// Options of a muxer, from the options of any of the classes
#[derive(Default)]
pub struct MuxerOptions {
  /// MP4: put the `moov` atom before the media data
  pub fast_start: bool,
  /// MP4: write fragments
  pub fragmented: bool,
  /// WebM and Matroska: write without seeking back
  pub live: bool,
  /// Stream the output instead of returning it from `finalize()`
  pub streaming: Option<StreamingMuxerOptions>,
}

/// Configuration of a video track, from the configuration of any of the classes
pub struct VideoTrackConfig {
  pub codec: String,
  pub width: u32,
  pub height: u32,
  pub framerate: Option<f64>,
  pub description: Option<BufferSourceCopy>,
  /// Whether the chunks carry an alpha channel (VP8 and VP9)
  pub alpha: bool,
  /// HEVC sample-entry override (MP4 only)
  pub hevc_sample_entry: HevcSampleEntry,
}

/// Configuration of an audio track, from the configuration of any of the classes
pub struct AudioTrackConfig {
  pub codec: String,
  pub sample_rate: u32,
  pub number_of_channels: u32,
  pub description: Option<BufferSourceCopy>,
}

/// The bytes of a description. An empty one counts as none.
fn description_bytes(description: Option<&BufferSourceCopy>) -> Option<&[u8]> {
  description.map(|data| &data[..]).filter(|d| !d.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackKind {
  Video,
  Audio,
}

impl TrackKind {
  fn name(self) -> &'static str {
    match self {
      Self::Video => "video",
      Self::Audio => "audio",
    }
  }
}

/// The file that a muxer writes
#[derive(Clone, Copy)]
struct Target {
  format: ContainerFormat,
  fragmented: bool,
}

impl Target {
  /// Whether the track headers are written last. Such a file can also hold
  /// several descriptions of a track.
  fn has_late_header(self) -> bool {
    self.format == ContainerFormat::Mp4 && !self.fragmented
  }

  /// The timestamp for a picture. In a file with an edit list, FFmpeg's demuxer leaves out one
  /// that starts before zero and shows the next one at zero already, so the whole track is early.
  /// When a picture is on screen at zero, it starts there. Times that are less than a millisecond
  /// apart are taken for the same.
  fn picture_start(self, timestamp: i64, duration: i64) -> i64 {
    let is_on_screen = timestamp > -1_000 || timestamp.saturating_add(duration) > 1_000;
    if timestamp < 0 && is_on_screen && self.has_late_header() {
      0
    } else {
      timestamp
    }
  }

  fn name(self) -> String {
    let fragmented = if self.fragmented { "fragmented " } else { "" };
    format!("{fragmented}{}", self.format.name())
  }
}

/// Convert microseconds to units of `time_base`.
fn from_microseconds(time: i64, time_base: AVRational) -> i64 {
  // SAFETY: only computes
  unsafe { av_rescale_q(time, AVRational::MICROSECONDS, time_base) }
}

/// Where the packets of a track go, once the header is written
struct TrackOutput {
  stream_index: i32,
  time_base: AVRational,
  timeline: Timeline,
  /// Time that the container adds to all timestamps, in microseconds. They are rounded after that.
  offset: i64,
  /// Time in units of the stream by which decode timestamps are given to FFmpeg too early. It puts
  /// the packets of all tracks in the order of these, but does not see what the container adds to
  /// those of another one.
  lead: i64,
  /// Duration of a packet that does not tell it, in units of the stream. `None` when the
  /// container can do without.
  default_duration: Option<i64>,
}

impl TrackOutput {
  /// `start`: the earliest decode timestamp that the file header leaves room for.
  /// `usual_duration`: that of most packets, in microseconds
  fn new(
    target: Target,
    stream_index: i32,
    time_base: AVRational,
    start: i64,
    offset: i64,
    usual_duration: i64,
  ) -> Self {
    let is_mp4 = target.format == ContainerFormat::Mp4;
    let rules = TimelineRules {
      min_step: is_mp4.into(),
      // FFmpeg's MP4 muxer makes up a time when it is longer
      max_step: if is_mp4 { i32::MAX.into() } else { i64::MAX },
      earliest: if target.fragmented {
        from_microseconds(start, time_base)
      } else {
        i64::MIN + 1
      },
      tolerance: from_microseconds(1_000, time_base).max(1),
    };
    Self {
      stream_index,
      time_base,
      timeline: Timeline::new(rules),
      offset,
      lead: 0,
      default_duration: is_mp4.then(|| from_microseconds(usual_duration, time_base)),
    }
  }

  /// Convert the times of a packet from microseconds to those of the stream.
  fn fit(&mut self, packet: &mut Packet) -> std::result::Result<(), TimeError> {
    let units = |time| from_microseconds(time, self.time_base);
    let convert = |time: i64| units(time.saturating_add(self.offset)) - units(self.offset);
    let last = self.timeline.last();
    let (pts, dts) = self
      .timeline
      .fit(convert(packet.pts()), convert(packet.dts()))?;
    let duration = match (packet.duration(), &mut self.default_duration) {
      (0, Some(default)) => {
        // As long as the last one
        *default = last.map_or(*default, |last| dts - last);
        *default
      }
      (duration, _) => units(duration),
    };
    packet.set_pts(pts);
    packet.set_dts(dts - self.lead);
    packet.set_duration(duration);
    packet.set_stream_index(self.stream_index);
    Ok(())
  }
}

/// What video and audio tracks have in common
struct Track {
  codec_id: AVCodecID,
  /// The description of the track config
  description: Option<Vec<u8>>,
  /// The last description that came with a chunk
  announced: Option<Vec<u8>>,
  /// The description in use, in FFmpeg's form. Known from the first chunk on.
  extradata: Option<Vec<u8>>,
  /// The first description that was in use, which goes into the header
  first_extradata: Option<Vec<u8>>,
  has_chunks: bool,
  output: Option<TrackOutput>,
}

impl Track {
  fn new(codec_id: AVCodecID, description: Option<&BufferSourceCopy>) -> Self {
    Self {
      codec_id,
      description: description_bytes(description).map(<[u8]>::to_vec),
      announced: None,
      extradata: None,
      first_extradata: None,
      has_chunks: false,
      output: None,
    }
  }

  /// Whether a header can be written before this track has a chunk.
  fn is_described(&self) -> bool {
    self.has_chunks || self.description.is_some() || !needs_description(self.codec_id)
  }

  /// The description that comes with a chunk. A demuxer or an encoder marks a
  /// change of it on the packet.
  fn given_description(
    &self,
    config: Option<&BufferSourceCopy>,
    packet: &Packet,
  ) -> Option<Vec<u8>> {
    let on_packet = || {
      // An AV1 encoder leaves the bare sequence header there, which the picture
      // starts with anyway
      let is_record = |data: &&[u8]| self.codec_id != AVCodecID::Av1 || is_av1c(data);
      packet.new_extradata().filter(is_record)
    };
    description_bytes(config)
      .or_else(on_packet)
      .map(<[u8]>::to_vec)
  }

  /// The description to start with, when `given` comes with the first chunk.
  fn first_description<'a>(&'a self, given: Option<&'a [u8]>) -> Option<&'a [u8]> {
    if let (Some(description), Some(given)) = (self.description.as_deref(), given)
      && description != given
    {
      tracing::warn!(
        target: "webcodecs",
        "The first chunk comes with another description than the track config, which is the one in use"
      );
    }
    self.description.as_deref().or(given)
  }

  /// Use `extradata` from the start.
  fn start_with(&mut self, extradata: Option<Vec<u8>>) {
    self.first_extradata = ffmpeg_extradata(self.codec_id, extradata.as_deref());
    self.extradata = extradata;
  }

  /// Use `new`, the description that is right from the chunk in `packet` on.
  fn adopt(
    &mut self,
    target: Target,
    muxer: &mut MuxerContext,
    packet: &mut Packet,
    new: Option<Vec<u8>>,
  ) -> Result<()> {
    let is_same = if self.has_chunks {
      same_configuration(self.codec_id, self.extradata.as_deref(), new.as_deref())
    } else {
      self.extradata == new
    };
    if is_same {
      return Ok(());
    }
    let extradata = ffmpeg_extradata(self.codec_id, new.as_deref());
    self.announce_extradata(
      target,
      muxer,
      packet,
      extradata.as_deref().unwrap_or_default(),
    )?;
    if self.has_chunks {
      self.extradata = new;
    } else {
      self.start_with(new);
    }
    Ok(())
  }

  /// Tell FFmpeg of new extradata, unless it goes into a header that is still to be written.
  fn announce_extradata(
    &self,
    target: Target,
    muxer: &mut MuxerContext,
    packet: &mut Packet,
    extradata: &[u8],
  ) -> Result<()> {
    match (&self.output, self.has_chunks) {
      // For the header, which is not written yet
      (None, false) => {}
      (Some(output), false) if target.has_late_header() => muxer
        .set_extradata(output.stream_index, extradata)
        .map_err(codec_error)?,
      (Some(_), false) => {
        return Err(failed(
          "The file header was written before the first chunk of this track. Pass its description in the track config",
        ));
      }
      (_, true) if target.has_late_header() => {
        packet.set_new_extradata(extradata).map_err(codec_error)?
      }
      (_, true) => {
        return Err(failed(format!(
          "The codec description changed mid-stream, which a {} file cannot represent",
          target.name()
        )));
      }
    }
    Ok(())
  }
}

/// The hvcC record of a stream with an alpha layer: the size of its lengths,
/// and its parameter sets in Annex B form. From a record FFmpeg takes only the
/// sets of the picture, from Annex B also those of the alpha layer. The chunks
/// then have to be Annex B too.
fn layered_hvcc(codec_id: AVCodecID, extradata: Option<&[u8]>) -> Option<(u8, Vec<u8>)> {
  if codec_id != AVCodecID::Hevc {
    return None;
  }
  let hvcc = Hvcc::parse(extradata?)?;
  let sets: Vec<_> = hvcc.parameter_sets().collect();
  let has_layers = sets.iter().any(|set| hevc::layer(set) != 0);
  has_layers.then(|| (hvcc.length_size, to_annexb(&sets)))
}

/// Extradata in the form that FFmpeg needs.
fn ffmpeg_extradata(codec_id: AVCodecID, extradata: Option<&[u8]>) -> Option<Vec<u8>> {
  match layered_hvcc(codec_id, extradata) {
    Some((_, sets)) => Some(sets),
    None => extradata.map(<[u8]>::to_vec),
  }
}

struct VideoTrack {
  track: Track,
  width: u32,
  height: u32,
  /// As given: `None` means that nobody knows it
  framerate: Option<f64>,
  alpha: bool,
  sample_entry: HevcSampleEntry,
  /// 'hvc1' forbids parameter sets in the samples. `None` when 'hev1' is in use.
  hvc1: Option<Hvc1Context>,
  color: StreamColor,
  /// Duration of the first chunk
  first_duration: Option<i64>,
  order: DecodeOrder,
}

impl VideoTrack {
  /// Whether chunks may come in another order than they are shown in.
  fn reorders(codec_id: AVCodecID) -> bool {
    // VP8, VP9 and AV1 code every shown picture in its place
    !matches!(codec_id, AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1)
  }

  /// Check a chunk and make `packet` fit the track. Changes the track only
  /// when it succeeds, so a refused chunk leaves no trace.
  fn accept(
    &mut self,
    target: Target,
    muxer: &mut MuxerContext,
    packet: &mut Packet,
    config: Option<&VideoDecoderConfigJs>,
  ) -> Result<()> {
    let given = self
      .track
      .given_description(config.and_then(|c| c.description.as_ref()), packet);

    let hvc1 = self.hvc1_for(target, given.as_deref())?;
    if let Some(hvc1) = hvc1.as_ref().or(self.hvc1.as_ref())
      && let Some(stripped) = hvc1.strip(packet.as_slice()).map_err(failed)?
    {
      *packet = packet.with_data(&stripped).map_err(codec_error)?;
    }

    if !self.track.has_chunks {
      let description = self.track.first_description(given.as_deref());
      let extradata =
        video_extradata(self.track.codec_id, description, packet.as_slice()).map_err(failed)?;
      self.track.adopt(target, muxer, packet, extradata)?;
      if hvc1.is_some() {
        self.hvc1 = hvc1;
      }
      if let Some(color) = config.and_then(|c| c.color_space.as_ref()) {
        self.color = StreamColor::from_webcodecs(color);
      }
      self.order.declare_depth(self.reorder_depth());
    } else if given.is_some() && given != self.track.announced {
      let extradata = video_extradata(self.track.codec_id, given.as_deref(), packet.as_slice())
        .map_err(failed)?;
      self.track.adopt(target, muxer, packet, extradata)?;
      self.order.declare_depth(self.reorder_depth());
    }
    self.track.announced = given.or(self.track.announced.take());
    if let Some((length_size, _)) =
      layered_hvcc(self.track.codec_id, self.track.extradata.as_deref())
    {
      let nals = length_prefixed_nals(packet.as_slice(), length_size).ok_or_else(|| {
        failed("The HEVC chunk does not consist of NAL units with the length size of its hvcC")
      })?;
      *packet = packet.with_data(&to_annexb(&nals)).map_err(codec_error)?;
    }
    Ok(())
  }

  /// Settle the sample entry for a chunk that comes with the description
  /// `given`: `Some` when this chunk makes it 'hvc1'.
  fn hvc1_for(&self, target: Target, given: Option<&[u8]>) -> Result<Option<Hvc1Context>> {
    if target.format != ContainerFormat::Mp4 || self.track.codec_id != AVCodecID::Hevc {
      return Ok(None);
    }
    if self.hvc1.is_some() {
      let current = if self.track.has_chunks {
        self.track.extradata.as_deref()
      } else {
        self.track.description.as_deref()
      };
      return if given.is_none() || given == current {
        Ok(None)
      } else {
        Err(failed(
          "HEVC description changed mid-stream, which the 'hvc1' sample entry cannot represent",
        ))
      };
    }
    // Later is too late: the header or the earlier samples say 'hev1'
    let is_open =
      !self.track.has_chunks && self.track.output.is_none() && self.track.description.is_none();
    if let Some(hvcc) = given.filter(|_| is_open) {
      return Hvc1Context::select(self.sample_entry, hvcc).map_err(failed);
    }
    if self.sample_entry == HevcSampleEntry::Hvc1 {
      return Err(failed(
        "hvc1 sample entry requested but neither the track nor its first chunk has a description",
      ));
    }
    Ok(None)
  }

  /// How many pictures can come before one that is shown earlier, if the stream says it.
  fn reorder_depth(&self) -> Option<u8> {
    if Self::reorders(self.track.codec_id) {
      reorder_depth(self.track.codec_id, self.track.extradata.as_deref()?)
    } else {
      Some(0)
    }
  }

  /// The decode timestamp to expect of a first chunk that is shown at zero.
  fn expected_start(&self) -> i64 {
    let duration = match self.duration_of_framerate() {
      0 => DEFAULT_FRAME_DURATION,
      duration => duration,
    };
    -i64::from(self.reorder_depth().unwrap_or(0)) * duration
  }

  /// The frame rate of the track config, if it can be used.
  fn known_framerate(&self) -> Option<AVRational> {
    self
      .framerate
      .filter(|rate| (1.0..=1_000_000.0).contains(rate))
      .map(rational_framerate)
  }

  /// Duration in microseconds of a frame, or 0 if nobody said.
  fn duration_of_framerate(&self) -> i64 {
    self.known_framerate().map_or(0, |rate| {
      let (num, den) = (i64::from(rate.num), i64::from(rate.den));
      (1_000_000 * den + num / 2) / num
    })
  }

  fn stream_config(&self) -> VideoStreamConfig {
    // Matroska readers take the frame duration from it, so a guess is worse
    // than nothing
    let frame_rate = match (self.known_framerate(), self.first_duration) {
      (Some(rate), _) => Some(rate),
      (None, Some(duration @ 1..=10_000_000)) => Some(AVRational::new(1_000_000, duration as i32)),
      _ => None,
    };
    VideoStreamConfig {
      codec_id: self.track.codec_id,
      width: self.width,
      height: self.height,
      pixel_format: if self.alpha {
        AVPixelFormat::Yuva420p
      } else {
        AVPixelFormat::Yuv420p
      },
      time_base: self
        .known_framerate()
        .map_or(AVRational::MICROSECONDS, video_time_base),
      frame_rate,
      color: self.color,
      extradata: self.track.first_extradata.clone(),
      codec_tag: self.hvc1.is_some().then_some(*b"hvc1"),
    }
  }
}

/// The exact rate that `rate` stands for: NTSC rates are 1000/1001 of a whole one.
fn rational_framerate(rate: f64) -> AVRational {
  let whole = rate.round();
  if rate == whole {
    AVRational::new(whole as i32, 1)
  } else if (whole * 1000.0 / 1001.0 - rate).abs() < 0.005 {
    AVRational::new(whole as i32 * 1000, 1001)
  } else {
    AVRational::new((rate * 1000.0).round() as i32, 1000)
  }
}

/// A time base in which frames of this rate start on whole ticks, and other times come out a few
/// microseconds off at most. Finer ones would keep the rounding of timestamps to microseconds.
fn video_time_base(rate: AVRational) -> AVRational {
  let mut timescale = rate.num;
  while timescale <= 200_000 {
    timescale *= 2;
  }
  AVRational::new(1, timescale)
}

struct AudioTrack {
  track: Track,
  codec: String,
  sample_rate: u32,
  channels: u32,
  /// Microseconds by which the sound comes later than the timestamp of a chunk that does not say
  /// it itself
  delay: i64,
  /// Microseconds at the start that come from the encoder's delay, and are not to be heard
  priming: i64,
}

impl AudioTrack {
  /// Settle from the first chunk what its timestamps mean. An encoder gives a chunk the timestamp
  /// of its input, but its sound comes later by the encoder's delay. Files have the time of the
  /// sound, and say how much is to be skipped, so that it plays together with the pictures.
  fn start_timing(&mut self, timestamp: i64, delay: Option<i64>) {
    let pre_skip = self.pre_skip();
    // Timestamps before zero are those of a file already
    self.delay = delay.unwrap_or(if timestamp < 0 { 0 } else { pre_skip });
    self.priming = match (pre_skip, self.delay) {
      (0, 0) => timestamp.min(0).saturating_neg(),
      (0, delay) => delay,
      _ => pre_skip,
    };
  }

  /// Microseconds that the description of an Opus track says to skip at the start.
  fn pre_skip(&self) -> i64 {
    let extradata = self.track.extradata.as_deref().unwrap_or_default();
    let is_opus = self.track.codec_id == AVCodecID::Opus;
    is_opus
      .then(|| OpusHead::parse(extradata))
      .flatten()
      .map_or(0, |head| i64::from(head.pre_skip) * 1_000_000 / 48_000)
  }

  /// How long most packets are, in microseconds.
  fn usual_duration(&self) -> i64 {
    // Opus counts at 48 kHz whatever the track says
    let rate = match self.track.codec_id {
      AVCodecID::Opus => 48_000,
      _ => self.sample_rate,
    };
    audio_frame_size(self.track.codec_id).map_or(20_000, |samples| {
      i64::from(samples) * 1_000_000 / i64::from(rate)
    })
  }

  /// The timestamp to expect of a first chunk whose sound starts at zero.
  fn expected_start(&self) -> i64 {
    // The usual delay of the encoders for a codec
    let samples = match self.track.codec_id {
      AVCodecID::Aac => 1024,
      AVCodecID::Mp3 => 1105,
      _ => 0,
    };
    -(samples * 1_000_000 / i64::from(self.sample_rate)).max(self.priming)
  }

  fn extradata(
    &self,
    description: Option<&[u8]>,
    first_chunk: Option<&[u8]>,
    delay: Option<i64>,
  ) -> std::result::Result<Option<Vec<u8>>, String> {
    let pre_skip = delay.unwrap_or(0) * 48_000 / 1_000_000;
    let parameters = AudioTrackParameters {
      codec_id: self.track.codec_id,
      codec: &self.codec,
      sample_rate: self.sample_rate,
      channels: self.channels,
      pre_skip: u16::try_from(pre_skip).unwrap_or(0),
    };
    audio_extradata(&parameters, description, first_chunk)
  }

  /// See `VideoTrack::accept`.
  fn accept(
    &mut self,
    target: Target,
    muxer: &mut MuxerContext,
    packet: &mut Packet,
    delay: Option<i64>,
    config: Option<&AudioDecoderConfigJs>,
  ) -> Result<()> {
    let given = self
      .track
      .given_description(config.and_then(|c| c.description.as_ref()), packet);
    if !self.track.has_chunks {
      let description = self.track.first_description(given.as_deref());
      let extradata = self
        .extradata(description, Some(packet.as_slice()), delay)
        .map_err(failed)?;
      self.track.adopt(target, muxer, packet, extradata)?;
    } else if given.is_some() && given != self.track.announced {
      let extradata = self
        .extradata(given.as_deref(), None, delay)
        .map_err(failed)?;
      self.track.adopt(target, muxer, packet, extradata)?;
    }
    self.track.announced = given.or(self.track.announced.take());
    // Containers store the bare AAC frame
    if self.track.codec_id == AVCodecID::Aac
      && let Some(header_len) = adts_header_len(packet.as_slice())
    {
      *packet = packet
        .with_data(&packet.as_slice()[header_len..])
        .map_err(codec_error)?;
    }
    Ok(())
  }

  fn stream_config(&self) -> AudioStreamConfig {
    let sample_time = AVRational::new(1, self.sample_rate as i32);
    AudioStreamConfig {
      codec_id: self.track.codec_id,
      sample_rate: self.sample_rate,
      channels: self.channels,
      sample_format: sample_format(self.track.codec_id),
      frame_size: audio_frame_size(self.track.codec_id),
      extradata: self.track.first_extradata.clone(),
      // More than FFmpeg can note is no delay of an encoder
      priming: u32::try_from(from_microseconds(self.priming, sample_time))
        .ok()
        .filter(|&samples| samples <= i32::MAX as u32)
        .unwrap_or(0),
      bits_per_sample: bits_per_sample(self.track.codec_id, self.track.first_extradata.as_deref()),
    }
  }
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

fn codec_error(error: CodecError) -> Error {
  failed(error.to_string())
}

/// Why the chunk of a track with this timestamp cannot be written.
fn time_error(kind: TrackKind, timestamp: i64, error: TimeError) -> Error {
  let kind = kind.name();
  failed(match error {
    TimeError::GoesBack => format!(
      "The {kind} chunk with timestamp {timestamp} is shown before others that were written already. Chunks have to come in decode order, and their description has to say how far pictures are reordered"
    ),
    TimeError::Gap => format!(
      "The {kind} chunk with timestamp {timestamp} comes too long after the last one for the time scale of the MP4 track. It is coarser when the track config has a framerate"
    ),
  })
}

// ============================================================================
// MuxerInner - Shared muxer implementation
// ============================================================================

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
  /// Packets that came before the header could be written, with their times in
  /// microseconds. The header needs the first chunk of every track: it brings
  /// the description, and shows how the track starts.
  waiting: Vec<(TrackKind, Packet)>,
  header_written: bool,
  /// The track that got the last packets, and the time of the first of them
  alone: Option<(TrackKind, i64)>,
  /// Why the output is beyond repair
  broken: Option<String>,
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
      waiting: Vec::new(),
      header_written: false,
      alone: None,
      broken: None,
    })
  }

  fn check_accepts_tracks(&self) -> Result<()> {
    if self.state != MuxerState::ConfiguringTracks {
      return Err(failed("Cannot add track after muxing has started"));
    }
    Ok(())
  }

  /// Add a video track to the muxer
  pub fn add_video_track(&mut self, config: VideoTrackConfig) -> Result<()> {
    let codec_id = video_codec_id(self.target.format, &config.codec)?;
    if config.hevc_sample_entry != HevcSampleEntry::Auto && codec_id != AVCodecID::Hevc {
      return Err(failed(
        "sampleEntry is only supported for HEVC video tracks",
      ));
    }
    self.check_accepts_tracks()?;
    if self.video.is_some() {
      return Err(failed("Video track already added"));
    }
    // Sample entries of MP4 have 16 bits for it
    let limit = if self.target.format == ContainerFormat::Mp4 {
      u16::MAX.into()
    } else {
      i32::MAX as u32
    };
    let is_size = |size| (1..=limit).contains(&size);
    if !is_size(config.width) || !is_size(config.height) {
      return Err(failed(format!(
        "Invalid video track size: {}x{}",
        config.width, config.height
      )));
    }

    let description = description_bytes(config.description.as_ref());
    let hvc1 = match description {
      Some(hvcc) if self.target.format == ContainerFormat::Mp4 && codec_id == AVCodecID::Hevc => {
        Hvc1Context::select(config.hevc_sample_entry, hvcc)
          .map_err(|e| failed(format!("Failed to add video stream: {e}")))?
      }
      _ => None,
    };
    self.video = Some(VideoTrack {
      track: Track::new(codec_id, config.description.as_ref()),
      width: config.width,
      height: config.height,
      framerate: config.framerate,
      alpha: config.alpha && matches!(codec_id, AVCodecID::Vp8 | AVCodecID::Vp9),
      sample_entry: config.hevc_sample_entry,
      hvc1,
      color: StreamColor::default(),
      first_duration: None,
      order: DecodeOrder::default(),
    });
    Ok(())
  }

  /// Add an audio track to the muxer
  pub fn add_audio_track(&mut self, config: AudioTrackConfig) -> Result<()> {
    let codec_id = audio_codec_id(self.target.format, &config.codec)?;
    self.check_accepts_tracks()?;
    if self.audio.is_some() {
      return Err(failed("Audio track already added"));
    }
    if !(1..=i32::MAX as u32).contains(&config.sample_rate) {
      return Err(failed(format!(
        "Invalid sample rate: {}",
        config.sample_rate
      )));
    }
    if !(1..=255).contains(&config.number_of_channels) {
      return Err(failed(format!(
        "Invalid number of channels: {}",
        config.number_of_channels
      )));
    }
    self.audio = Some(AudioTrack {
      track: Track::new(codec_id, config.description.as_ref()),
      codec: config.codec,
      sample_rate: config.sample_rate,
      channels: config.number_of_channels,
      delay: 0,
      priming: 0,
    });
    Ok(())
  }

  fn check_accepts_chunks(&self) -> Result<()> {
    if let Some(reason) = &self.broken {
      return Err(failed(reason));
    }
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
    let video = self
      .video
      .as_mut()
      .ok_or_else(|| failed("No video track added"))?;

    let timestamp = chunk.timestamp()?;
    let duration = chunk.duration()?;
    // Chunks from an encoder or a demuxer know when they are decoded. The time
    // is relative to the encoder's own presentation time.
    let dts = match (chunk.dts()?, chunk.original_pts()?) {
      _ if !VideoTrack::reorders(video.track.codec_id) => AV_NOPTS_VALUE,
      (Some(dts), Some(pts)) => dts.saturating_add(timestamp.saturating_sub(pts)),
      (Some(dts), None) => dts,
      (None, _) => AV_NOPTS_VALUE,
    };
    let alpha = metadata
      .and_then(|m| m.alpha_side_data.as_ref())
      .map(|data| &data[..])
      .filter(|data| !data.is_empty());
    if alpha.is_some() && self.target.format == ContainerFormat::Mp4 {
      return Err(failed(
        "An MP4 file cannot hold alphaSideData. Use WebM or MKV instead",
      ));
    }

    let mut packet = chunk.get_packet_for_muxing()?;
    video.accept(
      self.target,
      &mut self.muxer,
      &mut packet,
      metadata.and_then(|m| m.decoder_config.as_ref()),
    )?;
    if let Some(alpha) = alpha {
      packet
        .add_matroska_blockadditional(&block_additional(alpha))
        .map_err(codec_error)?;
    }
    packet.set_dts(dts);
    packet.set_duration(duration.unwrap_or_else(|| video.duration_of_framerate()));
    packet.set_pts(self.target.picture_start(timestamp, packet.duration()));
    if chunk.chunk_type()? == EncodedVideoChunkType::Key {
      packet.set_flags(packet.flags() | pkt_flag::KEY);
    }
    if !video.track.has_chunks {
      video.track.has_chunks = true;
      video.first_duration = duration;
      video.alpha |= packet.get_matroska_blockadditional().is_some();
    }
    self.state = MuxerState::Muxing;
    let ready = video.order.push(packet);
    self.write_video(ready)
  }

  /// Add an encoded audio chunk to the muxer
  pub fn add_audio_chunk(
    &mut self,
    chunk: &EncodedAudioChunk,
    metadata: Option<&EncodedAudioChunkMetadataJs>,
  ) -> Result<()> {
    self.check_accepts_chunks()?;
    let audio = self
      .audio
      .as_mut()
      .ok_or_else(|| failed("No audio track added"))?;

    let timestamp = chunk.timestamp()?;
    let duration = chunk.duration()?;
    let delay = chunk.delay()?;
    let mut packet = chunk.get_packet_for_muxing()?;
    audio.accept(
      self.target,
      &mut self.muxer,
      &mut packet,
      delay,
      metadata.and_then(|m| m.decoder_config.as_ref()),
    )?;
    if !audio.track.has_chunks {
      audio.track.has_chunks = true;
      audio.start_timing(timestamp, delay);
    }
    let timestamp = timestamp.saturating_sub(delay.unwrap_or(audio.delay));
    packet.set_pts(timestamp);
    packet.set_dts(timestamp);
    packet.set_duration(duration.unwrap_or(0));
    // Every audio packet decodes on its own, as far as containers care. OR so
    // that the flags of the packet survive.
    packet.set_flags(packet.flags() | pkt_flag::KEY);
    self.state = MuxerState::Muxing;
    self.write(TrackKind::Audio, packet)
  }

  /// Write packets. One that fails does not keep back the others.
  fn write_all(&mut self, packets: impl IntoIterator<Item = (TrackKind, Packet)>) -> Result<()> {
    let mut result = Ok(());
    for (kind, packet) in packets {
      result = result.and(self.write(kind, packet));
    }
    result
  }

  /// Write a packet, or keep it until the header can be written.
  fn write(&mut self, kind: TrackKind, packet: Packet) -> Result<()> {
    if self.header_written {
      return self.write_now(kind, packet);
    }
    // One track may go far ahead, and the other never come
    let newest = packet.pts();
    let oldest = self.waiting.first().map_or(newest, |(_, p)| p.pts());
    let waits_long = newest.saturating_sub(oldest) > MAX_WAIT;
    // But a header that lacks a description is of no use
    let undescribed = self
      .undescribed()
      .filter(|_| waits_long && !self.target.has_late_header());
    if let (Some(missing), true) = (undescribed, self.is_streaming()) {
      return Err(failed(format!(
        "The file header cannot be written, and more than {} s of media wait for it: the {} track has neither a chunk nor a description",
        MAX_WAIT / 1_000_000,
        missing.name()
      )));
    }
    self.waiting.push((kind, packet));
    if self.has_first_chunks() || (waits_long && undescribed.is_none()) {
      self.start()?;
    }
    Ok(())
  }

  /// Whether a packet of every track waits.
  fn has_first_chunks(&self) -> bool {
    let has_video = |video: &VideoTrack| video.track.has_chunks && !video.order.is_holding();
    self.video.as_ref().is_none_or(has_video)
      && self.audio.as_ref().is_none_or(|a| a.track.has_chunks)
  }

  /// The track that keeps the header from being written, if any.
  fn undescribed(&self) -> Option<TrackKind> {
    let video = self.video.as_ref().map(|video| &video.track);
    let audio = self.audio.as_ref().map(|audio| &audio.track);
    if video.is_some_and(|track| !track.is_described()) {
      Some(TrackKind::Video)
    } else if audio.is_some_and(|track| !track.is_described()) {
      Some(TrackKind::Audio)
    } else {
      None
    }
  }

  /// Write the header, then the packets that waited for it.
  fn start(&mut self) -> Result<()> {
    if let Err(error) = self.write_header() {
      return Err(self.breaks(format!("Failed to write header: {error}")));
    }
    let waiting = std::mem::take(&mut self.waiting);
    self.write_all(waiting)
  }

  fn write_header(&mut self) -> std::result::Result<(), CodecError> {
    let layout = match self.target.format {
      ContainerFormat::Mp4 if self.target.fragmented => Layout::FragmentedMp4 {
        // Without a stream nobody reads a fragment before the end
        timed: self.is_streaming() || self.video.is_none(),
        // A stream has no end to look for the index at, which would grow in memory
        skip_index: self.is_streaming(),
      },
      ContainerFormat::Mp4 => Layout::Mp4 {
        fast_start: self.options.fast_start,
      },
      ContainerFormat::WebM | ContainerFormat::Mkv => Layout::Matroska {
        live: self.options.live,
      },
    };

    // When the first packet of a track is decoded, or will be
    let first = |kind: TrackKind| {
      let packets = self.waiting.iter().filter(|(track, _)| *track == kind);
      packets.map(|(_, packet)| packet.dts()).min()
    };
    let (first_video, first_audio) = (first(TrackKind::Video), first(TrackKind::Audio));
    let mut starts = Vec::new();
    let video = match self.video.as_mut() {
      Some(video) => {
        if !video.track.has_chunks
          && let Some(description) = &video.track.description
        {
          let extradata = video_extradata(video.track.codec_id, Some(description), &[])
            .map_err(CodecError::InvalidConfig)?;
          video.track.start_with(extradata);
        }
        let start = first_video.unwrap_or_else(|| video.expected_start()).min(0);
        starts.push(start);
        Some((self.muxer.add_video_stream(&video.stream_config())?, start))
      }
      None => None,
    };
    let audio = match self.audio.as_mut() {
      Some(audio) => {
        if !audio.track.has_chunks
          && let Some(description) = &audio.track.description
        {
          let extradata = audio
            .extradata(Some(description), None, None)
            .map_err(CodecError::InvalidConfig)?;
          audio.track.start_with(extradata);
          audio.priming = audio.pre_skip();
        }
        let start = first_audio.unwrap_or_else(|| audio.expected_start()).min(0);
        starts.push(start);
        Some((self.muxer.add_audio_stream(&audio.stream_config())?, start))
      }
      None => None,
    };
    self.muxer.write_header(layout, &starts)?;
    self.header_written = true;

    let output = |(stream_index, start), offset, usual_duration| {
      // The container chose the time base
      let time_base = self.muxer.time_base(stream_index)?;
      Some(TrackOutput::new(
        self.target,
        stream_index,
        time_base,
        start,
        offset,
        usual_duration,
      ))
    };
    if let (Some(track), Some(stream)) = (self.video.as_mut(), video) {
      track.track.output = output(stream, 0, DEFAULT_FRAME_DURATION);
    }
    if let (Some(track), Some(stream)) = (self.audio.as_mut(), audio) {
      let duration = track.usual_duration();
      track.track.output = output(stream, track.priming, duration);
      if self.target.format != ContainerFormat::Mp4
        && let Some(video) = self.video.as_mut().and_then(|v| v.track.output.as_mut())
      {
        // Matroska has no decode timestamps, and Chromium's MSE wants blocks in order
        video.lead = from_microseconds(track.priming, video.time_base);
      }
    }
    Ok(())
  }

  fn write_now(&mut self, kind: TrackKind, mut packet: Packet) -> Result<()> {
    // Nothing to store, and FFmpeg takes some of them for an end signal
    if packet.is_empty() && packet.new_extradata().is_none() {
      return Ok(());
    }
    let track = match kind {
      TrackKind::Video => self.video.as_mut().map(|video| &mut video.track),
      TrackKind::Audio => self.audio.as_mut().map(|audio| &mut audio.track),
    };
    let (timestamp, time) = (packet.pts(), packet.dts());
    track
      .and_then(|track| track.output.as_mut())
      .ok_or_else(|| failed("The track is not in the file"))?
      .fit(&mut packet)
      .map_err(|error| time_error(kind, timestamp, error))?;
    let write_error = |e| failed(format!("Failed to write packet: {e}"));
    self.muxer.write_packet(&mut packet).map_err(write_error)?;
    // FFmpeg keeps the packets of one track until the other one has some too. It has a limit, but
    // not when the other one is VP8 or VP9.
    let since = match self.alone {
      Some((track, since)) if track == kind => since,
      _ => self.alone.insert((kind, time)).1,
    };
    if time.saturating_sub(since) > MAX_WAIT {
      self.muxer.write_queued().map_err(write_error)?;
    }
    Ok(())
  }

  /// Remember that the output is beyond repair, and end a stream of it.
  fn breaks(&mut self, reason: String) -> Error {
    if let Some(streaming) = &self.streaming {
      streaming.finish();
    }
    self.waiting.clear();
    self.broken = Some(reason.clone());
    failed(reason)
  }

  /// Leave out a track that nothing is known of, so that the other still makes
  /// a file.
  fn drop_undescribed(&mut self) -> Result<()> {
    if self.waiting.is_empty() && self.undescribed().is_some() {
      return Err(failed("Cannot finalize: no chunk was added"));
    }
    // One of two at most: the other has the chunks
    let Some(kind) = self.undescribed() else {
      return Ok(());
    };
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
    if self.state != MuxerState::Muxing {
      return Ok(());
    }
    self.check_accepts_chunks()?;
    let written = if self.is_streaming() {
      let held = self.video.as_mut().map(|video| video.order.flush());
      self.write_video(held.unwrap_or_default())
    } else {
      // Nobody reads it before the end, and more packets tell more
      Ok(())
    };
    if !self.header_written {
      let is_holding = |video: &VideoTrack| video.order.is_holding();
      if self.waiting.is_empty() || self.video.as_ref().is_some_and(is_holding) {
        return written;
      }
      if let Some(kind) = self
        .undescribed()
        .filter(|_| !self.target.has_late_header())
      {
        return Err(failed(format!(
          "Cannot write the file header yet: the {} track has neither a chunk nor a description",
          kind.name()
        )));
      }
      self.start()?;
    }
    if self.target.fragmented {
      let video = self.video.as_mut().map(|video| &mut video.track);
      let audio = self.audio.as_mut().map(|audio| &mut audio.track);
      for track in [video, audio].into_iter().flatten() {
        // For the packet that starts the next fragment
        track
          .output
          .iter_mut()
          .for_each(|o| o.timeline.leave_room());
      }
    }
    let audio = self.audio.as_ref().and_then(|a| a.track.output.as_ref());
    let last_audio = audio.and_then(|a| Some((a.stream_index, a.timeline.last()?)));
    let flushed = self
      .muxer
      .flush(last_audio)
      .map_err(|e| failed(format!("Failed to flush: {e}")));
    written.and(flushed)
  }

  fn write_video(&mut self, packets: Vec<Packet>) -> Result<()> {
    self.write_all(packets.into_iter().map(|packet| (TrackKind::Video, packet)))
  }

  /// Finalize the muxer and return the buffer data
  ///
  /// For buffer mode: returns the complete muxed data as a Vec<u8>
  /// For streaming mode: signals EOF and returns an empty Vec (use read() to get remaining data)
  pub fn finalize(&mut self) -> Result<Vec<u8>> {
    if self.state == MuxerState::Finalized {
      return Err(failed("Muxer already finalized"));
    }
    if let Some(reason) = &self.broken {
      return Err(failed(reason));
    }
    if self.video.is_none() && self.audio.is_none() {
      return Err(failed("No tracks added to muxer"));
    }

    let held = self.video.as_mut().map(|video| video.order.finish());
    self.write_video(held.unwrap_or_default())?;
    if !self.header_written {
      // An MP4 file leaves out empty tracks by itself
      if !self.target.has_late_header() {
        self.drop_undescribed()?;
      }
      self.start()?;
    }
    if let Err(error) = self.muxer.write_trailer() {
      return Err(self.breaks(format!("Failed to finalize: {error}")));
    }
    self.state = MuxerState::Finalized;
    if let Some(streaming) = &self.streaming {
      // The rest is there for read()
      streaming.finish();
      return Ok(Vec::new());
    }
    self
      .muxer
      .take_buffer()
      .ok_or_else(|| failed("Failed to get output buffer"))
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

  /// Read available data from streaming buffer (for streaming mode)
  pub fn read_streaming(&self) -> Result<Option<Vec<u8>>> {
    Ok(self.streaming()?.read_available())
  }

  /// Check if streaming is finished (EOF reached)
  pub fn is_streaming_finished(&self) -> Result<bool> {
    Ok(self.streaming()?.is_eof())
  }

  /// Get current state as string
  pub fn state_string(&self) -> &'static str {
    self.state.as_str()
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
  f(guard.as_mut().ok_or_else(|| failed("Muxer is closed"))?)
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
        chunk: &EncodedVideoChunk,
        metadata: Option<EncodedVideoChunkMetadataJs>,
      ) -> Result<()> {
        with_muxer(&self.inner, |muxer| {
          muxer.add_video_chunk(chunk, metadata.as_ref())
        })
      }

      /// Add an encoded audio chunk to the muxer
      ///
      /// The chunk and its metadata come from an AudioEncoder's output callback.
      #[napi(catch_unwind)]
      pub fn add_audio_chunk(
        &self,
        chunk: &EncodedAudioChunk,
        metadata: Option<EncodedAudioChunkMetadataJs>,
      ) -> Result<()> {
        with_muxer(&self.inner, |muxer| {
          muxer.add_audio_chunk(chunk, metadata.as_ref())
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
      #[napi(catch_unwind)]
      pub fn finalize(&self) -> Result<Uint8Array> {
        with_muxer(&self.inner, MuxerInner::finalize).map(Uint8Array::new)
      }

      /// Read available data from streaming buffer (streaming mode only)
      ///
      /// Returns available data, or null if no data is ready yet.
      /// Returns empty Uint8Array when streaming is finished.
      #[napi(catch_unwind)]
      pub fn read(&self) -> Result<Option<Uint8Array>> {
        let data = with_muxer(&self.inner, |muxer| muxer.read_streaming())?;
        Ok(data.map(Uint8Array::new))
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

      /// Get the current state of the muxer
      #[napi(catch_unwind, getter)]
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn video_codecs_of_each_container() {
    use ContainerFormat::*;
    let cases = [
      ("avc1.42001E", AVCodecID::H264, [true, false, true]),
      ("hev1.1.6.L93.B0", AVCodecID::Hevc, [true, false, true]),
      ("av01.0.04M.08", AVCodecID::Av1, [true, true, true]),
      ("vp8", AVCodecID::Vp8, [false, true, true]),
      ("vp9", AVCodecID::Vp9, [false, true, true]),
      ("vp09.00.10.08", AVCodecID::Vp9, [false, true, true]),
    ];
    for (codec, codec_id, supported) in cases {
      for (format, supported) in [Mp4, WebM, Mkv].into_iter().zip(supported) {
        let result = video_codec_id(format, codec);
        assert_eq!(
          result.ok(),
          supported.then_some(codec_id),
          "{format:?} {codec}"
        );
      }
    }
    assert!(video_codec_id(Mkv, "nonsense").is_err());
  }

  #[test]
  fn audio_codecs_of_each_container() {
    use ContainerFormat::*;
    let cases = [
      ("mp4a.40.2", AVCodecID::Aac, [true, false, true]),
      ("mp4a.6B", AVCodecID::Mp3, [true, false, true]),
      ("mp3", AVCodecID::Mp3, [true, false, true]),
      ("opus", AVCodecID::Opus, [true, true, true]),
      ("vorbis", AVCodecID::Vorbis, [false, true, true]),
      ("flac", AVCodecID::Flac, [true, false, true]),
      ("ac-3", AVCodecID::Ac3, [false, false, true]),
      ("alac", AVCodecID::Alac, [false, false, true]),
      ("pcm-u8", AVCodecID::PcmU8, [false, false, true]),
      ("pcm-s16", AVCodecID::PcmS16le, [false, false, true]),
      ("pcm-s24", AVCodecID::PcmS24le, [false, false, true]),
      ("pcm-s32", AVCodecID::PcmS32le, [false, false, true]),
      ("pcm-f32", AVCodecID::PcmF32le, [false, false, true]),
    ];
    for (codec, codec_id, supported) in cases {
      for (format, supported) in [Mp4, WebM, Mkv].into_iter().zip(supported) {
        let result = audio_codec_id(format, codec);
        assert_eq!(
          result.ok(),
          supported.then_some(codec_id),
          "{format:?} {codec}"
        );
      }
    }
    for codec in ["pcm-s8", "", "aacx"] {
      assert!(audio_codec_id(Mkv, codec).is_err(), "{codec}");
    }
  }

  #[test]
  fn frames_start_on_whole_ticks_of_the_video_time_base() {
    for (given, num, den) in [
      (25.0, 25, 1),
      (29.97, 30_000, 1001),
      (30_000.0 / 1001.0, 30_000, 1001),
      (23.976, 24_000, 1001),
      (59.94, 60_000, 1001),
      (12.5, 12_500, 1000),
      (1.0, 1, 1),
    ] {
      let rate = rational_framerate(given);
      assert_eq!((rate.num, rate.den), (num, den), "{given}");
      let time_base = video_time_base(rate);
      let ticks = i64::from(time_base.den) * i64::from(rate.den);
      assert_eq!(ticks % i64::from(rate.num), 0, "{given}");
      // 5 microseconds at most, and 90 minutes fit in 31 bits
      assert!((200_001..=400_000).contains(&time_base.den), "{given}");
    }
  }

  #[test]
  fn an_encoder_delay_moves_the_sound_to_its_time() {
    let mut opus_head = b"OpusHead\x01\x02".to_vec();
    opus_head.extend([0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
    let track = |codec_id, extradata: Option<&[u8]>| {
      let mut track = Track::new(codec_id, None);
      track.extradata = extradata.map(<[u8]>::to_vec);
      AudioTrack {
        track,
        codec: String::new(),
        sample_rate: 48_000,
        channels: 2,
        delay: 0,
        priming: 0,
      }
    };
    for (codec_id, extradata, timestamp, delay, expected) in [
      // From our encoders
      (AVCodecID::Aac, None, 0, Some(21_333), (21_333, 21_333)),
      (
        AVCodecID::Opus,
        Some(&opus_head),
        0,
        Some(6500),
        (6500, 6500),
      ),
      (AVCodecID::Flac, None, 0, Some(0), (0, 0)),
      // From other encoders, where only Opus tells
      (AVCodecID::Aac, None, 0, None, (0, 0)),
      (AVCodecID::Opus, Some(&opus_head), 0, None, (6500, 6500)),
      // From files
      (AVCodecID::Aac, None, -21_333, Some(0), (0, 21_333)),
      (AVCodecID::Opus, Some(&opus_head), -6500, Some(0), (0, 6500)),
      (AVCodecID::Opus, Some(&opus_head), -6500, None, (0, 6500)),
    ] {
      let mut track = track(codec_id, extradata.map(|head| &head[..]));
      track.start_timing(timestamp, delay);
      assert_eq!(
        (track.delay, track.priming),
        expected,
        "{codec_id:?} {timestamp} {delay:?}"
      );
    }
  }
}
