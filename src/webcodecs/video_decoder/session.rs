//! One running decoder: the FFmpeg side of VideoDecoder, without any JS.
//!
//! The worker thread owns it. Chunks go in, finished VideoFrames come out, and everything about
//! how FFmpeg is driven stays in here: opening (`open_context` is the only place that does it),
//! how many frames it may hold back, matching frames to chunks, alpha, and replacing a hardware
//! decoder that turns out not to work.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use crate::codec::{
  CodecContext, CodecError, CodecResult, DecoderConfig, Frame, Packet, download_hw_frame,
};
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVHWDeviceType};
use crate::webcodecs::bitstream::h264::H264Sps;
use crate::webcodecs::bitstream::nal::{has_valid_nal, to_framing};
use crate::webcodecs::bitstream::{display_event_count, h264_in_band_sps};
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::encoded_video_chunk::InternalSlice;
use crate::webcodecs::{EncodedVideoChunkInner, EncodedVideoChunkType, VideoFrame};
use napi::bindgen_prelude::Either;

use super::color::complete_color;
use super::config::DecoderPlan;

/// The data of an EncodedVideoChunk, shared with JS.
pub(super) type SharedChunk = Arc<RwLock<Option<EncodedVideoChunkInner>>>;

/// Chunks a hardware decoder may take without giving a frame before it is replaced. H.264 and HEVC
/// hold back 4 to 8 frames in normal use.
const SILENT_HARDWARE_CHUNKS: usize = 10;

/// H.264 frames to hold back when nothing says how far the stream reorders. FFmpeg's own guess
/// starts at none and loses a frame when a B-pyramid proves it wrong; two covers the pyramids
/// encoders make.
const UNKNOWN_REORDER_DEPTH: u8 = 2;

/// The hardware device type of the platform.
const PLATFORM_DEVICE: AVHWDeviceType = if cfg!(target_os = "macos") {
  AVHWDeviceType::Videotoolbox
} else if cfg!(target_os = "linux") {
  AVHWDeviceType::Vaapi
} else if cfg!(target_os = "windows") {
  AVHWDeviceType::D3d11va
} else {
  AVHWDeviceType::Cuda
};

/// Threads for a picture size: one per eighth of a 1080p picture, from 2 to 16, but at most one more
/// than there are cores, as FFmpeg does itself. Each frame thread holds back one more frame, so a
/// small picture gets few.
fn thread_count(pixels: u64, cores: usize) -> u32 {
  const PIXELS_PER_THREAD: u64 = 1920 * 1080 / 8;
  let wanted = pixels.div_ceil(PIXELS_PER_THREAD).clamp(2, 16);
  wanted.min(cores as u64 + 1) as u32
}

/// H.264: how many frames the decoder holds back from the start (see also `expect_pyramid`).
fn initial_reorder_depth(sps: Option<H264Sps>, low_delay: bool) -> u8 {
  match sps.and_then(|sps| sps.reorder_depth) {
    Some(frames) => frames,
    None if low_delay => 0,
    None => UNKNOWN_REORDER_DEPTH,
  }
}

/// Opens a decoder for the plan. `sps`: what is known about an H.264 stream by now.
fn open_context(
  plan: &DecoderPlan,
  sps: Option<H264Sps>,
  hardware: bool,
) -> CodecResult<CodecContext> {
  let (mut context, threads) = if hardware {
    // Frame threads race with the flush of a hardware decoder, and gain nothing.
    (
      CodecContext::new_hw_decoder(plan.codec, PLATFORM_DEVICE)?,
      1,
    )
  } else {
    let (width, height) = plan
      .coded_size
      .or(sps.map(|sps| (sps.width, sps.height)))
      .unwrap_or((1920, 1080));
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    (
      CodecContext::new_decoder(plan.codec)?,
      thread_count(u64::from(width) * u64::from(height), cores),
    )
  };
  context.configure_decoder(&DecoderConfig {
    codec_id: plan.codec,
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
  /// Frames the chunk will still give. A VP9 superframe gives one per visible constituent, all
  /// with the chunk's number.
  remaining: u32,
}

/// The chunk a decoded frame belongs to.
#[derive(Debug, PartialEq, Eq)]
struct FrameOrigin {
  /// `None` when no pending chunk matches.
  seq: Option<u64>,
  timestamp: i64,
  duration: Option<i64>,
}

#[derive(Default)]
struct PendingChunks(BTreeMap<u64, ChunkMeta>);

impl PendingChunks {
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
  let Either::B(packet) = &chunk.data else {
    return None;
  };
  let (id, data) = packet
    .get_matroska_blockadditional()?
    .split_first_chunk::<8>()?;
  (u64::from_be_bytes(*id) == ALPHA_BLOCK_ID && !data.is_empty()).then_some(data)
}

/// Decodes the alpha stream of a VP8/VP9 video. Its frames wait here for the picture they belong
/// to, which frame threads give back later.
struct AlphaDecoder {
  context: CodecContext,
  frames: BTreeMap<u64, Frame>,
}

impl AlphaDecoder {
  fn open(plan: &DecoderPlan) -> CodecResult<Self> {
    let plan = DecoderPlan {
      description: None,
      low_delay: true,
      ..plan.clone()
    };
    Ok(Self {
      context: open_context(&plan, None, false)?,
      frames: BTreeMap::new(),
    })
  }

  fn decode(&mut self, seq: u64, data: &[u8]) -> CodecResult<()> {
    let mut packet = Packet::new()?;
    packet.copy_data_from(data)?;
    if let Some(frame) = self.context.decode(Some(&packet))?.pop() {
      self.frames.insert(seq, frame);
    }
    Ok(())
  }

  /// The alpha of the picture made from chunk `seq`. Pictures come out in decoding order, so
  /// older alpha has no use any more.
  fn frame(&mut self, seq: u64) -> Option<&Frame> {
    self.frames = self.frames.split_off(&seq);
    self.frames.get(&seq)
  }

  fn clear(&mut self) {
    self.frames.clear();
    self.context.flush();
  }
}

/// Errors become the EncodingError that closes the decoder.
type DecodeResult = Result<(), String>;

pub(super) struct DecoderSession {
  plan: DecoderPlan,
  context: CodecContext,
  /// The context runs on a hardware device.
  hardware: bool,
  /// What the open context knows about an H.264 stream.
  sps: Option<H264Sps>,
  /// The context got no packet since it was opened or flushed.
  idle: bool,
  pending: PendingChunks,
  next_seq: u64,
  alpha: Option<AlphaDecoder>,
  /// Whether a frame came out without the alpha its chunk had, because no pixel format holds it.
  alpha_dropped: bool,
  /// The context runs on hardware that has not given a frame yet: every chunk it got, to decode
  /// again in software if it never does.
  hardware_trial: Option<Vec<SharedChunk>>,
}

impl DecoderSession {
  pub(super) fn open(plan: DecoderPlan) -> CodecResult<Self> {
    let on_hardware = if plan.prefer_hardware {
      open_context(&plan, plan.sps, true)
        .inspect_err(|error| {
          tracing::debug!(target: "webcodecs", codec = ?plan.codec, %error, "No hardware decoder, using software");
        })
        .ok()
    } else {
      None
    };
    let hardware = on_hardware.is_some();
    let context = match on_hardware {
      Some(context) => context,
      None => open_context(&plan, plan.sps, false)?,
    };
    Ok(Self {
      sps: plan.sps,
      plan,
      context,
      hardware,
      idle: true,
      pending: PendingChunks::default(),
      next_seq: 1,
      alpha: None,
      alpha_dropped: false,
      hardware_trial: hardware.then(Vec::new),
    })
  }

  /// Decodes a chunk and appends the frames that come out, which may belong to earlier chunks.
  /// `out` also has the frames from before an error.
  pub(super) fn decode(&mut self, chunk: &SharedChunk, out: &mut Vec<VideoFrame>) -> DecodeResult {
    let before = out.len();
    let result = self.decode_chunk(chunk, out);
    let Some(trial) = self.hardware_trial.as_mut() else {
      return result;
    };
    trial.push(chunk.clone());
    let silent = trial.len() >= SILENT_HARDWARE_CHUNKS;
    if out.len() > before {
      self.hardware_trial = None;
      return result;
    }
    match result {
      Err(error) => self.replace_hardware(&error, out),
      Ok(()) if silent => self.replace_hardware("no output", out),
      Ok(()) => Ok(()),
    }
  }

  /// Gets every frame out of the decoder and leaves it ready for a key frame.
  pub(super) fn drain(&mut self, out: &mut Vec<VideoFrame>) -> DecodeResult {
    if self.idle {
      return Ok(());
    }
    let before = out.len();
    let result = self.drain_context(out);
    if self.hardware_trial.is_none() || out.len() > before {
      return result;
    }
    // A stream too short for the silence to show in decode().
    self.replace_hardware(result.err().as_deref().unwrap_or("no output"), out)?;
    self.drain_context(out)
  }

  /// The hardware decoder never gave a frame: starts over in software.
  fn replace_hardware(&mut self, reason: &str, out: &mut Vec<VideoFrame>) -> DecodeResult {
    let chunks = self.hardware_trial.take().unwrap_or_default();
    tracing::warn!(target: "webcodecs", codec = ?self.plan.codec, reason, "Hardware decoder failed, decoding in software");
    self.hardware = false;
    self.reopen(self.sps)?;
    for chunk in &chunks {
      self.decode_chunk(chunk, out)?;
    }
    Ok(())
  }

  /// Replaces the context, whose pending chunks are given up.
  fn reopen(&mut self, sps: Option<H264Sps>) -> DecodeResult {
    self.context = open_context(&self.plan, sps, self.hardware)
      .map_err(|error| format!("Failed to open decoder: {error}"))?;
    self.sps = sps;
    self.idle = true;
    self.pending = PendingChunks::default();
    self.alpha = None;
    Ok(())
  }

  fn decode_chunk(&mut self, chunk: &SharedChunk, out: &mut Vec<VideoFrame>) -> DecodeResult {
    let chunk = chunk.read().map_err(|_| "Lock poisoned")?;
    let chunk = chunk.as_ref().ok_or("Chunk is closed")?;
    let data = chunk.data.as_slice();
    if data.is_empty() {
      return Err("Cannot decode empty frame data".into());
    }
    let data = to_framing(data, self.plan.framing);
    // FFmpeg skips damaged NAL units, and for HEVC it does not say so when nothing is left.
    if self.plan.codec == AVCodecID::Hevc && !has_valid_nal(&data, self.plan.framing) {
      return Err("The chunk has no valid NAL unit".into());
    }
    if self.plan.codec == AVCodecID::H264 && chunk.chunk_type == EncodedVideoChunkType::Key {
      self.follow_in_band_sps(&data, out)?;
    }

    let seq = self.next_seq;
    self.next_seq += 1;
    let remaining = display_event_count(self.plan.codec, &data);
    // An invisible VP9 frame is not pending: a later show_existing_frame chunk outputs it, and
    // its entry could win the match by PTS against that chunk.
    if remaining > 0 {
      self.pending.0.insert(
        seq,
        ChunkMeta {
          timestamp: chunk.timestamp_us,
          duration: chunk.duration_us,
          remaining,
        },
      );
    }
    if matches!(self.plan.codec, AVCodecID::Vp8 | AVCodecID::Vp9)
      && let Some(alpha) = alpha_data(chunk)
    {
      self
        .decode_alpha(seq, alpha)
        .map_err(|error| format!("Failed to decode the alpha channel: {error}"))?;
    }

    let packet = make_packet(chunk, &data, seq).map_err(|error| error.to_string())?;
    let mut frames = Vec::new();
    self.idle = false;
    let result = self.context.decode_into(Some(&packet), &mut frames);
    self.expect_pyramid();
    self.finish_frames(frames, out)?;
    result.map_err(|error| format!("Decode failed: {error}"))
  }

  /// H.264 without an avcC: the key frame's own SPS says how much the decoder must hold back, and
  /// that is set when it is opened. Between two streams it is opened again for a new SPS, within
  /// one only when it would hold back too little.
  fn follow_in_band_sps(&mut self, data: &[u8], out: &mut Vec<VideoFrame>) -> DecodeResult {
    let Some(sps) = h264_in_band_sps(data, self.plan.framing) else {
      return Ok(());
    };
    let depth = |sps| initial_reorder_depth(sps, self.plan.low_delay);
    let stale = if self.idle {
      self.sps != Some(sps)
    } else {
      depth(Some(sps)) > depth(self.sps)
    };
    if !stale {
      return Ok(());
    }
    if !self.idle {
      self.drain_context(out)?;
    }
    self.reopen(Some(sps))
  }

  /// H.264 at low delay starts with no frame held back when nothing says that the stream reorders.
  /// FFmpeg raises that to one at the first picture that skips ahead in output order. If the
  /// pictures it skips are a pyramid, one is not enough, and by the time FFmpeg sees that a frame
  /// is lost. Only valid without frame threads, whose contexts have a copy each.
  fn expect_pyramid(&mut self) {
    if self.plan.codec == AVCodecID::H264
      && self.plan.low_delay
      && self.sps.and_then(|sps| sps.reorder_depth).is_none()
      && (1..i32::from(UNKNOWN_REORDER_DEPTH)).contains(&self.context.reorder_depth())
    {
      self.context.set_reorder_depth(UNKNOWN_REORDER_DEPTH);
    }
  }

  fn decode_alpha(&mut self, seq: u64, data: &[u8]) -> CodecResult<()> {
    if self.alpha.is_none() {
      self.alpha = Some(AlphaDecoder::open(&self.plan)?);
    }
    match self.alpha.as_mut() {
      Some(alpha) => alpha.decode(seq, data),
      None => Ok(()),
    }
  }

  fn drain_context(&mut self, out: &mut Vec<VideoFrame>) -> DecodeResult {
    let mut frames = Vec::new();
    let result = self.context.drain_into(&mut frames);
    self.finish_frames(frames, out)?;
    result.map_err(|error| format!("Flush failed: {error}"))?;
    let without_frame = std::mem::take(&mut self.pending).0.len();
    if without_frame > 0 {
      match self.plan.codec {
        // The second field of a frame, a picture that refers to frames before a recovery point, or
        // a VP8 frame that is not shown.
        AVCodecID::H264 | AVCodecID::Hevc | AVCodecID::Vp8 => {
          tracing::debug!(target: "webcodecs", chunks = without_frame, "Chunks without a frame");
        }
        codec => {
          tracing::warn!(target: "webcodecs", ?codec, chunks = without_frame, "The decoder gave no frame for some chunks");
        }
      }
    }
    if let Some(alpha) = self.alpha.as_mut() {
      alpha.clear();
    }
    self.context.flush();
    self.idle = true;
    Ok(())
  }

  /// Turns decoded frames into VideoFrames.
  fn finish_frames(&mut self, frames: Vec<Frame>, out: &mut Vec<VideoFrame>) -> DecodeResult {
    for frame in frames {
      let origin = self.pending.origin_of(&frame);
      let mut frame = if frame.format().is_hardware() {
        download_hw_frame(&frame)
          .map_err(|error| format!("Failed to download hardware frame: {error}"))?
      } else {
        frame
      };
      complete_color(self.plan.codec, &mut frame);
      if let Some(seq) = origin.seq {
        self
          .attach_alpha(seq, &mut frame)
          .map_err(|error| format!("Failed to add the alpha channel: {error}"))?;
      }
      let (frame, format) = decoded_frame_format(frame, DecodedSource::Video)
        .map_err(|error| format!("Failed to convert decoded frame: {error}"))?;
      let frame = self
        .plan
        .presentation
        .wrap(frame, format, origin.timestamp, origin.duration)
        .map_err(|error| error.reason.clone())?;
      out.push(frame);
    }
    Ok(())
  }

  fn attach_alpha(&mut self, seq: u64, frame: &mut Frame) -> CodecResult<()> {
    let Some(alpha) = self.alpha.as_mut().and_then(|alpha| alpha.frame(seq)) else {
      return Ok(());
    };
    match frame.attach_alpha(alpha) {
      Err(CodecError::UnsupportedPixelFormat(format)) => {
        if !self.alpha_dropped {
          self.alpha_dropped = true;
          tracing::warn!(target: "webcodecs", ?format, "No VideoPixelFormat has this format with alpha, the alpha channel is dropped");
        }
        Ok(())
      }
      result => result,
    }
  }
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
  use super::*;
  use crate::webcodecs::VideoDecoderConfig;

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
        Arc::new(RwLock::new(Some(EncodedVideoChunkInner {
          data: Either::A(data.to_vec()),
          chunk_type: if i == 0 {
            EncodedVideoChunkType::Key
          } else {
            EncodedVideoChunkType::Delta
          },
          timestamp_us: i as i64 * 1000,
          duration_us: Some(1000),
          dts_us: None,
          original_pts: None,
        })))
      })
      .collect()
  }

  fn plan(low_delay: bool) -> DecoderPlan {
    let config = VideoDecoderConfig {
      codec: Some("avc1.64000b".into()),
      optimize_for_latency: Some(low_delay),
      ..Default::default()
    };
    DecoderPlan::resolve(&config).unwrap()
  }

  fn timestamps(frames: &[VideoFrame]) -> Vec<i64> {
    frames
      .iter()
      .map(|frame| frame.timestamp().unwrap())
      .collect()
  }

  fn expected(count: i64) -> Vec<i64> {
    (0..count).map(|i| i * 1000).collect()
  }

  #[test]
  fn threads_follow_the_picture_size() {
    let threads = |width: u64, height: u64| thread_count(width * height, 64);
    assert_eq!(threads(320, 240), 2);
    assert_eq!(threads(1280, 720), 4);
    assert_eq!(threads(1920, 1080), 8);
    assert_eq!(threads(3840, 2160), 16);
    assert_eq!(threads(7680, 4320), 16);
    assert_eq!(thread_count(3840 * 2160, 4), 5);
    assert_eq!(thread_count(320 * 240, 1), 2);
  }

  #[test]
  fn the_reorder_depth_is_only_guessed_when_the_stream_does_not_say() {
    let sps = |reorder_depth| {
      Some(H264Sps {
        width: 320,
        height: 240,
        reorder_depth,
        chroma_format_idc: 1,
        luma_depth: 8,
        chroma_depth: 8,
      })
    };
    for low_delay in [false, true] {
      assert_eq!(initial_reorder_depth(sps(Some(0)), low_delay), 0);
      assert_eq!(initial_reorder_depth(sps(Some(3)), low_delay), 3);
    }
    assert_eq!(initial_reorder_depth(sps(None), false), 2);
    assert_eq!(initial_reorder_depth(None, false), 2);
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
      assert_eq!(frames[0].duration().unwrap(), Some(1000));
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
    let mut session = on_broken_hardware(open_context(&vp8, None, false).unwrap());
    let mut frames = Vec::new();
    for chunk in &chunks() {
      session.decode(chunk, &mut frames).unwrap();
    }
    session.drain(&mut frames).unwrap();
    assert_eq!(timestamps(&frames), expected(10));
  }

  #[test]
  fn software_decodes_again_what_hardware_gave_nothing_for() {
    // Holds back 16 frames, more than there are.
    let silent = || {
      let mut context = CodecContext::new_decoder(AVCodecID::H264).unwrap();
      context
        .configure_decoder(&DecoderConfig {
          codec_id: AVCodecID::H264,
          thread_count: 1,
          ..Default::default()
        })
        .unwrap();
      context.set_reorder_depth(16);
      context.open().unwrap();
      context
    };
    let sps = h264_in_band_sps(H264, crate::webcodecs::bitstream::NalFraming::AnnexB);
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
