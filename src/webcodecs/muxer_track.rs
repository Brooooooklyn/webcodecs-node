//! The tracks of a muxer: what a chunk has to be for its track, and what becomes of it.
//!
//! `step()` makes a packet of a chunk and does all checks. `take()` then changes the track, so a
//! chunk that is refused leaves no trace.

use crate::codec::audio::OpusHead;
use crate::codec::decode_order::{
  ChunkTimes, TimeError, TimelineRules, Times, TrackTimes, from_microseconds,
};
use crate::codec::demuxer::StreamColor;
use crate::codec::muxer::{
  AudioStreamConfig, ContainerFormat, MuxerContext, Presentation, VideoStreamConfig,
};
use crate::codec::{CodecError, Packet};
use crate::ffi::{AVCodecID, AVPixelFormat, AVRational, AVSampleFormat};
use crate::webcodecs::bitstream::av1;
use crate::webcodecs::bitstream::hevc::{self, Hvcc};
use crate::webcodecs::bitstream::nal::{length_prefixed_nals, to_annexb};
use crate::webcodecs::bitstream::reorder_depth;
use crate::webcodecs::container_codec::is_same_aspect;
use crate::webcodecs::error::{codec_error, failed};
use crate::webcodecs::hevc_sample_entry::{HevcSampleEntry, Hvc1Context};
use crate::webcodecs::muxer_config::{
  AudioDecoderConfigJs, AudioTrackConfig, VideoDecoderConfigJs, VideoTrackConfig,
};
use crate::webcodecs::muxer_extradata::{
  AudioTrackParameters, adts_header_len, audio_extradata, bits_per_sample, needs_description,
  same_configuration, video_extradata,
};
use crate::webcodecs::orientation::Orientation;
use napi::bindgen_prelude::*;
use std::collections::{HashSet, VecDeque};

/// Duration of a frame that nothing tells the duration of, in microseconds
const DEFAULT_FRAME_DURATION: i64 = 33_333;

/// How many descriptions a track can have. FFmpeg does not open an MP4 file with more, and
/// compares each new one with all of them.
const MAX_DESCRIPTIONS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
  Video,
  Audio,
}

impl TrackKind {
  pub fn name(self) -> &'static str {
    match self {
      Self::Video => "video",
      Self::Audio => "audio",
    }
  }
}

/// The file that a muxer writes
#[derive(Clone, Copy)]
pub struct Target {
  pub format: ContainerFormat,
  pub fragmented: bool,
}

impl Target {
  pub fn is_mp4(self) -> bool {
    self.format == ContainerFormat::Mp4
  }

  /// Whether the track headers are written last. Such a file can also hold
  /// several descriptions of a track.
  pub fn has_late_header(self) -> bool {
    self.is_mp4() && !self.fragmented
  }

  fn name(self) -> String {
    let fragmented = if self.fragmented { "fragmented " } else { "" };
    format!("{fragmented}{}", self.format.name())
  }

  /// The times of a track. `time_base` is for MP4: Matroska counts milliseconds.
  fn times(self, time_base: AVRational, usual_duration: i64) -> TrackTimes {
    if self.is_mp4() {
      let rules = TimelineRules {
        min_step: 1,
        // FFmpeg's MP4 muxer makes up another time when it is longer
        limit: i64::from(i32::MAX) - 1,
      };
      let mut times = TrackTimes::new(time_base, rules, usual_duration);
      // FFmpeg cuts an earlier start to 32 bits in the edit list
      times.set_start(-i64::from(i32::MAX));
      times
    } else {
      let rules = TimelineRules {
        min_step: 0,
        limit: i64::MAX / 2,
      };
      TrackTimes::new(AVRational::new(1, 1000), rules, usual_duration)
    }
  }
}

/// The stream of FFmpeg that the packets of a track go to, once the header is written
pub struct Stream {
  pub index: i32,
  /// What to add to all timestamps, in units of the stream
  pub shift: i64,
  /// Time by which decode timestamps are given to FFmpeg too early. It puts the packets of all
  /// tracks in the order of these, but does not see what the container adds to those of another
  /// one.
  pub lead: i64,
}

/// A packet with the times of its stream
pub struct Ready {
  pub kind: TrackKind,
  /// When it is decoded, in microseconds
  pub time: i64,
  pub packet: Packet,
}

/// A description that comes into use
struct Change {
  /// As chunks and configs have it
  extradata: Option<Vec<u8>>,
  /// As FFmpeg needs it
  for_ffmpeg: Vec<u8>,
  place: Place,
}

/// How FFmpeg gets to know of a description
#[derive(Clone, Copy)]
enum Place {
  /// The header is still to be written
  Header,
  /// The stream has had no packet, and its header comes last
  Stream(i32),
  /// It is for the packet that comes with it, and those after that
  Packet,
}

/// What a chunk makes of its track
struct Step {
  packet: Packet,
  times: TrackTimes,
  /// The times of the packets that are ready with this one
  ready: Vec<Times>,
  change: Option<Change>,
  /// The description that came with the chunk
  given: Option<Vec<u8>>,
}

/// What video and audio tracks have in common
pub struct Track {
  pub kind: TrackKind,
  pub codec_id: AVCodecID,
  /// The description of the track config
  pub description: Option<Vec<u8>>,
  /// The last description that came with a chunk
  announced: Option<Vec<u8>>,
  /// The description in use. Known from the first chunk on, or when the header is written.
  extradata: Option<Vec<u8>>,
  /// All descriptions that were in use, in FFmpeg's form. The first one goes into the header.
  first_extradata: Option<Vec<u8>>,
  known_extradata: HashSet<Vec<u8>>,
  /// Set when FFmpeg needs Annex B, and the chunks have lengths of this size
  layered_lengths: Option<u8>,
  pub has_chunks: bool,
  pub times: TrackTimes,
  /// Packets whose times are not known yet
  held: VecDeque<Packet>,
  pub stream: Option<Stream>,
}

impl Track {
  fn new(
    kind: TrackKind,
    codec_id: AVCodecID,
    description: Option<Vec<u8>>,
    times: TrackTimes,
  ) -> Self {
    Self {
      kind,
      codec_id,
      description: description.filter(|data| !data.is_empty()),
      announced: None,
      extradata: None,
      first_extradata: None,
      known_extradata: HashSet::new(),
      layered_lengths: None,
      has_chunks: false,
      times,
      held: VecDeque::new(),
      stream: None,
    }
  }

  /// Whether a header can be written before this track has a chunk.
  pub fn is_described(&self) -> bool {
    self.has_chunks || self.description.is_some() || !needs_description(self.codec_id)
  }

  /// The description that comes with a chunk. A demuxer or an encoder marks a
  /// change of it on the packet.
  fn given_description<'a>(
    &self,
    config: Option<&'a Vec<u8>>,
    packet: &'a Packet,
  ) -> Option<&'a [u8]> {
    // An AV1 encoder leaves the bare sequence header there, which the picture
    // starts with anyway
    let is_record = |data: &&[u8]| self.codec_id != AVCodecID::Av1 || av1::is_av1c(data);
    let config = config.map(Vec::as_slice).filter(|data| !data.is_empty());
    config.or_else(|| packet.new_extradata().filter(is_record))
  }

  /// The description that decides what the track is from the next chunk on, when `given` comes with
  /// that. `None`: it stays as it is.
  fn next_description<'a>(&'a self, given: Option<&'a [u8]>) -> Option<Option<&'a [u8]>> {
    if self.has_chunks {
      return given
        .filter(|&data| self.announced.as_deref() != Some(data))
        .map(Some);
    }
    if let (Some(description), Some(given)) = (self.description.as_deref(), given)
      && description != given
    {
      tracing::warn!(
        target: "webcodecs",
        "The first chunk comes with another description than the track config, which is the one in use"
      );
    }
    Some(self.description.as_deref().or(given))
  }

  /// What it takes to use `extradata` from the next chunk on, or `None` when it is in use.
  fn change_to(&self, target: Target, extradata: Option<Vec<u8>>) -> Result<Option<Change>> {
    let is_same = if self.has_chunks {
      same_configuration(
        self.codec_id,
        self.extradata.as_deref(),
        extradata.as_deref(),
      )
    } else {
      self.extradata == extradata
    };
    if is_same {
      return Ok(None);
    }
    let for_ffmpeg = match layered_hvcc(self.codec_id, extradata.as_deref()) {
      Some((_, sets)) => sets,
      None => extradata.clone().unwrap_or_default(),
    };
    let place = match (&self.stream, self.has_chunks) {
      (None, false) => Place::Header,
      (Some(stream), false) if target.has_late_header() => Place::Stream(stream.index),
      (Some(_), false) => {
        return Err(failed(
          "The file header was written before the first chunk of this track. Pass its description in the track config",
        ));
      }
      (_, true) if target.has_late_header() => Place::Packet,
      (_, true) => {
        return Err(failed(format!(
          "The codec description changed mid-stream, which a {} file cannot represent",
          target.name()
        )));
      }
    };
    let is_full = self.known_extradata.len() >= MAX_DESCRIPTIONS;
    if is_full && !self.known_extradata.contains(&for_ffmpeg) {
      return Err(failed(format!(
        "The {} track has {MAX_DESCRIPTIONS} codec descriptions already, which is all that an MP4 file can hold",
        self.kind.name()
      )));
    }
    Ok(Some(Change {
      extradata,
      for_ffmpeg,
      place,
    }))
  }

  /// Use the description of the track config before any chunk is there.
  fn start_with(&mut self, target: Target, extradata: Option<Vec<u8>>) -> Result<()> {
    if let Some(change) = self.change_to(target, extradata)? {
      self.adopt(change);
    }
    Ok(())
  }

  fn adopt(&mut self, change: Change) {
    let Change {
      extradata,
      for_ffmpeg,
      ..
    } = change;
    self.layered_lengths = layered_hvcc(self.codec_id, extradata.as_deref()).map(|(size, _)| size);
    if !self.has_chunks {
      self.first_extradata = extradata.is_some().then(|| for_ffmpeg.clone());
    }
    self.known_extradata.insert(for_ffmpeg);
    self.extradata = extradata;
  }

  /// Do what `step` says and return the packets that are ready.
  fn take(
    &mut self,
    step: Step,
    muxer: &mut MuxerContext,
  ) -> std::result::Result<Vec<Ready>, CodecError> {
    let Step {
      mut packet,
      times,
      ready,
      change,
      given,
    } = step;
    // What the packet brings from an encoder or demuxer is not for FFmpeg
    let mut new_extradata = &[][..];
    if let Some(change) = &change {
      match change.place {
        Place::Header => {}
        Place::Stream(index) => muxer.set_extradata(index, &change.for_ffmpeg)?,
        Place::Packet => new_extradata = &change.for_ffmpeg,
      }
    }
    if !new_extradata.is_empty() || packet.new_extradata().is_some() {
      packet.set_new_extradata(new_extradata)?;
    }
    if let Some(change) = change {
      self.adopt(change);
    }
    self.announced = given.or(self.announced.take());
    self.has_chunks = true;
    self.times = times;
    self.held.push_back(packet);
    Ok(self.ready(&ready))
  }

  /// Return the packets whose times are held back, if any. Without `more` they are the last ones.
  pub fn release(&mut self, more: bool) -> std::result::Result<Vec<Ready>, TimeError> {
    let times = self.times.release(more)?;
    Ok(self.ready(&times))
  }

  /// The first packets that were held, which `times` are for.
  fn ready(&mut self, times: &[Times]) -> Vec<Ready> {
    let packets = self.held.drain(..times.len());
    let packets = times.iter().zip(packets).map(|(times, mut packet)| {
      packet.set_pts(times.pts);
      packet.set_dts(times.dts);
      packet.set_duration(times.duration);
      Ready {
        kind: self.kind,
        time: self.times.microseconds(times.dts),
        packet,
      }
    });
    packets.collect()
  }

  /// Why the chunk with this timestamp cannot be written.
  fn time_error(&self, target: Target, timestamp: i64, error: TimeError) -> Error {
    let kind = self.kind.name();
    let container = target.format.name();
    let limit = format!(
      "the time scale of the {container} track, which goes up to {} s",
      self.times.limit() / 1_000_000
    );
    failed(match error {
      TimeError::GoesBack if self.kind == TrackKind::Video => format!(
        "The video chunk with timestamp {timestamp} is shown before others that were written already. Chunks have to come in decode order, their description has to say how far pictures are reordered, and timestamps that start over need a new file"
      ),
      TimeError::GoesBack => format!(
        "The audio chunk with timestamp {timestamp} comes before others that were written already. Chunks have to come in order, and timestamps that start over need a new file"
      ),
      TimeError::BeforeStart => format!(
        "The {kind} chunk with timestamp {timestamp} comes before {}, which is the earliest time that the file has room for",
        self.times.start()
      ),
      TimeError::Gap => format!(
        "The {kind} chunk with timestamp {timestamp} comes too long after the last one for {limit}"
      ),
      TimeError::Duration => {
        format!("The {kind} chunk with timestamp {timestamp} lasts too long for {limit}")
      }
    })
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

// ============================================================================
// Video
// ============================================================================

/// How the pictures of a track are to be shown
#[derive(Clone, Copy, Default)]
struct Display {
  orientation: Orientation,
  /// Width to height, before the rotation. `None`: that of the picture
  aspect: Option<(u32, u32)>,
  /// The same as the shape of a pixel. Square ones are said as well: the bitstream may say otherwise.
  pixel_aspect: Option<AVRational>,
}

impl Display {
  /// What `config` says of pictures of this size.
  fn of(config: &VideoDecoderConfigJs, (width, height): (u32, u32)) -> Result<Self> {
    let mut display = Self {
      orientation: Orientation::from_config(config.rotation, config.flip),
      ..Self::default()
    };
    let aspect = match (config.display_aspect_width, config.display_aspect_height) {
      (None, None) => return Ok(display),
      (Some(width @ 1..), Some(height @ 1..)) => (width, height),
      _ => {
        return Err(failed(
          "Invalid display aspect: displayAspectWidth and displayAspectHeight have to be there both, and at least 1",
        ));
      }
    };
    display.aspect = Some(aspect);
    let num = i64::from(aspect.0) * i64::from(height);
    let den = i64::from(aspect.1) * i64::from(width);
    // Files have the width that a picture of this height is shown with, in pixels
    let shown = f64::from(width) * num as f64 / den as f64;
    if num != den && !(1.0..=f64::from(u16::MAX)).contains(&shown) {
      return Err(failed(format!(
        "Invalid display aspect {}:{}: with a height of {height} the width would be {shown:.3}, and a file can only say 1 to {}",
        aspect.0,
        aspect.1,
        u16::MAX
      )));
    }
    display.pixel_aspect = Some(AVRational::reduce(num, den));
    Ok(display)
  }
}

/// See `Step`.
pub struct VideoStep {
  step: Step,
  /// Set when the chunk makes the sample entry 'hvc1'
  hvc1: Option<Hvc1Context>,
  color: Option<StreamColor>,
  display: Display,
  /// The stream, when it was made before this first chunk and still takes how it is to be shown
  late_stream: Option<i32>,
  has_alpha: bool,
  duration: Option<i64>,
}

pub struct VideoTrack {
  pub track: Track,
  width: u32,
  height: u32,
  /// `None` means that nobody knows it
  framerate: Option<AVRational>,
  alpha: bool,
  sample_entry: HevcSampleEntry,
  /// 'hvc1' forbids parameter sets in the samples. `None` when 'hev1' is in use.
  hvc1: Option<Hvc1Context>,
  color: StreamColor,
  display: Display,
  /// Duration of the first chunk
  first_duration: Option<i64>,
}

impl VideoTrack {
  pub fn new(target: Target, codec_id: AVCodecID, config: VideoTrackConfig) -> Result<Self> {
    // Sample entries of MP4 have 16 bits for it
    let limit = if target.is_mp4() {
      u16::MAX.into()
    } else {
      i32::MAX as u32
    };
    let is_size = |size| (1..=limit).contains(&size);
    let VideoTrackConfig { width, height, .. } = config;
    if !is_size(width) || !is_size(height) {
      return Err(failed(format!(
        "Invalid video track size: {width}x{height}. width and height are 1 to {limit}"
      )));
    }
    if config.hevc_sample_entry != HevcSampleEntry::Auto && codec_id != AVCodecID::Hevc {
      return Err(failed(
        "sampleEntry is only supported for HEVC video tracks",
      ));
    }
    let framerate = match config.framerate {
      None | Some(0.0) => None,
      Some(rate @ 0.01..=1_000_000.0) => Some(rational_framerate(rate)),
      Some(rate) => {
        return Err(failed(format!(
          "Invalid framerate: {rate}. framerate is 0.01 to 1000000, or 0 when it is not known"
        )));
      }
    };
    let hvc1 = match config.description.as_deref() {
      Some(hvcc) if target.is_mp4() && codec_id == AVCodecID::Hevc && !hvcc.is_empty() => {
        Hvc1Context::select(config.hevc_sample_entry, hvcc)
          .map_err(|e| failed(format!("Failed to add video stream: {e}")))?
      }
      _ => None,
    };
    let time_base = match (framerate, config.framerate) {
      (Some(rate), _) => video_time_base(rate),
      // Said to be unknown: keeps every microsecond, but pauses last 35 minutes at most
      (None, Some(_)) => AVRational::MICROSECONDS,
      (None, None) => USUAL_TIME_BASE,
    };
    let times = target.times(time_base, DEFAULT_FRAME_DURATION);
    Ok(Self {
      track: Track::new(TrackKind::Video, codec_id, config.description, times),
      width,
      height,
      framerate,
      alpha: config.alpha && matches!(codec_id, AVCodecID::Vp8 | AVCodecID::Vp9),
      sample_entry: config.hevc_sample_entry,
      hvc1,
      color: StreamColor::default(),
      display: Display::default(),
      first_duration: None,
    })
  }

  /// Whether chunks may come in another order than they are shown in.
  fn reorders(&self) -> bool {
    // VP8, VP9 and AV1 code every shown picture in its place
    !matches!(
      self.track.codec_id,
      AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1
    )
  }

  /// See `Step`. `packet` has the data of the chunk, and its alpha plane.
  pub fn step(
    &self,
    target: Target,
    mut packet: Packet,
    chunk: ChunkTimes,
    config: Option<&VideoDecoderConfigJs>,
  ) -> Result<VideoStep> {
    let track = &self.track;
    let display = self.display_for(target, config)?;
    let config_description = config.and_then(|config| config.description.as_ref());
    let given = track
      .given_description(config_description, &packet)
      .map(<[u8]>::to_vec);

    let hvc1 = self.hvc1_for(target, given.as_deref())?;
    if let Some(hvc1) = hvc1.as_ref().or(self.hvc1.as_ref())
      && let Some(stripped) = hvc1.strip(packet.as_slice()).map_err(failed)?
    {
      if stripped.is_empty() {
        return Err(failed(format!(
          "The video chunk with timestamp {} has only parameter sets, leaving no sample data for 'hvc1'",
          chunk.pts
        )));
      }
      packet = packet.with_data(&stripped).map_err(codec_error)?;
    }
    if track.codec_id == AVCodecID::Av1 && !av1::is_well_formed(packet.as_slice()) {
      return Err(failed(format!(
        "The video chunk with timestamp {} is not AV1: it does not consist of OBUs",
        chunk.pts
      )));
    }
    let change = match track.next_description(given.as_deref()) {
      Some(description) => {
        let extradata =
          video_extradata(track.codec_id, description, packet.as_slice()).map_err(failed)?;
        track.change_to(target, extradata)?
      }
      None => None,
    };

    let mut times = track.times.clone();
    let mut layered_lengths = track.layered_lengths;
    if let Some(Change { extradata, .. }) = &change {
      let extradata = extradata.as_deref();
      times.declare_depth(self.reorder_depth(extradata));
      layered_lengths = layered_hvcc(track.codec_id, extradata).map(|(size, _)| size);
    } else if !track.has_chunks {
      times.declare_depth(self.reorder_depth(track.extradata.as_deref()));
    }
    if let Some(length_size) = layered_lengths {
      let nals = length_prefixed_nals(packet.as_slice(), length_size).ok_or_else(|| {
        failed("The HEVC chunk does not consist of NAL units with the length size of its hvcC")
      })?;
      packet = packet.with_data(&to_annexb(&nals)).map_err(codec_error)?;
    }

    let duration = if chunk.duration > 0 {
      chunk.duration
    } else {
      self.duration_of_framerate()
    };
    let timed = ChunkTimes {
      pts: chunk.pts,
      dts: chunk.dts.filter(|_| self.reorders()),
      duration,
    };
    let pushed = if target.has_late_header() {
      times.push_picture(timed)
    } else {
      times.push(timed)
    };
    let (times, ready) = pushed.map_err(|error| track.time_error(target, chunk.pts, error))?;
    Ok(VideoStep {
      hvc1,
      color: config
        .and_then(|config| config.color_space.as_ref())
        .map(StreamColor::from_webcodecs),
      display,
      late_stream: match &track.stream {
        Some(stream) if !track.has_chunks && target.has_late_header() => Some(stream.index),
        _ => None,
      },
      has_alpha: packet.get_matroska_blockadditional().is_some(),
      duration: (chunk.duration > 0).then_some(chunk.duration),
      step: Step {
        packet,
        times,
        ready,
        change,
        given,
      },
    })
  }

  /// See `Track::take`.
  pub fn take(
    &mut self,
    step: VideoStep,
    muxer: &mut MuxerContext,
  ) -> std::result::Result<Vec<Ready>, CodecError> {
    let is_first = !self.track.has_chunks;
    let ready = self.track.take(step.step, muxer)?;
    if is_first {
      self.first_duration = step.duration;
      self.alpha |= step.has_alpha;
      self.color = step.color.unwrap_or(self.color);
      self.display = step.display;
      self.hvc1 = step.hvc1.or(self.hvc1.take());
    }
    if let Some(index) = step.late_stream {
      muxer.set_presentation(index, &self.presentation())?;
    }
    Ok(ready)
  }

  /// How the file shows the pictures when `config` comes with the next chunk. The first one decides
  /// that, and the others may only repeat it.
  fn display_for(&self, target: Target, config: Option<&VideoDecoderConfigJs>) -> Result<Display> {
    let is_open =
      !self.track.has_chunks && (self.track.stream.is_none() || target.has_late_header());
    let Some(config) = config else {
      return Ok(self.display);
    };
    let size = (self.width, self.height);
    let display = Display::of(config, size)?;
    if is_open {
      return Ok(display);
    }

    let coded = match (config.coded_width, config.coded_height) {
      (Some(width @ 1..), Some(height @ 1..)) => (width, height),
      _ => size,
    };
    let aspect = display.aspect.unwrap_or(coded);
    let first_aspect = self.display.aspect.unwrap_or(size);
    // Square pixels stay square in a picture of another size
    let is_square =
      is_same_aspect(first_aspect, size, size) && is_same_aspect(aspect, coded, coded);
    let what = if display.orientation != self.display.orientation {
      "rotation or flip"
    } else if !is_square && !is_same_aspect(aspect, first_aspect, size) {
      "display aspect"
    } else {
      return Ok(self.display);
    };
    Err(failed(if self.track.has_chunks {
      format!(
        "The {what} changed mid-stream, which a {} file cannot represent. It comes with the first chunk",
        target.name()
      )
    } else {
      format!(
        "The file header was written before the first chunk of this track, so it is too late for its {what}"
      )
    }))
  }

  fn presentation(&self) -> Presentation {
    Presentation {
      color: self.color,
      display_matrix: self.display.orientation.to_display_matrix(),
      pixel_aspect: self.display.pixel_aspect,
    }
  }

  /// Settle the sample entry for a chunk that comes with the description
  /// `given`: `Some` when this chunk makes it 'hvc1'.
  fn hvc1_for(&self, target: Target, given: Option<&[u8]>) -> Result<Option<Hvc1Context>> {
    if !target.is_mp4() || self.track.codec_id != AVCodecID::Hevc {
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
      !self.track.has_chunks && self.track.stream.is_none() && self.track.description.is_none();
    if let Some(hvcc) = given.filter(|_| is_open) {
      return Hvc1Context::select(self.sample_entry, hvcc).map_err(failed);
    }
    if self.sample_entry == HevcSampleEntry::Hvc1 {
      return Err(failed(if self.track.stream.is_some() && given.is_some() {
        "hvc1 sample entry requested, but the video header was already written before a description arrived. Pass the description in the track config"
      } else {
        "hvc1 sample entry requested but neither the track nor its first chunk has a description"
      }));
    }
    Ok(None)
  }

  /// How many pictures can come before one that is shown earlier, if the stream says it.
  fn reorder_depth(&self, extradata: Option<&[u8]>) -> Option<u8> {
    if self.reorders() {
      reorder_depth(self.track.codec_id, extradata?)
    } else {
      Some(0)
    }
  }

  /// Prepare for a header that is written before the first chunk. Returns the decode timestamp to
  /// expect of a chunk that is shown at zero, in microseconds.
  pub fn start_without_chunks(&mut self, target: Target) -> Result<i64> {
    if let Some(description) = &self.track.description {
      let extradata =
        video_extradata(self.track.codec_id, Some(description), &[]).map_err(failed)?;
      self.track.start_with(target, extradata)?;
    }
    let duration = match self.duration_of_framerate() {
      0 => DEFAULT_FRAME_DURATION,
      duration => duration,
    };
    let depth = self.reorder_depth(self.track.extradata.as_deref());
    Ok(-i64::from(depth.unwrap_or(0)) * duration)
  }

  /// Duration in microseconds of a frame, or 0 if nobody said.
  fn duration_of_framerate(&self) -> i64 {
    self.framerate.map_or(0, |rate| {
      let (num, den) = (i64::from(rate.num), i64::from(rate.den));
      (1_000_000 * den + num / 2) / num
    })
  }

  pub fn stream_config(&self) -> VideoStreamConfig {
    // Matroska readers take the frame duration from it, so a guess is worse
    // than nothing
    let frame_rate = match (self.framerate, self.first_duration) {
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
      time_base: self.track.times.time_base(),
      frame_rate,
      presentation: self.presentation(),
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
  } else if whole > 0.0 && (whole * 1000.0 / 1001.0 - rate).abs() < 0.005 {
    AVRational::new(whole as i32 * 1000, 1001)
  } else {
    AVRational::new((rate * 1000.0).round() as i32, 1000)
  }
}

/// For a video whose config does not mention a rate: times come out 6 microseconds off at most, and
/// the pauses in a recording may last 6 hours. The limit is 2^31 ticks, and with B-frames 2^28 for
/// FFmpeg up to version 6, which drops the display times of the whole track after a longer one.
const USUAL_TIME_BASE: AVRational = AVRational::new(1, 90_000);

/// A time base in which frames of this rate start on whole ticks, about as fine as
/// `USUAL_TIME_BASE`. Much finer ones would also keep how timestamps were rounded to microseconds.
fn video_time_base(rate: AVRational) -> AVRational {
  let mut timescale = rate.num;
  while timescale <= 100_000 {
    timescale *= 2;
  }
  AVRational::new(1, timescale)
}

// ============================================================================
// Audio
// ============================================================================

/// What the timestamps of an audio track mean, in microseconds
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AudioTiming {
  /// How much later than its timestamp the sound of a chunk comes that does not say it itself
  delay: i64,
  /// How much of the start comes from the encoder's delay, and is not to be heard
  priming: i64,
}

/// See `Step`.
pub struct AudioStep {
  step: Step,
  timing: AudioTiming,
}

pub struct AudioTrack {
  pub track: Track,
  codec: String,
  sample_rate: u32,
  channels: u32,
  timing: AudioTiming,
}

impl AudioTrack {
  pub fn new(target: Target, codec_id: AVCodecID, config: AudioTrackConfig) -> Self {
    let sample_rate = config.sample_rate;
    // Opus counts at 48 kHz whatever the track says
    let rate = match codec_id {
      AVCodecID::Opus => 48_000,
      _ => sample_rate,
    };
    let usual_duration = audio_frame_size(codec_id).map_or(20_000, |samples| {
      i64::from(samples) * 1_000_000 / i64::from(rate)
    });
    let times = target.times(AVRational::new(1, sample_rate as i32), usual_duration);
    Self {
      track: Track::new(TrackKind::Audio, codec_id, config.description, times),
      codec: config.codec,
      sample_rate,
      channels: config.number_of_channels,
      timing: AudioTiming::default(),
    }
  }

  /// Settle from the first chunk what the timestamps mean. An encoder gives a chunk the timestamp
  /// of its input, but its sound comes later by the encoder's delay. Files have the time of the
  /// sound, and say how much is to be skipped, so that it plays together with the pictures.
  fn timing_from(
    &self,
    extradata: Option<&[u8]>,
    timestamp: i64,
    delay: Option<i64>,
  ) -> AudioTiming {
    let pre_skip = self.pre_skip(extradata);
    // Timestamps before zero are those of a file already
    let delay = delay.unwrap_or(if timestamp < 0 { 0 } else { pre_skip });
    let priming = match (pre_skip, delay) {
      (0, 0) => timestamp.min(0).saturating_neg(),
      (0, delay) => delay,
      _ => pre_skip,
    };
    AudioTiming {
      delay,
      // More than FFmpeg can note is no delay of an encoder
      priming: self.samples(priming).map_or(0, |_| priming),
    }
  }

  /// How many samples last this many microseconds, if FFmpeg can note it.
  fn samples(&self, time: i64) -> Option<i32> {
    let sample_time = AVRational::new(1, self.sample_rate as i32);
    from_microseconds(time, sample_time).try_into().ok()
  }

  /// Microseconds that the description of an Opus track says to skip at the start.
  fn pre_skip(&self, extradata: Option<&[u8]>) -> i64 {
    let is_opus = self.track.codec_id == AVCodecID::Opus;
    extradata
      .filter(|_| is_opus)
      .and_then(OpusHead::parse)
      .map_or(0, |head| i64::from(head.pre_skip) * 1_000_000 / 48_000)
  }

  fn extradata(
    &self,
    description: Option<&[u8]>,
    first_chunk: Option<&[u8]>,
    delay: Option<i64>,
  ) -> Result<Option<Vec<u8>>> {
    let pre_skip = delay.unwrap_or(0) * 48_000 / 1_000_000;
    let parameters = AudioTrackParameters {
      codec_id: self.track.codec_id,
      codec: &self.codec,
      sample_rate: self.sample_rate,
      channels: self.channels,
      pre_skip: u16::try_from(pre_skip).unwrap_or(0),
    };
    audio_extradata(&parameters, description, first_chunk).map_err(failed)
  }

  /// See `Step`. `packet` has the data of the chunk, and `delay` is how much later than its
  /// timestamp its sound comes, if it is known.
  pub fn step(
    &self,
    target: Target,
    mut packet: Packet,
    mut chunk: ChunkTimes,
    delay: Option<i64>,
    config: Option<&AudioDecoderConfigJs>,
  ) -> Result<AudioStep> {
    let track = &self.track;
    let config_description = config.and_then(|config| config.description.as_ref());
    let given = track
      .given_description(config_description, &packet)
      .map(<[u8]>::to_vec);
    let change = match track.next_description(given.as_deref()) {
      Some(description) => {
        let first_chunk = (!track.has_chunks).then(|| packet.as_slice());
        let extradata = self.extradata(description, first_chunk, delay)?;
        track.change_to(target, extradata)?
      }
      None => None,
    };
    // Containers store the bare AAC frame
    if track.codec_id == AVCodecID::Aac {
      let data = packet.as_slice();
      if let Some(header_len) = adts_header_len(data) {
        let payload = &data[header_len..];
        if payload.is_empty() {
          return Err(failed(format!(
            "The audio chunk with timestamp {} is an ADTS frame with no payload",
            chunk.pts
          )));
        }
        packet = packet.with_data(payload).map_err(codec_error)?;
      } else if data.starts_with(&[0xFF]) && data.get(1).is_some_and(|byte| byte >> 4 == 0xF) {
        return Err(failed(format!(
          "The audio chunk with timestamp {} starts like an ADTS frame, but that has another length",
          chunk.pts
        )));
      }
    }

    let mut times = track.times.clone();
    let mut timing = self.timing;
    if !track.has_chunks {
      let extradata = match &change {
        Some(change) => change.extradata.as_deref(),
        None => track.extradata.as_deref(),
      };
      timing = self.timing_from(extradata, chunk.pts, delay);
      if track.stream.is_none() {
        times.set_offset(timing.priming);
      }
    }
    let timestamp = chunk.pts;
    chunk.pts = timestamp.saturating_sub(delay.unwrap_or(timing.delay));
    chunk.dts = Some(chunk.pts);
    let (times, ready) = times
      .push(chunk)
      .map_err(|error| track.time_error(target, timestamp, error))?;

    // A file may ask for more than there is, which FFmpeg's MP4 muxer does not take
    let samples = i64::from(audio_frame_size(track.codec_id).unwrap_or(0))
      .max(chunk.duration.saturating_mul(self.sample_rate.into()) / 1_000_000);
    if i64::from(packet.end_padding()) > samples {
      packet.clear_padding().map_err(codec_error)?;
    }
    Ok(AudioStep {
      step: Step {
        packet,
        times,
        ready,
        change,
        given,
      },
      timing,
    })
  }

  /// See `Track::take`.
  pub fn take(
    &mut self,
    step: AudioStep,
    muxer: &mut MuxerContext,
  ) -> std::result::Result<Vec<Ready>, CodecError> {
    let ready = self.track.take(step.step, muxer)?;
    self.timing = step.timing;
    Ok(ready)
  }

  /// Prepare for a header that is written before the first chunk. Returns the timestamp to expect
  /// of a chunk whose sound starts at zero, in microseconds.
  pub fn start_without_chunks(&mut self, target: Target) -> Result<i64> {
    if let Some(description) = &self.track.description {
      let extradata = self.extradata(Some(description), None, None)?;
      self.track.start_with(target, extradata)?;
    }
    // The usual delay of the encoders for a codec
    let samples = match self.track.codec_id {
      AVCodecID::Aac => 1024,
      AVCodecID::Mp3 => 1105,
      _ => 0,
    };
    let usual = samples * 1_000_000 / i64::from(self.sample_rate);
    let pre_skip = self.pre_skip(self.track.extradata.as_deref());
    // Only the header of Matroska can say it. MP4 has the edit list, which goes by the start.
    self.timing.priming = if target.is_mp4() {
      pre_skip
    } else {
      pre_skip.max(usual)
    };
    self.track.times.set_offset(self.timing.priming);
    Ok(-pre_skip.max(usual))
  }

  pub fn stream_config(&self) -> AudioStreamConfig {
    let extradata = self.track.first_extradata.clone();
    AudioStreamConfig {
      codec_id: self.track.codec_id,
      sample_rate: self.sample_rate,
      channels: self.channels,
      sample_format: sample_format(self.track.codec_id),
      frame_size: audio_frame_size(self.track.codec_id),
      priming: self
        .samples(self.timing.priming)
        .map_or(0, i32::unsigned_abs),
      bits_per_sample: bits_per_sample(self.track.codec_id, extradata.as_deref()),
      extradata,
    }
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
    AVCodecID::PcmS16le | AVCodecID::PcmMulaw | AVCodecID::PcmAlaw => AVSampleFormat::S16,
    AVCodecID::PcmS24le | AVCodecID::PcmS32le => AVSampleFormat::S32,
    AVCodecID::PcmF32le => AVSampleFormat::Flt,
    _ => AVSampleFormat::Fltp,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn frames_start_on_whole_ticks_of_the_video_time_base() {
    for (given, num, den) in [
      (25.0, 25, 1),
      (29.97, 30_000, 1001),
      (30_000.0 / 1001.0, 30_000, 1001),
      (23.976, 24_000, 1001),
      (59.94, 60_000, 1001),
      (30.0, 30, 1),
      (50.0, 50, 1),
      (60.0, 60, 1),
      (119.88, 120_000, 1001),
      (120.0, 120, 1),
      (12.5, 12_500, 1000),
      (1.0, 1, 1),
      (0.5, 500, 1000),
      (0.01, 10, 1000),
    ] {
      let rate = rational_framerate(given);
      assert_eq!((rate.num, rate.den), (num, den), "{given}");
      let time_base = video_time_base(rate);
      let ticks = i64::from(time_base.den) * i64::from(rate.den);
      assert_eq!(ticks % i64::from(rate.num), 0, "{given}");
      // 5 microseconds at most, and 3 hours less a minute fit in 31 bits
      assert!((100_001..=200_000).contains(&time_base.den), "{given}");
    }
  }

  #[test]
  fn an_encoder_delay_moves_the_sound_to_its_time() {
    let mut opus_head = b"OpusHead\x01\x02".to_vec();
    opus_head.extend([0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
    let target = Target {
      format: ContainerFormat::Mp4,
      fragmented: false,
    };
    let track = |codec_id| {
      let config = AudioTrackConfig {
        codec: String::new(),
        sample_rate: 48_000,
        number_of_channels: 2,
        description: None,
      };
      AudioTrack::new(target, codec_id, config)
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
      let extradata = extradata.map(|head| &head[..]);
      let timing = track(codec_id).timing_from(extradata, timestamp, delay);
      assert_eq!(
        (timing.delay, timing.priming),
        expected,
        "{codec_id:?} {timestamp} {delay:?}"
      );
    }
  }

  #[test]
  fn time_error_names_the_container() {
    for (format, expected) in [
      (ContainerFormat::Mp4, "the MP4 track"),
      (ContainerFormat::WebM, "the WebM track"),
      (ContainerFormat::Mkv, "the Matroska track"),
    ] {
      let target = Target {
        format,
        fragmented: false,
      };
      let config = AudioTrackConfig {
        codec: "opus".to_string(),
        sample_rate: 48_000,
        number_of_channels: 2,
        description: None,
      };
      let audio = AudioTrack::new(target, AVCodecID::Opus, config);
      let error = audio.track.time_error(target, 0, TimeError::Duration);
      assert!(
        error.reason.contains(expected),
        "{format:?}: {}",
        error.reason
      );
    }
  }

  #[test]
  fn stripping_to_empty_payload_is_rejected() {
    let target = Target {
      format: ContainerFormat::Mp4,
      fragmented: false,
    };
    let aac_config = AudioTrackConfig {
      codec: "mp4a.40.2".to_string(),
      sample_rate: 44_100,
      number_of_channels: 2,
      description: None,
    };
    let audio = AudioTrack::new(target, AVCodecID::Aac, aac_config);
    let chunk = ChunkTimes {
      pts: 0,
      dts: None,
      duration: 23_220,
    };
    // 7-byte header-only ADTS, 9-byte CRC header-only ADTS, and 7/8-byte truncated CRC ADTS
    for (bytes, expected) in [
      (
        &[0xFF, 0xF1, 0x50, 0x80, 0x00, 0xFF, 0xFC][..],
        "no payload",
      ),
      (
        &[0xFF, 0xF0, 0x50, 0x80, 0x01, 0x3F, 0xFC, 0x00, 0x00],
        "no payload",
      ),
      (
        &[0xFF, 0xF0, 0x50, 0x80, 0x00, 0xFF, 0xFC],
        "another length",
      ),
      (
        &[0xFF, 0xF0, 0x50, 0x80, 0x01, 0x1F, 0xFC, 0x00],
        "another length",
      ),
    ] {
      let mut packet = Packet::new().unwrap();
      packet.copy_data_from(bytes).unwrap();
      let err = audio
        .step(target, packet, chunk, None, None)
        .err()
        .expect("empty/truncated ADTS must fail");
      assert!(err.reason.contains(expected), "{}", err.reason);
    }

    // Minimal complete hvcC (1 VPS, 1 SPS, 1 PPS, 4-byte NAL length prefixes)
    let (vps, sps, pps) = (
      &[0x40u8, 0x01, 0xAA][..],
      &[0x42, 0x01, 0xBB],
      &[0x44, 0x01, 0xCC],
    );
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1;
    hvcc[1] = 1;
    hvcc[21] = 0xFF;
    hvcc[22] = 3;
    for (nal_type, nal) in [(32u8, vps), (33, sps), (34, pps)] {
      hvcc.push(0x80 | nal_type);
      hvcc.extend_from_slice(&1u16.to_be_bytes());
      hvcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
      hvcc.extend_from_slice(nal);
    }
    let video = VideoTrack::new(
      target,
      AVCodecID::Hevc,
      VideoTrackConfig {
        codec: "hvc1.1.6.L93.B0".to_string(),
        width: 128,
        height: 128,
        framerate: Some(30.0),
        description: Some(hvcc.clone()),
        alpha: false,
        hevc_sample_entry: HevcSampleEntry::Hvc1,
      },
    )
    .unwrap();
    let mut ps_only = Vec::new();
    for nal in [vps, sps, pps] {
      ps_only.extend_from_slice(&(nal.len() as u32).to_be_bytes());
      ps_only.extend_from_slice(nal);
    }
    let mut packet = Packet::new().unwrap();
    packet.copy_data_from(&ps_only).unwrap();
    let err = video
      .step(target, packet, chunk, None)
      .err()
      .expect("parameter-set-only hvc1 sample must fail");
    assert!(
      err.reason.contains("leaving no sample data"),
      "{}",
      err.reason
    );

    // Late header before first video chunk with hvc1 requested and chunk description present
    let mut late = VideoTrack::new(
      target,
      AVCodecID::Hevc,
      VideoTrackConfig {
        codec: "hvc1.1.6.L93.B0".to_string(),
        width: 128,
        height: 128,
        framerate: Some(30.0),
        description: None,
        alpha: false,
        hevc_sample_entry: HevcSampleEntry::Hvc1,
      },
    )
    .unwrap();
    late.track.stream = Some(Stream {
      index: 0,
      shift: 0,
      lead: 0,
    });
    let err = late.hvc1_for(target, Some(&hvcc)).unwrap_err();
    assert!(
      err.reason.contains("video header was already written"),
      "{}",
      err.reason
    );
  }
}
