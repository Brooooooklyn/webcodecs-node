//! One running decoder: the FFmpeg side of VideoDecoder, without any JS.
//!
//! The worker thread owns it. Chunks go in, finished VideoFrames come out, and everything about
//! how FFmpeg is driven stays in here: opening (`open_context` is the only place that does it),
//! how many frames it may hold back, matching frames to chunks, alpha, and replacing a hardware
//! decoder that turns out not to work with the next one and in the end with software.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crate::codec::{
  CodecContext, CodecError, CodecResult, DecoderConfig, EncodedData, Frame, Packet, Sink,
  download_hw_frame,
};
use crate::ffi::log::QuietLog;
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVHWDeviceType};
use crate::webcodecs::bitstream::h264::{self, H264Sps, MAX_REORDER_DEPTH};
use crate::webcodecs::bitstream::nal::{join_nals, nals, to_framing};
use crate::webcodecs::bitstream::{
  NalFraming, av1, description_nals, display_event_count, h264_in_band_sps, has_several_frames,
  hevc, picture_size, stream_framing,
};
use crate::webcodecs::codec_core::not_opened;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format, separate_chroma};
use crate::webcodecs::{EncodedVideoChunkInner, EncodedVideoChunkType, VideoFrame};

use super::color::complete_color;
use super::config::DecoderPlan;

/// The data of an EncodedVideoChunk, shared with JS.
pub(super) type SharedChunk = Arc<EncodedVideoChunkInner>;

/// Chunks a hardware decoder may take without giving a frame before it is replaced, beyond those that
/// an H.264 stream makes it hold back. HEVC streams hold back 4 to 8 frames in normal use.
const SILENT_HARDWARE_CHUNKS: usize = 10;

const NO_OUTPUT: &str = "no output";

/// So many chunks at most wait for their frames: 16 for the output order, of two fields each, and one
/// per frame thread. An older one has no frame.
const MAX_PENDING: usize = 64;

/// Each one more gives another picture and can be a few bytes long.
const MAX_TEMPORAL_UNITS: usize = 64;

/// How many threads are worth it for pictures of a size: one per eighth of a 1080p picture, which has
/// 1088 rows for a decoder, from 2 to 16.
fn useful_threads((width, height): (u32, u32)) -> u32 {
  const PIXELS_PER_THREAD: u64 = 1920 * 1088 / 8;
  let pixels = u64::from(width) * u64::from(height);
  pixels.div_ceil(PIXELS_PER_THREAD).clamp(2, 16) as u32
}

/// The size of the pictures as far as it is known by now. The stream knows it better than the config.
fn picture_size_of(plan: &DecoderPlan, sps: Option<H264Sps>) -> (u32, u32) {
  sps
    .map(|sps| (sps.width, sps.height))
    .or(plan.stream_size)
    .or(plan.coded_size)
    .unwrap_or((1920, 1080))
}

/// The threads of a software decoder: at most one more than there are cores, as FFmpeg does itself.
fn software_threads(plan: &DecoderPlan, sps: Option<H264Sps>) -> u32 {
  let cores = std::thread::available_parallelism().map_or(1, usize::from);
  useful_threads(picture_size_of(plan, sps)).min(cores as u32 + 1)
}

/// H.264: how many frames the decoder holds back from the start to put them in output order.
///
/// When the stream does not say how many it needs, FFmpeg starts with none and holds back more once
/// a picture proves it wrong, which is then lost. So all that the level allows are held back, as E.2.1
/// infers. A low delay cannot afford that, see `follow_reordering`.
fn initial_reorder_depth(sps: Option<H264Sps>, low_delay: bool) -> u8 {
  match sps {
    Some(H264Sps {
      reorder_depth: Some(frames),
      ..
    }) => frames,
    _ if low_delay => 0,
    Some(sps) => sps.max_reorder_depth,
    None => MAX_REORDER_DEPTH,
  }
}

/// `open_context`, or what a test puts in its place.
type Opener =
  fn(&DecoderPlan, Option<H264Sps>, Option<AVHWDeviceType>) -> CodecResult<CodecContext>;

/// Opens a decoder for the plan, on a device or in software. `sps`: what is known about an H.264
/// stream by now.
fn open_context(
  plan: &DecoderPlan,
  sps: Option<H264Sps>,
  device: Option<AVHWDeviceType>,
) -> CodecResult<CodecContext> {
  // Software steps in for a device that does not open.
  let _quiet = device.map(|_| QuietLog::start());
  let (mut context, threads) = if let Some(device) = device {
    // Frame threads race with the flush of a hardware decoder, and gain nothing.
    (CodecContext::new_hw_decoder(plan.codec, device)?, 1)
  } else {
    let context = CodecContext::new_decoder(plan.codec)?;
    (context, software_threads(plan, sps))
  };
  context.configure_decoder(&DecoderConfig {
    thread_count: threads,
    extradata: plan.description.clone(),
    low_latency: plan.low_delay,
    width: plan.coded_size.map(|(width, _)| width),
    height: plan.coded_size.map(|(_, height)| height),
  })?;
  if plan.codec == AVCodecID::H264 {
    context.set_reorder_depth(initial_reorder_depth(sps, plan.low_delay));
  }
  // dav1d holds back as many frames as it decodes at once, two for two threads. A small picture
  // loses nothing when both work on one frame. A low delay sets the same.
  if plan.codec == AVCodecID::Av1 && threads == 2 && !plan.low_delay {
    context.set_max_frame_delay(1)?;
  }
  if plan.codec == AVCodecID::Hevc && device.is_none() {
    context.track_pictures();
  }
  context.open()?;
  Ok(context)
}

/// Metadata of a chunk whose frames have not all come out, by its sequence number.
///
/// The number travels through FFmpeg as the opaque pointer of packet and frame, which identifies
/// the chunk through B-frame reordering, even when timestamps repeat.
#[derive(Clone, Copy)]
struct ChunkMeta {
  timestamp: i64,
  duration: Option<i64>,
  /// Frames FFmpeg will still give for the chunk: one per visible frame of a VP9 superframe, all
  /// with the chunk's number.
  remaining: u32,
  /// Whether it is no loss when no frame comes.
  optional: bool,
  /// Whether the decoder started a picture, where the context tells that.
  started: bool,
}

/// The chunk a decoded frame belongs to.
#[derive(Debug, PartialEq, Eq)]
struct FrameOrigin {
  /// `None` when no pending chunk matches.
  seq: Option<u64>,
  timestamp: i64,
  duration: Option<i64>,
}

#[derive(Clone, Copy)]
struct LastFrame {
  seq: u64,
  timestamp: i64,
}

#[derive(Default)]
struct PendingChunks(BTreeMap<u64, ChunkMeta>);

impl PendingChunks {
  /// Forgets all but the last `count` chunks and tells how many should have given a frame.
  fn give_up_all_but(&mut self, count: usize) -> usize {
    let mut missing = 0;
    while self.0.len() > count
      && let Some((_, oldest)) = self.0.pop_first()
    {
      missing += usize::from(!oldest.optional);
    }
    missing
  }

  /// Takes one frame out of a chunk's count, and forgets the chunk after its last.
  fn consume(&mut self, seq: u64) -> Option<ChunkMeta> {
    let entry = self.0.get_mut(&seq)?;
    let meta = *entry;
    entry.remaining = entry.remaining.saturating_sub(1);
    if entry.remaining == 0 {
      self.0.remove(&seq);
    }
    Some(meta)
  }

  /// Finds the chunk of a decoded frame:
  /// 1. by the sequence number the frame carries,
  /// 2. by the frame's PTS, for a decoder that does not carry the number,
  /// 3. the oldest chunk, for a frame without a PTS.
  fn origin_of(&mut self, frame: &Frame) -> FrameOrigin {
    let pts = frame.pts();
    let tag = Some(frame.opaque() as u64).filter(|seq| *seq != 0);
    let tagged = tag.and_then(|seq| self.0.get(&seq)).copied();

    // A VP9 show_existing_frame packet outputs a stored frame again: FFmpeg sets the packet's PTS
    // but the frame keeps the number and the duration of the chunk that made it. That chunk is
    // no longer pending (its frame was shown before), or has another timestamp (it was invisible).
    let shown_again = tag.is_some()
      && match tagged {
        Some(meta) => pts != AV_NOPTS_VALUE && meta.timestamp != pts,
        None => true,
      };
    if !shown_again
      && let Some(seq) = tag
      && let Some(meta) = self.consume(seq)
    {
      return FrameOrigin {
        seq: Some(seq),
        timestamp: meta.timestamp,
        duration: meta.duration,
      };
    }

    if pts != AV_NOPTS_VALUE {
      let seq = self
        .0
        .iter()
        .find(|(_, meta)| meta.timestamp == pts)
        .map(|(seq, _)| *seq);
      let of_chunk = seq
        .and_then(|seq| self.consume(seq))
        .and_then(|meta| meta.duration);
      let of_frame = Some(frame.duration()).filter(|duration| *duration > 0 && !shown_again);
      return FrameOrigin {
        seq,
        timestamp: pts,
        duration: of_frame.or(of_chunk),
      };
    }

    let seq = self.0.keys().next().copied();
    let meta = seq.and_then(|seq| self.consume(seq));
    FrameOrigin {
      seq,
      timestamp: meta.map_or(0, |meta| meta.timestamp),
      duration: meta.and_then(|meta| meta.duration),
    }
  }
}

/// The alpha of a VP8 or VP9 chunk from a WebM/MKV file or from this package's VP9 encoder: a
/// second VP8/VP9 stream in the BlockAdditional with id 1 (WebM "Alpha Channel" guideline).
fn alpha_data(chunk: &EncodedVideoChunkInner) -> Option<&[u8]> {
  const ALPHA_BLOCK_ID: u64 = 1;
  let EncodedData::Packet(packet) = &chunk.data else {
    return None;
  };
  let (id, data) = packet
    .get_matroska_blockadditional()?
    .split_first_chunk::<8>()?;
  (u64::from_be_bytes(*id) == ALPHA_BLOCK_ID && !data.is_empty()).then_some(data)
}

/// Decodes the alpha stream of a VP8/VP9 video.
///
/// Its data waits here until the picture it belongs to comes out, which can be some chunks later or,
/// for a picture that is not shown, never. So there is one alpha picture at a time, and none that is
/// larger than the pictures.
struct AlphaDecoder {
  context: CodecContext,
  waiting: VecDeque<(u64, Packet)>,
  /// Of the largest picture so far.
  max_pixels: u64,
}

impl AlphaDecoder {
  fn open(plan: &DecoderPlan) -> CodecResult<Self> {
    let plan = DecoderPlan {
      description: None,
      low_delay: true,
      ..plan.clone()
    };
    Ok(Self {
      context: open_context(&plan, None, None)?,
      waiting: VecDeque::new(),
      max_pixels: 0,
    })
  }

  fn push(&mut self, seq: u64, data: &[u8]) -> CodecResult<()> {
    if self.waiting.len() >= MAX_PENDING {
      return Err(CodecError::InvalidState(format!(
        "{MAX_PENDING} chunks with alpha gave no picture"
      )));
    }
    let mut packet = Packet::new()?;
    packet.copy_data_from(data)?;
    self.waiting.push_back((seq, packet));
    Ok(())
  }

  /// The alpha of `picture`, which chunk `seq` made. Pictures come out in decoding order.
  fn decode(&mut self, seq: u64, picture: &Frame) -> CodecResult<Option<Frame>> {
    // FFmpeg rounds the width up to its largest STRIDE_ALIGN before it compares.
    let width = u64::from(picture.width()).next_multiple_of(64);
    let pixels = width * u64::from(picture.height());
    if pixels > self.max_pixels {
      self.max_pixels = pixels;
      self.context.set_max_pixels(pixels)?;
    }
    let mut alpha = None;
    while let Some((oldest, packet)) = self.waiting.pop_front_if(|(oldest, _)| *oldest <= seq) {
      let frame = self.context.decode(Some(&packet))?.pop();
      alpha = frame.filter(|_| oldest == seq);
    }
    Ok(alpha)
  }

  fn clear(&mut self) {
    self.waiting.clear();
    self.context.flush();
  }
}

/// Errors close the decoder. They are an EncodingError unless they begin with another name.
type DecodeResult = Result<(), String>;

/// Result of decoding one chunk: separates deterministic pre-decode validation refusals (which no
/// other device or software decoder would accept either) from decoder/device errors that warrant
/// replacing hardware during a trial.
enum ChunkError {
  Refused(String),
  Decoder(String),
}

impl ChunkError {
  fn into_message(self) -> String {
    match self {
      Self::Refused(error) | Self::Decoder(error) => error,
    }
  }
}

impl From<String> for ChunkError {
  fn from(error: String) -> Self {
    Self::Decoder(error)
  }
}

pub(super) struct DecoderSession {
  plan: DecoderPlan,
  context: CodecContext,
  opener: Opener,
  /// How many of the plan's devices are out: they did not open or gave nothing. The context runs on
  /// the one after them, or in software when there is none.
  devices_out: usize,
  /// What the context was opened with, if it is a software decoder
  threads: u32,
  /// How the chunks have their NAL units, since the first one.
  stream_framing: Option<NalFraming>,
  /// What is known about an H.264 stream.
  sps: Option<H264Sps>,
  /// H.264: the parameter sets that came in chunks, by type and id. Pictures may refer to them for
  /// as long as the stream goes on, so a new context has to get them too.
  sets: BTreeMap<(u8, u32), Vec<u8>>,
  /// HEVC: which chunks give no frame.
  left_out: hevc::LeftOut,
  /// The context got no packet since it was opened.
  fresh: bool,
  /// The context got no packet since it was opened or flushed.
  idle: bool,
  /// The chunk of the last frame that the context gave since then.
  last_frame: Option<LastFrame>,
  pending: PendingChunks,
  next_seq: u64,
  /// The chunk that the size in the plan is from.
  sized_since: u64,
  alpha: Option<AlphaDecoder>,
  /// Whether a frame came out without the alpha its chunk had, because no pixel format holds it.
  alpha_dropped: bool,
  /// The context runs on hardware that has not given a frame yet: every chunk it got, to decode
  /// again elsewhere if it never does.
  hardware_trial: Option<Vec<SharedChunk>>,
}

impl DecoderSession {
  pub(super) fn open(plan: DecoderPlan) -> CodecResult<Self> {
    Self::open_with(plan, open_context)
  }

  fn open_with(plan: DecoderPlan, opener: Opener) -> CodecResult<Self> {
    let mut devices_out = 0;
    let context = Self::open_best(&plan, plan.sps, opener, &mut devices_out)?;
    Ok(Self {
      stream_framing: None,
      threads: software_threads(&plan, plan.sps),
      sps: plan.sps,
      sets: BTreeMap::new(),
      hardware_trial: (devices_out < plan.hardware.len()).then(Vec::new),
      plan,
      context,
      opener,
      devices_out,
      left_out: hevc::LeftOut::default(),
      fresh: true,
      idle: true,
      last_frame: None,
      pending: PendingChunks::default(),
      next_seq: 1,
      sized_since: 0,
      alpha: None,
      alpha_dropped: false,
    })
  }

  /// Opens a decoder on the first device that takes it and is not out yet, or in software.
  fn open_best(
    plan: &DecoderPlan,
    sps: Option<H264Sps>,
    opener: Opener,
    devices_out: &mut usize,
  ) -> CodecResult<CodecContext> {
    while let Some(device) = plan.hardware.get(*devices_out).copied() {
      match opener(plan, sps, Some(device)) {
        Ok(context) => return Ok(context),
        Err(error) => {
          tracing::debug!(target: "webcodecs", codec = ?plan.codec, ?device, %error, "No hardware decoder");
          *devices_out += 1;
        }
      }
    }
    opener(plan, sps, None)
  }

  /// Decodes a chunk and appends the frames that come out, which may belong to earlier chunks.
  /// `out` also has the frames from before an error.
  pub(super) fn decode(
    &mut self,
    chunk: &SharedChunk,
    out: &mut dyn Sink<VideoFrame>,
  ) -> DecodeResult {
    let result = self.decode_chunk(chunk, out);
    if let Err(ChunkError::Refused(error)) = result {
      return Err(error);
    }
    let Some(trial) = self.hardware_trial.as_mut() else {
      return result.map_err(ChunkError::into_message);
    };
    trial.push(chunk.clone());
    let held_back = match self.plan.codec {
      AVCodecID::H264 => initial_reorder_depth(self.sps, self.plan.low_delay),
      _ => 0,
    };
    let silent = trial.len() >= SILENT_HARDWARE_CHUNKS + usize::from(held_back);
    match result {
      Err(ChunkError::Decoder(error)) => self.replace_hardware(&error, out),
      Err(ChunkError::Refused(error)) => Err(error),
      Ok(()) if silent => self.replace_hardware(NO_OUTPUT, out),
      Ok(()) => Ok(()),
    }
  }

  /// Gets every frame out of the decoder and leaves it ready for a key frame.
  pub(super) fn drain(&mut self, out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    if self.idle {
      return Ok(());
    }
    let result = self.drain_context(out);
    if self.hardware_trial.is_some() {
      // A stream too short for the silence to show in decode().
      self.replace_hardware(result.err().as_deref().unwrap_or(NO_OUTPUT), out)?;
      return self.drain(out);
    }
    if let Some(alpha) = self.alpha.as_mut() {
      alpha.clear();
    }
    result
  }

  /// The hardware decoder never gave a frame: starts over with the next one, or in software.
  fn replace_hardware(&mut self, reason: &str, out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    let chunks = self.hardware_trial.take().unwrap_or_default();
    let device = self.plan.hardware.get(self.devices_out);
    tracing::warn!(target: "webcodecs", codec = ?self.plan.codec, ?device, reason, "Hardware decoder failed, decoding again without it");
    self.devices_out += 1;
    // The chunks bring everything again.
    self.sets.clear();
    self.left_out = hevc::LeftOut::default();
    self.alpha = None;
    self.idle = true;
    self.reopen(self.sps, true, out)?;
    self.hardware_trial = (self.devices_out < self.plan.hardware.len()).then(Vec::new);
    // The next one may fail as well. It then hands on what it got, and the rest goes to its
    // successor.
    for chunk in &chunks {
      self.decode(chunk, out)?;
    }
    Ok(())
  }

  /// Replaces the context by one for what is known about the stream by now. The old one first gives
  /// the frames of all chunks that it got. It goes on when there are too few threads or too little
  /// memory for another one, unless it is `unfit`.
  fn reopen(
    &mut self,
    sps: Option<H264Sps>,
    unfit: bool,
    out: &mut dyn Sink<VideoFrame>,
  ) -> DecodeResult {
    let mut devices_out = self.devices_out;
    let opened = Self::open_best(&self.plan, sps, self.opener, &mut devices_out);
    if let Err(error) = &opened
      && !unfit
    {
      tracing::debug!(target: "webcodecs", codec = ?self.plan.codec, %error, "No better decoder, the old one goes on");
      return Ok(());
    }
    if !self.idle {
      self.drain_context(out)?;
    }
    self.context = opened.map_err(not_opened_again)?;
    self.devices_out = devices_out;
    self.threads = software_threads(&self.plan, sps);
    self.fresh = true;
    self.idle = true;
    self.last_frame = None;
    self.pending = PendingChunks::default();
    Ok(())
  }

  fn decode_chunk(
    &mut self,
    chunk: &SharedChunk,
    out: &mut dyn Sink<VideoFrame>,
  ) -> Result<(), ChunkError> {
    let data = chunk.data.as_slice();
    if data.is_empty() {
      return self.refuse("Cannot decode empty frame data", out);
    }
    if self.plan.codec == AVCodecID::Av1 {
      // One temporal unit per chunk is the rule. Like Chrome this gives the frames of all: libaom
      // would give only the last of a packet.
      if av1::temporal_units(data).nth(MAX_TEMPORAL_UNITS).is_some() {
        return self.refuse(
          &format!("The chunk has more than {MAX_TEMPORAL_UNITS} temporal units"),
          out,
        );
      }
      for unit in av1::temporal_units(data) {
        self.follow_picture_size(unit, &[], out)?;
        self.decode_access_unit(chunk, &av1::without_t35_metadata(unit), &[], out)?;
      }
      return Ok(());
    }
    if !matches!(self.plan.codec, AVCodecID::H264 | AVCodecID::Hevc) {
      self.follow_picture_size(data, &[], out)?;
      self.decode_access_unit(chunk, data, &[], out)?;
      return Ok(());
    }

    let (codec, framing) = (self.plan.codec, self.plan.framing);
    let stream_framing =
      *(self.stream_framing).get_or_insert_with(|| stream_framing(codec, data, framing));
    let data = to_framing(data, stream_framing, framing);
    let nals = nals(&data, framing);
    if codec == AVCodecID::Hevc {
      if let Err(error) = hevc::check_picture_parameter_sets(&nals) {
        return self.refuse(error, out);
      }
      self.follow_picture_size(&data, &nals, out)?;
    } else if chunk.chunk_type == EncodedVideoChunkType::Key {
      self.follow_sps(&nals, out)?;
    }
    if has_several_frames(codec, self.sps, &nals) {
      let error = "The chunk has more than one picture. It has to be one access unit.";
      return self.refuse(error, out);
    }
    let filtered = match codec {
      AVCodecID::Hevc => hevc::without_long_hdr10_plus(&data, &nals),
      _ => self.with_earlier_sets(&data, &nals),
    };
    self.decode_access_unit(chunk, filtered.as_deref().unwrap_or(&data), &nals, out)?;
    Ok(())
  }

  /// The error for a chunk that the decoder does not get. The pictures that it holds back are of
  /// earlier chunks, which come out before the error, as does an error of theirs.
  fn refuse(&mut self, error: &str, out: &mut dyn Sink<VideoFrame>) -> Result<(), ChunkError> {
    if !self.idle {
      self.drain(out).map_err(ChunkError::Refused)?;
    }
    Err(ChunkError::Refused(error.into()))
  }

  /// Decodes `data` of the chunk. `nals`: its NAL units, for a codec that has them.
  fn decode_access_unit(
    &mut self,
    chunk: &EncodedVideoChunkInner,
    data: &[u8],
    nals: &[&[u8]],
    out: &mut dyn Sink<VideoFrame>,
  ) -> DecodeResult {
    let seq = self.next_seq;
    self.next_seq += 1;
    let remaining = display_event_count(self.plan.codec, data);
    // A VP9 frame that is not shown is not pending: a later show_existing_frame chunk outputs it,
    // and its entry could win the match by PTS against that chunk.
    if remaining > 0 {
      let optional = match self.plan.codec {
        // The second field of a frame
        AVCodecID::H264 => self.sps.is_none_or(|sps| !sps.frames_only),
        AVCodecID::Hevc => self.left_out.includes(nals, self.idle),
        _ => false,
      };
      self.pending.0.insert(
        seq,
        ChunkMeta {
          timestamp: chunk.timestamp_us,
          duration: chunk.duration_us,
          remaining,
          optional,
          started: false,
        },
      );
    }
    if matches!(self.plan.codec, AVCodecID::Vp8 | AVCodecID::Vp9)
      && let Some(alpha) = alpha_data(chunk)
    {
      self.push_alpha(seq, alpha)?;
    }

    let packet = make_packet(chunk, data, seq).map_err(|error| error.to_string())?;
    let mut frames = Vec::new();
    self.fresh = false;
    self.idle = false;
    let result = {
      let _quiet = self.hardware_trial.as_ref().map(|_| QuietLog::start());
      self.context.decode_into(Some(&packet), &mut frames)
    };
    self.follow_reordering();
    self.finish_frames(frames, out)?;
    result.map_err(decode_failed)?;
    self.limit_delay(out)?;
    self.check_started_pictures(seq)?;
    self.give_up_all_but(MAX_PENDING)
  }

  /// Large pictures need more threads, whose number is set when a decoder is opened. So it is opened
  /// again where a key chunk says that the pictures are larger from now on, but only if nothing is
  /// lost with the old one. For small pictures it stays, as `limit_delay` keeps it from being late.
  fn follow_picture_size(
    &mut self,
    data: &[u8],
    nals: &[&[u8]],
    out: &mut dyn Sink<VideoFrame>,
  ) -> DecodeResult {
    let Some(size) = picture_size(self.plan.codec, data, nals) else {
      return Ok(());
    };
    self.plan.stream_size = Some(size);
    self.sized_since = self.next_seq;
    // The threads of a hardware decoder do not depend on it
    if self.runs_on_hardware() {
      return Ok(());
    }
    let threads = software_threads(&self.plan, None);
    let is_av1 = self.plan.codec == AVCodecID::Av1;
    // `limit_delay` does nothing for dav1d.
    let is_better = threads > self.threads || is_av1 && threads < self.threads;
    let loses_nothing = match self.plan.codec {
      AVCodecID::Av1 => self.idle || av1::starts_sequence(data),
      // Later pictures may need parameter sets that only the old decoder got.
      AVCodecID::Hevc => self.fresh,
      // A key frame of VP8 or VP9 replaces all that a decoder knows.
      _ => true,
    };
    if !is_better || !loses_nothing {
      return Ok(());
    }
    self.reopen(None, false, out)
  }

  fn runs_on_hardware(&self) -> bool {
    self.devices_out < self.plan.hardware.len()
  }

  /// FFmpeg's decoders give a frame out when all their frame threads are busy, so small pictures
  /// would be late with a decoder that has the threads for large ones. This waits for those that are
  /// more than the threads for their size would hold back.
  fn limit_delay(&mut self, out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    // An H.264 decoder has the threads for the size in the SPS.
    let is_frame_threaded = matches!(
      self.plan.codec,
      AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Hevc
    );
    if !is_frame_threaded || self.runs_on_hardware() {
      return Ok(());
    }
    let threads = useful_threads(picture_size_of(&self.plan, None)).min(self.threads);
    loop {
      let held_back = threads as i32 - 1 + self.context.reorder_depth();
      if self.frames_to_come() as i32 <= held_back {
        return Ok(());
      }
      let Some(frame) = self.context.wait_for_frame().map_err(decode_failed)? else {
        return Ok(());
      };
      self.finish_frames(vec![frame], out)?;
    }
  }

  /// The chunks that are pending, without those that belong before the last frame or that the decoder
  /// leaves out: they give none. After a jump back, the timestamps of later chunks are lower too.
  fn frames_to_come(&self) -> usize {
    let Some(last) = self.last_frame else {
      return self.pending.0.len();
    };
    let is_to_come = |(seq, chunk): &(&u64, &ChunkMeta)| {
      !chunk.optional && (chunk.timestamp >= last.timestamp || **seq > last.seq)
    };
    self.pending.0.iter().filter(is_to_come).count()
  }

  /// The SPS of an H.264 key frame says how much the decoder must hold back, and that is set when it
  /// is opened, as are the threads. Between two streams it is opened again for a new SPS, within one
  /// only when it would hold back too little or has other threads than it needs.
  fn follow_sps(&mut self, nals: &[&[u8]], out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    let Some(sps) = self.sps_of_picture(nals).or_else(|| h264_in_band_sps(nals)) else {
      return Ok(());
    };
    let is_new = self.sps.replace(sps) != Some(sps);
    let depth = initial_reorder_depth(Some(sps), self.plan.low_delay);
    // It would lose frames.
    let unfit = i32::from(depth) > self.context.reorder_depth();
    let is_better = is_new
      && (self.idle
        || !self.runs_on_hardware() && software_threads(&self.plan, Some(sps)) != self.threads);
    // Pictures after a key picture of another kind may refer to some before it.
    let loses_nothing = self.idle || nals.iter().any(|nal| h264::nal_type(nal) == h264::NAL_IDR);
    if !(unfit || is_better) || !loses_nothing {
      return Ok(());
    }
    self.reopen(Some(sps), unfit, out)
  }

  /// The SPS that an H.264 key frame refers to. It can go back to an earlier one, also in a chunk that
  /// brings those of the next stream.
  fn sps_of_picture(&self, nals: &[&[u8]]) -> Option<H264Sps> {
    let description = self.plan.description.as_deref().unwrap_or_default();
    let mut earlier = description_nals(AVCodecID::H264, description);
    earlier.extend(self.sets.values().map(Vec::as_slice));
    H264Sps::of_picture(nals, &earlier)
  }

  /// The first data for a context that was opened in the middle of an H.264 stream: `data` with
  /// `nals`, after the parameter sets of earlier chunks.
  fn with_earlier_sets(&mut self, data: &[u8], nals: &[&[u8]]) -> Option<Vec<u8>> {
    let earlier = (self.fresh && !self.sets.is_empty()).then(|| {
      let sets: Vec<_> = self.sets.values().map(Vec::as_slice).collect();
      let mut joined = join_nals(&sets, self.plan.framing)?;
      joined.extend_from_slice(data);
      Some(joined)
    });
    for nal in nals {
      if let Some(id) = h264::parameter_set_id(nal) {
        self.sets.insert(id, nal.to_vec());
      }
    }
    earlier.flatten()
  }

  /// H.264 at low delay starts with no frame held back when nothing says that the stream reorders.
  /// FFmpeg raises that at the first picture that skips ahead in output order, but only by what it
  /// has seen, and loses a frame each time that is too little. So go to one per reference frame at
  /// once, as Chrome does, and to all that the level allows when even that is not enough. Only valid
  /// without frame threads, whose contexts have a copy each.
  fn follow_reordering(&mut self) {
    if self.plan.codec != AVCodecID::H264 || !self.plan.low_delay {
      return;
    }
    let (refs, all) = match self.sps {
      Some(sps) if sps.reorder_depth.is_some() => return,
      Some(sps) => (sps.max_ref_frames, sps.max_reorder_depth),
      None => (MAX_REORDER_DEPTH, MAX_REORDER_DEPTH),
    };
    let held_back = self.context.reorder_depth();
    let depth = if held_back <= i32::from(refs) {
      refs
    } else {
      all
    };
    if (1..i32::from(depth)).contains(&held_back) {
      self.context.set_reorder_depth(depth);
    }
  }

  fn push_alpha(&mut self, seq: u64, data: &[u8]) -> DecodeResult {
    let alpha = match &mut self.alpha {
      Some(alpha) => alpha,
      None => self
        .alpha
        .insert(AlphaDecoder::open(&self.plan).map_err(not_opened_again)?),
    };
    let result = alpha.push(seq, data);
    result.map_err(|error| format!("Failed to decode the alpha channel: {error}"))
  }

  fn drain_context(&mut self, out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    let mut frames = Vec::new();
    let result = {
      let _quiet = self.hardware_trial.as_ref().map(|_| QuietLog::start());
      self.context.drain_into(&mut frames)
    };
    self.finish_frames(frames, out)?;
    result.map_err(|error| format!("Flush failed: {error}"))?;
    self.check_started_pictures(self.next_seq)?;
    self.give_up_all_but(0)?;
    self.context.flush();
    self.idle = true;
    self.last_frame = None;
    Ok(())
  }

  /// FFmpeg skips an HEVC picture whose header is damaged and only logs that. A frame thread starts
  /// the picture of one chunk before the next gets its own, so all before chunk `seq` have one now.
  fn check_started_pictures(&mut self, seq: u64) -> DecodeResult {
    let Some(started) = self.context.take_started_pictures() else {
      return Ok(());
    };
    for seq in started {
      if let Some(chunk) = self.pending.0.get_mut(&seq) {
        chunk.started = true;
      }
    }
    let mut chunks = self.pending.0.range(..seq).map(|(_, chunk)| chunk);
    match chunks.find(|chunk| !chunk.started && !chunk.optional) {
      Some(ChunkMeta { timestamp, .. }) => Err(format!(
        "The picture of the chunk with timestamp {timestamp} is damaged"
      )),
      None => Ok(()),
    }
  }

  /// No frame will come any more for all chunks but the last `count`. FFmpeg does not say which it
  /// leaves out. When it gave no frame at all, not even for the key frame at the start, the stream
  /// is not what the decoder was told. Else nothing may be wrong: a stream can say that a picture is
  /// not shown.
  fn give_up_all_but(&mut self, count: usize) -> DecodeResult {
    if self.last_frame.is_none() && self.pending.0.len() > count {
      return Err("The decoder gave no frame for any chunk".into());
    }
    let chunks = self.pending.give_up_all_but(count);
    if chunks > 0 {
      tracing::warn!(target: "webcodecs", codec = ?self.plan.codec, chunks, "The decoder gave no frame for some chunks");
    }
    Ok(())
  }

  /// Turns decoded frames into VideoFrames.
  fn finish_frames(&mut self, frames: Vec<Frame>, out: &mut dyn Sink<VideoFrame>) -> DecodeResult {
    // FFmpeg goes on in software when the device does not take the stream, on the one thread a
    // hardware decoder has.
    if self.hardware_trial.is_some() && frames.iter().any(|frame| !frame.format().is_hardware()) {
      return Err("the device does not take this stream".into());
    }
    for frame in frames {
      let origin = self.pending.origin_of(&frame);
      self.last_frame = Some(LastFrame {
        seq: origin.seq.unwrap_or(self.next_seq),
        timestamp: origin.timestamp,
      });
      // One VideoFrame per chunk: the visible frames of a VP9 superframe are the spatial layers of
      // one picture, and the last is the finest. libvpx, and so Chrome, gives only that one.
      if origin
        .seq
        .is_some_and(|seq| self.pending.0.contains_key(&seq))
      {
        continue;
      }
      // VP9 can change its size between key frames
      if self.plan.codec == AVCodecID::Vp9 && origin.seq >= Some(self.sized_since) {
        self.plan.stream_size = Some((frame.width(), frame.height()));
      }
      let mut frame = if frame.format().is_hardware() {
        download_hw_frame(&frame)
          .map_err(|error| format!("Failed to download hardware frame: {error}"))?
      } else {
        frame
      };
      if let Some(seq) = origin.seq {
        frame = self
          .attach_alpha(seq, frame)
          .map_err(|error| format!("Failed to add the alpha channel: {error}"))?;
      }
      let (mut frame, format) = decoded_frame_format(frame, DecodedSource::Video)
        .map_err(|error| format!("Failed to convert decoded frame: {error}"))?;
      complete_color(self.plan.codec, &self.plan.color, &mut frame, format);
      let frame = self
        .plan
        .presentation
        .wrap(frame, format, origin.timestamp, origin.duration)
        .map_err(|error| error.reason.clone())?;
      self.hardware_trial = None;
      out.push(frame);
    }
    Ok(())
  }

  fn attach_alpha(&mut self, seq: u64, frame: Frame) -> CodecResult<Frame> {
    let Some(decoder) = &mut self.alpha else {
      return Ok(frame);
    };
    let Some(alpha) = decoder.decode(seq, &frame)? else {
      return Ok(frame);
    };
    let mut frame = separate_chroma(frame)?;
    match frame.attach_alpha(&alpha) {
      Err(CodecError::UnsupportedPixelFormat(format)) => {
        if !self.alpha_dropped {
          self.alpha_dropped = true;
          tracing::warn!(target: "webcodecs", ?format, "No VideoPixelFormat has this format with alpha, the alpha channel is dropped");
        }
        Ok(frame)
      }
      result => result.map(|()| frame),
    }
  }
}

fn not_opened_again(error: CodecError) -> String {
  not_opened(error, |error| format!("Failed to open decoder: {error}"))
}

fn decode_failed(error: CodecError) -> String {
  format!("Decode failed: {error}")
}

fn make_packet(chunk: &EncodedVideoChunkInner, data: &[u8], seq: u64) -> CodecResult<Packet> {
  let mut packet = Packet::new()?;
  // First: it resets every other field.
  packet.copy_data_from(data)?;
  packet.set_pts(chunk.timestamp_us);
  packet.set_dts(chunk.timestamp_us);
  packet.set_opaque(seq as usize);
  if let Some(duration) = chunk.duration_us {
    packet.set_duration(duration);
  }
  Ok(packet)
}

#[cfg(test)]
mod tests {
  use std::cell::{Cell, RefCell};

  use super::*;
  use crate::codec::encoder::{
    EncoderCandidate, EncoderPlan, EncoderSession, FrameParams, VideoCodec, VideoEncoderSettings,
    test_settings,
  };
  use crate::ffi::error::AVERROR_EAGAIN;
  use crate::ffi::{AVPixelFormat, FFmpegError};
  use crate::webcodecs::bitstream::bits::Bits;
  use crate::webcodecs::bitstream::nal::to_annexb;
  use crate::webcodecs::{VideoDecoderConfig, VideoPixelFormat};

  const H264: &[u8] = include_bytes!("../../../__test__/fixtures/wpt/h264.annexb");

  /// The ten pictures of the fixture, 1000 us apart. It has no B-frames, and its SPS says so.
  fn chunks() -> Vec<SharedChunk> {
    // A slice whose first_mb_in_slice is 0 starts a picture; what comes before belongs to it.
    let starts: Vec<usize> = (0..H264.len() - 4)
      .filter(|&i| H264[i..].starts_with(&[0, 0, 1]))
      .collect();
    let mut pictures = Vec::new();
    let mut from = 0;
    for (n, &start) in starts.iter().enumerate() {
      let next = starts.get(n + 1).copied();
      let starts_picture = next
        .is_none_or(|next| !matches!(H264[next + 3] & 0x1f, 1 | 5) || H264[next + 4] & 0x80 != 0);
      if matches!(H264[start + 3] & 0x1f, 1 | 5) && starts_picture {
        let end = next.unwrap_or(H264.len());
        pictures.push(&H264[from..end]);
        from = end;
      }
    }
    assert_eq!(pictures.len(), 10);
    pictures
      .iter()
      .enumerate()
      .map(|(i, data)| {
        Arc::new(EncodedVideoChunkInner {
          data: EncodedData::Bytes(data.to_vec()),
          chunk_type: if i == 0 {
            EncodedVideoChunkType::Key
          } else {
            EncodedVideoChunkType::Delta
          },
          timestamp_us: i as i64 * 1000,
          duration_us: Some(1000),
          dts_us: None,
        })
      })
      .collect()
  }

  fn plan(low_delay: bool) -> DecoderPlan {
    let config = VideoDecoderConfig {
      codec: "avc1.64000b".into(),
      optimize_for_latency: Some(low_delay),
      ..Default::default()
    };
    DecoderPlan::resolve(&config).unwrap()
  }

  fn timestamps(frames: &[VideoFrame]) -> Vec<i64> {
    frames.iter().map(|frame| frame.timestamp()).collect()
  }

  fn expected(count: i64) -> Vec<i64> {
    (0..count).map(|i| i * 1000).collect()
  }

  #[test]
  fn threads_follow_the_picture_size() {
    for (size, threads) in [
      ((320, 240), 2),
      ((1280, 720), 4),
      ((1920, 1080), 8),
      ((1920, 1088), 8),
      ((3840, 2160), 16),
      ((7680, 4320), 16),
      ((u32::MAX, u32::MAX), 16),
    ] {
      assert_eq!(useful_threads(size), threads, "{size:?}");
    }
  }

  #[test]
  fn the_reorder_depth_is_only_inferred_when_the_stream_does_not_say() {
    let sps = |reorder_depth| {
      Some(H264Sps {
        width: 320,
        height: 240,
        reorder_depth,
        max_reorder_depth: 6,
        max_ref_frames: 2,
        frames_only: true,
        chroma_format_idc: 1,
        luma_depth: 8,
        chroma_depth: 8,
        slice_header: None,
      })
    };
    for low_delay in [false, true] {
      assert_eq!(initial_reorder_depth(sps(Some(0)), low_delay), 0);
      assert_eq!(initial_reorder_depth(sps(Some(3)), low_delay), 3);
    }
    assert_eq!(initial_reorder_depth(sps(None), false), 6);
    assert_eq!(initial_reorder_depth(None, false), 15);
    assert_eq!(initial_reorder_depth(sps(None), true), 0);
    assert_eq!(initial_reorder_depth(None, true), 0);
  }

  #[test]
  fn low_delay_gives_every_frame_at_once() {
    let mut session = DecoderSession::open(plan(true)).unwrap();
    for (i, chunk) in chunks().iter().enumerate() {
      let mut frames = Vec::new();
      session.decode(chunk, &mut frames).unwrap();
      assert_eq!(timestamps(&frames), [i as i64 * 1000]);
      assert_eq!(frames[0].duration(), Some(1000));
    }
  }

  #[test]
  fn a_drained_session_decodes_the_next_key_frame() {
    let mut session = DecoderSession::open(plan(false)).unwrap();
    for _ in 0..2 {
      let mut frames = Vec::new();
      for chunk in &chunks() {
        session.decode(chunk, &mut frames).unwrap();
      }
      session.drain(&mut frames).unwrap();
      assert_eq!(timestamps(&frames), expected(10));
      session.drain(&mut frames).unwrap();
      assert_eq!(frames.len(), 10, "nothing is left to drain");
    }
  }

  /// A session whose decoder, as a broken hardware decoder might, does not work.
  fn on_broken_hardware(context: CodecContext) -> DecoderSession {
    let mut session = DecoderSession::open(plan(false)).unwrap();
    session.context = context;
    session.hardware_trial = Some(Vec::new());
    session
  }

  #[test]
  fn software_decodes_again_what_hardware_failed_on() {
    let vp8 = DecoderPlan {
      codec: AVCodecID::Vp8,
      ..plan(false)
    };
    let mut session = on_broken_hardware(open_context(&vp8, None, None).unwrap());
    let mut frames = Vec::new();
    for chunk in &chunks() {
      session.decode(chunk, &mut frames).unwrap();
    }
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(10));
  }

  /// Holds back 16 frames, more than there are.
  fn silent() -> CodecContext {
    let mut context = CodecContext::new_decoder(AVCodecID::H264).unwrap();
    context
      .configure_decoder(&DecoderConfig {
        thread_count: 1,
        ..Default::default()
      })
      .unwrap();
    context.set_reorder_depth(16);
    context.open().unwrap();
    context
  }

  thread_local! {
    /// The devices `faulty` was asked for, without repetitions.
    static ASKED: RefCell<Vec<Option<AVHWDeviceType>>> = const { RefCell::new(Vec::new()) };
  }

  const FAULTY: &[AVHWDeviceType] = &[
    AVHWDeviceType::Qsv,
    AVHWDeviceType::Cuda,
    AVHWDeviceType::Vaapi,
    AVHWDeviceType::D3d11va,
  ];

  /// A machine where nothing works, each device in a way of its own.
  fn faulty(
    plan: &DecoderPlan,
    sps: Option<H264Sps>,
    device: Option<AVHWDeviceType>,
  ) -> CodecResult<CodecContext> {
    ASKED.with_borrow_mut(|asked| {
      asked.push(device);
      asked.dedup();
    });
    match device {
      Some(AVHWDeviceType::Qsv) => Err(CodecError::HardwareError("missing".into())),
      // An error for every chunk
      Some(AVHWDeviceType::Cuda) => {
        let vp8 = DecoderPlan {
          codec: AVCodecID::Vp8,
          ..plan.clone()
        };
        open_context(&vp8, None, None)
      }
      Some(AVHWDeviceType::Vaapi) => Ok(silent()),
      // Pictures, but not from the device
      _ => open_context(plan, sps, None),
    }
  }

  #[test]
  fn every_device_gets_its_turn_before_software() {
    let everything: Vec<_> = FAULTY.iter().copied().map(Some).chain([None]).collect();
    // The second stream ends before the silence of a device shows.
    for count in [10, 3] {
      ASKED.take();
      let mut plan = plan(false);
      plan.hardware = FAULTY;
      let mut session = DecoderSession::open_with(plan, faulty).unwrap();
      let mut frames = Vec::new();
      for chunk in &chunks()[..count] {
        session.decode(chunk, &mut frames).unwrap();
      }
      session.drain(&mut frames).unwrap();
      assert_eq!(timestamps(&frames), expected(count as i64));
      assert_eq!(ASKED.take(), everything);
      assert!(session.hardware_trial.is_none());

      // It stays with software.
      for chunk in &chunks()[..count] {
        session.decode(chunk, &mut frames).unwrap();
      }
      session.drain(&mut frames).unwrap();
      assert_eq!(frames.len(), 2 * count);
      assert!(ASKED.take().iter().all(Option::is_none));
    }
  }

  #[test]
  fn hardware_that_is_gone_when_the_next_stream_starts_is_replaced() {
    let mut plan = plan(false);
    plan.hardware = FAULTY;
    let mut session = DecoderSession::open(DecoderPlan {
      hardware: &[],
      ..plan.clone()
    })
    .unwrap();
    // As if it had worked for a stream with another SPS.
    session.plan = plan;
    session.opener = |plan, sps, device| match device {
      Some(device) => Err(CodecError::HardwareError(format!("{device:?} is gone"))),
      None => open_context(plan, sps, None),
    };
    session.sps = Some(H264Sps {
      width: 64,
      height: 64,
      reorder_depth: None,
      max_reorder_depth: 15,
      max_ref_frames: 1,
      frames_only: true,
      chroma_format_idc: 1,
      luma_depth: 8,
      chroma_depth: 8,
      slice_header: None,
    });
    let mut frames = Vec::new();
    for chunk in &chunks() {
      session.decode(chunk, &mut frames).unwrap();
    }
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(10));
    assert_eq!(session.devices_out, FAULTY.len());
  }

  #[test]
  fn deterministic_refusal_does_not_cycle_hardware_devices() {
    ASKED.take();
    let mut plan = plan(false);
    plan.hardware = FAULTY;
    let mut session = DecoderSession::open_with(plan, faulty).unwrap();
    // open_with tried Qsv (missing) and opened Cuda.
    assert_eq!(
      ASKED.take(),
      vec![Some(AVHWDeviceType::Qsv), Some(AVHWDeviceType::Cuda)]
    );
    assert!(session.hardware_trial.is_some());

    let empty = Arc::new(EncodedVideoChunkInner {
      data: EncodedData::Bytes(Vec::new()),
      chunk_type: EncodedVideoChunkType::Key,
      timestamp_us: 0,
      duration_us: None,
      dts_us: None,
    });
    let mut frames = Vec::new();
    let error = session.decode(&empty, &mut frames).unwrap_err();
    assert!(error.contains("empty frame data"), "{error}");
    // Must not cycle through Vaapi, D3d11va, or software.
    assert_eq!(ASKED.take(), Vec::<Option<AVHWDeviceType>>::new());
    assert_eq!(session.devices_out, 1);
  }

  #[test]
  fn replace_hardware_resets_hevc_left_out_state() {
    let mut session = DecoderSession::open(plan(false)).unwrap();
    session.hardware_trial = Some(Vec::new());
    // BLA picture sets rasl = true so a following RASL picture is considered left out.
    assert!(!session.left_out.includes(&[&[16 << 1, 1, 0x80]], false));
    assert!(session.left_out.includes(&[&[8 << 1, 1, 0x80]], false));

    let mut frames = Vec::new();
    session.replace_hardware("test", &mut frames).unwrap();
    assert!(!session.left_out.includes(&[&[8 << 1, 1, 0x80]], false));
  }

  thread_local! {
    /// How many decoders `scarce` still opens
    static LEFT: Cell<usize> = const { Cell::new(0) };
    /// The threads of those that it opened
    static OPENED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
  }

  /// A machine that runs out of threads
  fn scarce(
    plan: &DecoderPlan,
    sps: Option<H264Sps>,
    device: Option<AVHWDeviceType>,
  ) -> CodecResult<CodecContext> {
    let left = LEFT.get();
    if left == 0 {
      return Err(FFmpegError::from_code(AVERROR_EAGAIN).into());
    }
    LEFT.set(left - 1);
    OPENED.with_borrow_mut(|opened| opened.push(software_threads(plan, sps)));
    open_context(plan, sps, device)
  }

  /// Three pictures, the first at `from` ms
  fn encoded(codec: VideoCodec, (width, height): (u32, u32), from: i64) -> Vec<SharedChunk> {
    let settings = VideoEncoderSettings {
      width,
      height,
      ..test_settings(codec)
    };
    let mut encoder = EncoderSession::new(EncoderPlan {
      software: EncoderCandidate::software(&settings).unwrap(),
      settings,
      hardware: None,
      prefers_hardware: false,
    });
    let mut picture = Frame::new_video(width, height, AVPixelFormat::Yuv420p).unwrap();
    for plane in 0..3 {
      picture.plane_data_mut(plane).unwrap().fill(128);
    }
    let mut packets = Vec::new();
    for i in from..from + 3 {
      let params = FrameParams {
        timestamp: i * 1000,
        ..Default::default()
      };
      encoder.encode(&picture, params, &mut packets).unwrap();
    }
    encoder.finish(&mut packets).unwrap();
    let chunk = |packet: &crate::codec::encoder::EncodedPacket| {
      Arc::new(EncodedVideoChunkInner {
        data: EncodedData::Bytes(packet.packet.as_slice().to_vec()),
        chunk_type: match packet.packet.is_key() {
          true => EncodedVideoChunkType::Key,
          false => EncodedVideoChunkType::Delta,
        },
        timestamp_us: packet.timestamp,
        duration_us: None,
        dts_us: None,
      })
    };
    packets.iter().map(chunk).collect()
  }

  #[test]
  fn a_stream_that_grows_gets_the_threads_for_it() {
    const SMALL: (u32, u32) = (320, 192);
    const LARGE: (u32, u32) = (1920, 1088);
    for (codec, string) in [
      (VideoCodec::H264, "avc1.64002a"),
      (VideoCodec::Vp8, "vp8"),
      (VideoCodec::Vp9, "vp09.00.40.08"),
      (VideoCodec::Av1, "av01.0.08M.08"),
      (VideoCodec::Hevc, "hev1.1.6.L120.B0"),
    ] {
      let small = encoded(codec, SMALL, 0);
      let chunks = [small, encoded(codec, LARGE, 3)].concat();
      for (width, height) in [(None, None), (Some(SMALL.0), Some(SMALL.1))] {
        // When there are no threads for a better decoder, the first one gives the frames.
        for decoders in [usize::MAX, 1] {
          LEFT.set(decoders);
          OPENED.take();
          let plan = DecoderPlan::resolve(&VideoDecoderConfig {
            codec: string.into(),
            coded_width: width,
            coded_height: height,
            ..Default::default()
          })
          .unwrap();
          let wanted = software_threads(
            &DecoderPlan {
              stream_size: Some(LARGE),
              ..plan.clone()
            },
            None,
          );
          let mut session = DecoderSession::open_with(plan, scarce).unwrap();
          let mut frames = Vec::new();
          for chunk in &chunks {
            session.decode(chunk, &mut frames).unwrap();
          }
          session.drain(&mut frames).unwrap();
          assert_eq!(timestamps(&frames), expected(6), "{codec:?}");
          let opened = OPENED.take();
          if decoders == 1 {
            assert_eq!(opened.len(), 1);
          } else if codec == VideoCodec::Hevc && width.is_some() {
            // It has parameter sets that may not come again, so it keeps the threads for the config.
            assert_eq!(opened.len(), 1);
          } else {
            assert_eq!(opened.last(), Some(&wanted), "{codec:?}");
          }
        }
      }
    }
  }

  #[test]
  fn vp9_can_change_its_size_without_a_key_frame() {
    let config = VideoDecoderConfig {
      codec: "vp09.00.40.08".into(),
      ..Default::default()
    };
    // As if the key frame had been smaller or larger
    for size_before in [(160, 96), (640, 384)] {
      let plan = DecoderPlan::resolve(&config).unwrap();
      let mut session = DecoderSession::open_with(plan, open_context).unwrap();
      let mut frames = Vec::new();
      for chunk in encoded(VideoCodec::Vp9, (320, 192), 0) {
        session.decode(&chunk, &mut frames).unwrap();
        session.plan.stream_size = Some(size_before);
      }
      session.drain(&mut frames).unwrap();
      assert_eq!(session.plan.stream_size, Some((320, 192)));
    }
  }

  #[test]
  fn a_decoder_waits_for_no_frame_that_does_not_come() {
    let mut session = DecoderSession::open(vp9_plan()).unwrap();
    let chunk = |timestamp, optional| ChunkMeta {
      timestamp,
      duration: None,
      remaining: 1,
      optional,
      started: false,
    };
    // The first two were left out. After the frame at 90 the stream goes back to 0.
    session.pending.0 = [
      (1, chunk(50, true)),
      (2, chunk(60, true)),
      (3, chunk(80, false)),
      (5, chunk(0, false)),
      (6, chunk(10, false)),
    ]
    .into();
    assert_eq!(session.frames_to_come(), 5);
    for (seq, timestamp) in [(4, 90), (4, 0)] {
      session.last_frame = Some(LastFrame { seq, timestamp });
      let late = usize::from(timestamp <= 80);
      assert_eq!(session.frames_to_come(), 2 + late);
    }
  }

  #[test]
  fn too_few_threads_are_an_error_only_without_a_decoder_that_fits() {
    // The decoder is open before the first SPS comes. It holds back more than it has to.
    LEFT.set(1);
    let mut session = DecoderSession::open_with(plan(false), scarce).unwrap();
    let mut frames = Vec::new();
    for chunk in &chunks() {
      session.decode(chunk, &mut frames).unwrap();
    }
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(10));

    // The one for the first SPS holds nothing back. The next SPS does not say how much it has to be.
    LEFT.set(2);
    let mut session = DecoderSession::open_with(plan(false), scarce).unwrap();
    let mut frames = Vec::new();
    for chunk in &chunks() {
      session.decode(chunk, &mut frames).unwrap();
    }
    let sps = Bits::default().u(77, 8).u(0, 8).u(30, 8).ue(0).ue(4).ue(0);
    let sps = sps.ue(4).ue(1).u(0, 1).ue(0).ue(0).u(0b11, 2).u(0, 2);
    let next = SharedChunk::new(EncodedVideoChunkInner {
      data: EncodedData::Bytes(to_annexb(&[
        &sps.nal(&[0x67]),
        &[0x68, 0xce, 0x3c, 0x80],
        &[0x65, 0x88],
      ])),
      chunk_type: EncodedVideoChunkType::Key,
      timestamp_us: 10_000,
      duration_us: None,
      dts_us: None,
    });
    let error = session.decode(&next, &mut frames).unwrap_err();
    assert!(error.starts_with("OperationError: "), "{error}");
    assert_eq!(timestamps(&frames), expected(10));
  }

  /// Linux and Windows have NVDEC or Direct3D in the archives of this package.
  #[test]
  #[cfg(any(
    target_os = "macos",
    windows,
    all(
      target_env = "gnu",
      any(target_arch = "x86_64", target_arch = "aarch64")
    )
  ))]
  fn prefer_hardware_reaches_a_decoder_of_the_published_archives() {
    for (codec, expected) in [
      ("avc1.64000b", true),
      ("hvc1.1.6.L93.B0", true),
      ("av01.0.04M.08", true),
      ("vp09.00.10.08", true),
      ("vp8", cfg!(target_os = "linux")),
    ] {
      let plan = DecoderPlan::resolve(&VideoDecoderConfig {
        codec: codec.into(),
        hardware_acceleration: crate::webcodecs::HardwareAcceleration::PreferHardware,
        ..Default::default()
      })
      .unwrap();
      let built = |device| CodecContext::hw_decoder_format(plan.codec, device).is_some();
      let any = plan.hardware.iter().copied().any(built);
      assert!(any || !expected, "{codec}");
    }
    assert_eq!(plan(false).hardware, []);
  }

  /// Grey VP9 key frames of 64x48 and 128x128
  const VP9_SMALL: &[u8] = &[
    0x82, 0x49, 0x83, 0x42, 0x40, 0x03, 0xf0, 0x02, 0xf6, 0x06, 0x38, 0x24, 0x1c, 0x18, 0x3a, 0x00,
    0x00, 0x20, 0x40, 0x00, 0x70, 0x62, 0x55, 0xc0, 0x00,
  ];
  const VP9_LARGE: &[u8] = &[
    0x82, 0x49, 0x83, 0x42, 0x40, 0x07, 0xf0, 0x07, 0xf6, 0x16, 0x38, 0x24, 0x1c, 0x18, 0xe0, 0x00,
    0x00, 0x20, 0x40, 0x00, 0x70, 0x69, 0x0d, 0x65, 0x81, 0x93, 0x7b, 0xc8, 0x00,
  ];

  fn vp9_plan() -> DecoderPlan {
    DecoderPlan::resolve(&VideoDecoderConfig {
      codec: "vp09.00.10.08".into(),
      ..Default::default()
    })
    .unwrap()
  }

  /// Hardware gives NV12, which has no variant with alpha.
  #[test]
  fn a_picture_from_hardware_keeps_its_alpha() {
    let mut session = DecoderSession::open(vp9_plan()).unwrap();
    session.push_alpha(1, VP9_SMALL).unwrap();
    session.pending.0.insert(
      1,
      ChunkMeta {
        timestamp: 70,
        duration: None,
        remaining: 1,
        optional: false,
        started: false,
      },
    );
    let mut picture = Frame::new_video(64, 48, AVPixelFormat::Nv12).unwrap();
    picture.set_opaque(1);
    picture.set_pts(70);
    let mut frames = Vec::new();
    session.finish_frames(vec![picture], &mut frames).unwrap();
    assert_eq!(frames[0].format(), Some(VideoPixelFormat::I420A));
    assert_eq!(timestamps(&frames), [70]);
  }

  #[test]
  fn alpha_is_decoded_when_its_picture_comes_out() {
    let mut alpha = AlphaDecoder::open(&vp9_plan()).unwrap();
    let picture = |width, height| Frame::new_video(width, height, AVPixelFormat::Yuv420p).unwrap();
    alpha.push(0, VP9_SMALL).unwrap();
    assert!(alpha.decode(0, &picture(33, 48)).unwrap().is_some());
    // Picture 1 is not shown, and 3 has no alpha.
    for seq in [1, 2, 4] {
      alpha.push(seq, VP9_SMALL).unwrap();
    }
    let decoded = alpha.decode(2, &picture(64, 48)).unwrap().unwrap();
    assert_eq!((decoded.width(), decoded.height()), (64, 48));
    assert!(alpha.decode(3, &picture(64, 48)).unwrap().is_none());
    assert_eq!(alpha.waiting.len(), 1);

    // Larger than any picture so far
    alpha.push(5, VP9_LARGE).unwrap();
    assert!(alpha.decode(5, &picture(64, 48)).is_err());
    alpha.push(6, VP9_LARGE).unwrap();
    assert!(alpha.decode(6, &picture(128, 128)).unwrap().is_some());

    // No picture ever comes out
    for seq in 0..MAX_PENDING as u64 {
      alpha.push(7 + seq, VP9_SMALL).unwrap();
    }
    assert!(alpha.push(99, VP9_SMALL).is_err());
    assert_eq!(alpha.waiting.len(), MAX_PENDING);
  }

  #[test]
  fn a_decoder_that_gives_nothing_is_an_error() {
    let silent_session = || {
      let mut session = DecoderSession::open(plan(false)).unwrap();
      session.context = silent();
      session.sps = h264_in_band_sps(&nals(H264, NalFraming::AnnexB));
      session
    };
    let chunk = &chunks()[0];
    let mut frames = Vec::new();
    let mut session = silent_session();
    session.decode(chunk, &mut frames).unwrap();
    session.context.flush();
    let error = session.drain(&mut frames).unwrap_err();
    assert!(error.contains("no frame for any chunk"));

    // It does not take a flush to find out, also when each chunk alone may be without a frame, and
    // the list of chunks does not grow without end.
    let mut session = silent_session();
    for seq in 0..MAX_PENDING as u64 + 1 {
      session.pending.0.insert(
        seq,
        ChunkMeta {
          timestamp: 0,
          duration: None,
          remaining: 1,
          optional: true,
          started: false,
        },
      );
    }
    assert!(session.give_up_all_but(MAX_PENDING).is_err());
    session.last_frame = Some(LastFrame {
      seq: 0,
      timestamp: 0,
    });
    assert!(session.give_up_all_but(MAX_PENDING).is_ok());
    assert_eq!(session.pending.0.len(), MAX_PENDING);
    assert_eq!(frames.len(), 0);

    // Once there was a frame, others may be missing.
    session.last_frame = Some(LastFrame {
      seq: 0,
      timestamp: 0,
    });
    assert_eq!(session.give_up_all_but(0), Ok(()));
  }

  #[test]
  fn software_decodes_again_what_hardware_gave_nothing_for() {
    let sps = h264_in_band_sps(&nals(H264, NalFraming::AnnexB));
    let mut session = on_broken_hardware(silent());
    session.sps = sps;
    let mut frames = Vec::new();
    let chunks = chunks();
    for chunk in &chunks[..SILENT_HARDWARE_CHUNKS - 1] {
      session.decode(chunk, &mut frames).unwrap();
    }
    assert_eq!(frames.len(), 0);
    session
      .decode(&chunks[SILENT_HARDWARE_CHUNKS - 1], &mut frames)
      .unwrap();
    assert!(session.hardware_trial.is_none());
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(10));

    // The stream ends before that, and the drain gives nothing either.
    let mut session = on_broken_hardware(silent());
    session.sps = sps;
    let mut frames = Vec::new();
    for chunk in &chunks[..3] {
      session.decode(chunk, &mut frames).unwrap();
    }
    session.context.flush();
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(3));
  }

  fn decoded(seq: u64, pts: i64, duration: i64) -> Frame {
    let mut frame = Frame::new().unwrap();
    frame.set_opaque(seq as usize);
    frame.set_pts(pts);
    frame.set_duration(duration);
    frame
  }

  #[test]
  fn frames_are_matched_to_their_chunks() {
    let pending = |entries: &[(u64, i64, u32)]| {
      PendingChunks(
        entries
          .iter()
          .map(|&(seq, timestamp, remaining)| {
            let duration = Some(seq as i64);
            (
              seq,
              ChunkMeta {
                timestamp,
                duration,
                remaining,
                optional: false,
                started: false,
              },
            )
          })
          .collect(),
      )
    };
    let origin = |seq, timestamp, duration| FrameOrigin {
      seq,
      timestamp,
      duration,
    };

    // By number, also when timestamps repeat
    let mut chunks = pending(&[(1, 70, 1), (2, 70, 1)]);
    assert_eq!(
      chunks.origin_of(&decoded(2, 70, 0)),
      origin(Some(2), 70, Some(2))
    );
    assert_eq!(
      chunks.origin_of(&decoded(1, 70, 0)),
      origin(Some(1), 70, Some(1))
    );
    assert!(chunks.0.is_empty());

    // A superframe gives two frames with one number.
    let mut chunks = pending(&[(1, 70, 2)]);
    for _ in 0..2 {
      assert_eq!(
        chunks.origin_of(&decoded(1, 70, 0)),
        origin(Some(1), 70, Some(1))
      );
    }
    assert!(chunks.0.is_empty());

    // show_existing_frame: number and duration are of the chunk that made the picture, which was
    // shown before (3) or never (not pending). The PTS is of the chunk that shows it.
    let mut chunks = pending(&[(3, 50, 1), (4, 90, 1)]);
    assert_eq!(
      chunks.origin_of(&decoded(3, 90, 8)),
      origin(Some(4), 90, Some(4))
    );
    let mut chunks = pending(&[(4, 90, 1)]);
    assert_eq!(
      chunks.origin_of(&decoded(1, 90, 8)),
      origin(Some(4), 90, Some(4))
    );

    // No number: by PTS, then the oldest
    let mut chunks = pending(&[(1, 10, 1), (2, 20, 1), (3, 30, 1)]);
    assert_eq!(
      chunks.origin_of(&decoded(0, 20, 0)),
      origin(Some(2), 20, Some(2))
    );
    assert_eq!(
      chunks.origin_of(&decoded(0, AV_NOPTS_VALUE, 0)),
      origin(Some(1), 10, Some(1))
    );
    assert_eq!(
      chunks.origin_of(&decoded(0, 99, 5)),
      origin(None, 99, Some(5))
    );
  }
}
