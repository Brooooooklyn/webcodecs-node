//! Demuxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for demuxing operations.

use super::CodecError;
use super::avio_context::{CustomIOContext, restrict_io};
use super::io_buffer::InputStream;
use super::mp4_boxes::{self, Contents, Movie};
use crate::ffi::accessors::{
  ffcodecpar_get_channels, ffcodecpar_get_codec_id, ffcodecpar_get_codec_tag,
  ffcodecpar_get_codec_type, ffcodecpar_get_color_primaries, ffcodecpar_get_color_range,
  ffcodecpar_get_color_space, ffcodecpar_get_color_trc, ffcodecpar_get_display_matrix,
  ffcodecpar_get_extradata, ffcodecpar_get_extradata_size, ffcodecpar_get_format,
  ffcodecpar_get_framerate, ffcodecpar_get_height, ffcodecpar_get_initial_padding,
  ffcodecpar_get_level, ffcodecpar_get_profile, ffcodecpar_get_sample_aspect_ratio,
  ffcodecpar_get_sample_rate, ffcodecpar_get_width, fffmt_get_duration, fffmt_get_index_size,
  fffmt_get_key_frame_after, fffmt_get_nb_streams, fffmt_get_stream, fffmt_set_pb,
  ffstream_drop_uneven_frame_rate, ffstream_get_avg_frame_rate, ffstream_get_codecpar,
  ffstream_get_disposition, ffstream_get_duration, ffstream_get_first_timestamp, ffstream_get_id,
  ffstream_get_index, ffstream_get_nb_frames, ffstream_get_start_time, ffstream_get_time_base,
  ffstream_get_time_to_next,
};
use crate::ffi::avformat::{
  AVFormatContext, AVStream, av_find_input_format, av_guess_sample_aspect_ratio, av_read_frame,
  av_seek_frame, avformat_alloc_context, avformat_close_input, avformat_find_stream_info,
  avformat_free_context, avformat_open_input, disposition, media_type, seek_flag,
};
use crate::ffi::avutil::{av_opt_set, av_rescale_q};
use crate::ffi::error::{AVERROR_EOF, AVERROR_INVALIDDATA};
use crate::ffi::{
  AV_NOPTS_VALUE, AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace,
  AVColorTransferCharacteristic, AVPixelFormat, AVRational, FFmpegError, pkt_flag,
};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_int;
use std::ptr::{self, NonNull};

/// The container an input must be.
///
/// Probing would accept anything FFmpeg can read, and some of its formats are
/// playlists: a few lines of text name other files to open. So the caller says
/// what it takes, and only that demuxer runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputContainer {
  /// MP4, MOV and the other files made of ISO base media boxes
  IsoBmff,
  /// Matroska and its subset WebM
  Matroska,
}

/// Decoders that `avformat_find_stream_info` may run to learn what a container
/// does not say. The rest of FFmpeg's decoders never see the input.
///
/// AV1 is not among them: its decoders really decode a picture, while the
/// configuration record and the parser already tell all there is to know.
const PROBE_DECODERS: &CStr = c"h264,hevc,vp8,vp9,\
  aac,opus,libopus,mp3,mp3float,flac,vorbis,alac,\
  pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,\
  pcm_alaw,pcm_mulaw";

/// With more audio and video tracks than this, only what the container says of
/// them is used. A decoder for each could take gigabytes, for a file that holds
/// little more than the track headers.
const MAX_PROBED_TRACKS: usize = 16;

impl InputContainer {
  /// The FFmpeg demuxer.
  fn demuxer(self) -> &'static CStr {
    match self {
      Self::IsoBmff => c"mov",
      Self::Matroska => c"matroska",
    }
  }

  /// The names of the FFmpeg demuxers that may run.
  fn whitelist(self) -> &'static CStr {
    match self {
      Self::IsoBmff => c"mov,mp4,m4a,3gp,3g2,mj2",
      Self::Matroska => c"matroska,webm",
    }
  }

  fn name(self) -> &'static str {
    match self {
      Self::IsoBmff => "MP4",
      Self::Matroska => "Matroska or WebM",
    }
  }

  fn file(self) -> &'static str {
    match self {
      Self::IsoBmff => "an MP4 file",
      Self::Matroska => "a Matroska or WebM file",
    }
  }

  /// What a file that starts with `head` is, to explain why it was refused.
  fn detect(head: &[u8]) -> Option<Self> {
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
      return Some(Self::Matroska);
    }
    let boxes: [&[u8]; 6] = [b"ftyp", b"styp", b"moov", b"mdat", b"moof", b"wide"];
    let box_type = head.get(4..8)?;
    boxes.contains(&box_type).then_some(Self::IsoBmff)
  }
}

/// Media type for stream identification
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
  /// Video stream
  Video,
  /// Audio stream
  Audio,
  /// Subtitle stream
  Subtitle,
  /// Data stream
  Data,
}

impl MediaType {
  /// Convert from FFmpeg media type constant
  fn from_ffmpeg(value: c_int) -> Option<Self> {
    match value {
      media_type::VIDEO => Some(MediaType::Video),
      media_type::AUDIO => Some(MediaType::Audio),
      media_type::SUBTITLE => Some(MediaType::Subtitle),
      media_type::DATA => Some(MediaType::Data),
      _ => None,
    }
  }
}

/// Information about a stream in the container
#[derive(Debug, Clone)]
pub struct StreamInfo {
  /// Stream index
  pub index: i32,
  /// Media type (Video, Audio, etc.)
  pub media_type: MediaType,
  /// Codec ID
  pub codec_id: AVCodecID,
  /// The name of the sample entry in an MP4 file. Matroska has none, so all bytes are 0 there.
  pub codec_tag: [u8; 4],
  /// Width and height of the pictures (if video). Either both are known or none.
  pub width: Option<u32>,
  pub height: Option<u32>,
  /// Video pixel format (if video)
  pub pixel_format: Option<AVPixelFormat>,
  /// Audio sample rate (if audio)
  pub sample_rate: Option<u32>,
  /// Audio channels (if audio)
  pub channels: Option<u32>,
  /// Samples from the encoder's delay at the start
  pub priming: i32,
  /// How much of that the timestamps of the packets do not count, in time_base units: nothing,
  /// except in a file that has the delay in a tag of iTunes instead of an edit list.
  pub late: i64,
  /// Stream time base (num, den)
  pub time_base: (i32, i32),
  /// When the stream ends, in time_base units from zero. Only MP4 says it.
  pub duration: Option<i64>,
  /// Codec extradata (avcC, hvcC, etc.)
  pub extradata: Option<Vec<u8>>,
  /// FFmpeg codec profile (negative if unknown)
  pub profile: i32,
  /// FFmpeg codec level (negative if unknown)
  pub level: i32,
  /// Average frame rate (num, den), 0/0 if unknown (if video)
  pub frame_rate: (i32, i32),
  /// Colour description (if video)
  pub color: StreamColor,
  /// How the pictures are to be rotated and mirrored (if video), see libavutil/display.h
  pub display_matrix: Option<[i32; 9]>,
  /// Width to height of a picture as it is shown, before the matrix (if video). `None` when its
  /// pixels are square and the bitstream does not say otherwise.
  pub display_aspect: Option<AVRational>,
  /// Whether the pixels are not square for the bitstream alone (if video). What the container says
  /// goes before that.
  pub coded_pixels_are_oblong: bool,
  /// Whether the stream is cover art, not a video track
  pub attached_picture: bool,
}

/// Colour description of a video stream, in FFmpeg (ISO/IEC 23091-2) code points
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamColor {
  pub primaries: i32,
  pub transfer: i32,
  pub matrix: i32,
  /// AVColorRange
  pub range: i32,
}

impl Default for StreamColor {
  fn default() -> Self {
    Self {
      primaries: AVColorPrimaries::Unspecified as i32,
      transfer: AVColorTransferCharacteristic::Unspecified as i32,
      matrix: AVColorSpace::Unspecified as i32,
      range: AVColorRange::Unspecified as i32,
    }
  }
}

/// Demuxer context wrapper
///
/// Provides RAII wrapper around AVFormatContext for demuxing operations.
pub struct DemuxerContext {
  /// Pointer to AVFormatContext
  ptr: NonNull<AVFormatContext>,
  /// The input. Dropped after the context that reads it.
  io: CustomIOContext,
  container: InputContainer,
  /// Cached stream information
  streams: Vec<StreamInfo>,
  /// When the media end, in microseconds from zero
  duration: Option<i64>,
  /// Whether FFmpeg reads the fragments of an MP4 file only when it gets there
  reads_fragments_late: bool,
  /// The videos for which FFmpeg makes up durations, by stream
  coded_rates: HashMap<i32, CodedRate>,
  /// What `index_size()` was after opening
  first_index_size: i64,
}

/// The frame rate in the bitstream of a Matroska video for which the file has none.
///
/// FFmpeg gives a packet that has no duration that of a picture at this rate. But often it is only
/// what an encoder was told once, and says nothing about when the pictures come.
struct CodedRate {
  /// How long a picture takes at this rate, in units of the stream, as FFmpeg rounds it
  picture: i64,
  /// The decode time of the packet before. FFmpeg makes it from the times of the pictures in order.
  last: Option<i64>,
  /// Whether a picture came sooner or later than the rate says
  is_wrong: bool,
}

impl DemuxerContext {
  /// Open an input for demuxing
  pub fn open(
    mut input: impl InputStream + 'static,
    container: InputContainer,
  ) -> Result<Self, CodecError> {
    let mut movie = None;
    if container == InputContainer::IsoBmff && input.is_seekable() {
      let contents = mp4_boxes::read(&mut input).and_then(|found| input.rewind().map(|()| found));
      movie = match contents.map_err(|error| CodecError::Container(error.to_string()))? {
        Contents::Movie(movie) => Some(movie),
        Contents::Image => {
          return Err(CodecError::Container(
            "The input is an AVIF or HEIF image, not an MP4 movie".into(),
          ));
        }
      };
    }
    let mut io = CustomIOContext::reader(input).map_err(CodecError::AllocationFailed)?;

    let format = unsafe { av_find_input_format(container.demuxer().as_ptr()) };
    if format.is_null() {
      let name = container.name();
      return Err(CodecError::Container(format!(
        "This FFmpeg build cannot read {name} files"
      )));
    }

    let mut ctx = unsafe { avformat_alloc_context() };
    if ctx.is_null() {
      return Err(CodecError::AllocationFailed("AVFormatContext"));
    }
    unsafe {
      fffmt_set_pb(ctx, io.as_ptr());
      restrict_io(ctx);
    }
    let options = [
      (c"format_whitelist", container.whitelist()),
      // `restrict_io` already keeps FFmpeg's protocols out of reach
      (c"protocol_whitelist", c""),
      (c"codec_whitelist", PROBE_DECODERS),
    ];
    for (name, value) in options {
      if let Err(error) = unsafe { set_option(ctx, name, value) } {
        unsafe { avformat_free_context(ctx) };
        return Err(error);
      }
    }

    // Frees the context when it fails, but never our I/O
    let ret = unsafe { avformat_open_input(&mut ctx, c"".as_ptr(), format, ptr::null_mut()) };
    if ret < 0 {
      let has_read = io.error().is_none();
      let found = io.input_head().map(|head| InputContainer::detect(&head));
      return Err(match found {
        Some(Some(found)) if found != container && has_read => CodecError::Container(format!(
          "The input is {}, not {}",
          found.file(),
          container.name()
        )),
        // With a start that belongs to the container, the file is only damaged
        Some(None) if ret == AVERROR_INVALIDDATA && has_read => {
          CodecError::Container(format!("The input is not {}", container.file()))
        }
        _ => FFmpegError::from_code(ret).into(),
      });
    }

    let mut demuxer = Self {
      // SAFETY: avformat_open_input leaves the context in place when it succeeds
      ptr: unsafe { NonNull::new_unchecked(ctx) },
      io,
      container,
      streams: Vec::new(),
      duration: None,
      reads_fragments_late: movie.as_ref().is_some_and(|movie| movie.has_whole_index),
      coded_rates: HashMap::new(),
      first_index_size: 0,
    };
    demuxer.parse_streams();
    // avformat_find_stream_info() fills in guesses for what the file does not say
    let stream_at = |index| unsafe { fffmt_get_stream(ctx, index) };
    let durations: Vec<i64> = (0..unsafe { fffmt_get_nb_streams(ctx) })
      .map(|index| unsafe { ffstream_get_duration(stream_at(index)) })
      .collect();
    let duration = unsafe { fffmt_get_duration(ctx) };
    let is_media = |s: &&StreamInfo| matches!(s.media_type, MediaType::Video | MediaType::Audio);
    if demuxer.streams.iter().filter(is_media).count() > MAX_PROBED_TRACKS {
      unsafe { set_option(ctx, c"codec_whitelist", c"none")? };
    }
    let ret = unsafe { avformat_find_stream_info(ctx, ptr::null_mut()) };
    if ret < 0 {
      return Err(FFmpegError::from_code(ret).into());
    }
    let declared = std::mem::take(&mut demuxer.streams);
    demuxer.parse_streams();
    let mut streams = std::mem::take(&mut demuxer.streams);
    let mut ends = Vec::new();
    for (stream, declared) in streams.iter_mut().zip(declared) {
      // What the container says is about pictures of the size that it gives. The bitstream may crop
      // them, for example from 1088 rows to 1080.
      stream.display_aspect = declared.display_aspect.or(stream.display_aspect);
      match container {
        InputContainer::IsoBmff => {
          // The delay is in samples of the declared rate, not of the one that SBR makes of it
          stream.late = demuxer.uncounted_delay(&declared);
          let duration = durations.get(stream.index as usize).copied().unwrap_or(0);
          let end = demuxer.end_of_track(stream, duration, movie.as_ref());
          let end = end.map(|end| end.saturating_sub(stream.late));
          let time_base = AVRational::new(stream.time_base.0, stream.time_base.1);
          // SAFETY: only computes
          let microseconds =
            |end| unsafe { av_rescale_q(end, time_base, AVRational::MICROSECONDS) };
          if !stream.attached_picture {
            ends.push((stream.media_type, end.map(microseconds)));
          }
          stream.duration = end.filter(|end| *end > 0);
        }
        InputContainer::Matroska if declared.frame_rate.0 == 0 => {
          // SAFETY: the stream belongs to the context
          let rate = unsafe { CodedRate::of(stream_at(stream.index as u32), stream) };
          if let Some(rate) = rate {
            demuxer.coded_rates.insert(stream.index, rate);
          }
        }
        InputContainer::Matroska => {}
      }
    }
    demuxer.streams = streams;
    demuxer.duration = match container {
      InputContainer::IsoBmff => end_of_movie(&ends),
      InputContainer::Matroska => Some(duration),
    };
    for index in 0..unsafe { fffmt_get_nb_streams(ctx) } {
      // SAFETY: the stream belongs to the context
      unsafe { ffstream_drop_uneven_frame_rate(stream_at(index)) };
    }
    demuxer.first_index_size = demuxer.index_size();
    Ok(demuxer)
  }

  /// When a track of an MP4 file ends, in units of the track from zero. `None` when that is not known.
  ///
  /// `duration` is what FFmpeg has after it read the header. That is how long the media of the track
  /// take, or when its last edit ends, if this is less. For a file of fragments it is the end of the
  /// media before any edits, which can start late.
  fn end_of_track(&self, info: &StreamInfo, duration: i64, movie: Option<&Movie>) -> Option<i64> {
    let duration = duration.max(0);
    let is_video = info.media_type == MediaType::Video;
    let time_base = AVRational::new(info.time_base.0, info.time_base.1);
    let mut first = 0;
    // SAFETY: the stream belongs to the context
    let (id, start, is_in_header) = unsafe {
      let stream = fffmt_get_stream(self.ptr.as_ptr(), u32::try_from(info.index).ok()?);
      let start = ffstream_get_start_time(stream);
      let has_start =
        ffstream_get_first_timestamp(stream, &mut first) != 0 && start != AV_NOPTS_VALUE;
      (
        ffstream_get_id(stream) as u32,
        if has_start { start } else { first },
        ffstream_get_nb_frames(stream) > 0,
      )
    };
    let Some(movie) = movie else {
      // A pipe is not read twice, so the edits are not known. They do not matter for a track that
      // starts at zero. Of fragments FFmpeg has only seen the first.
      return (is_in_header && first <= 0).then_some(duration);
    };
    let edits = movie.edits(id, time_base)?;
    if let Some(end) = edits.end
      && !movie.is_fragmented
    {
      let media_end = start.saturating_add(duration);
      // The durations in the file are from one decode time to the next. Where pictures are reordered,
      // these do not add up to the time in which they are shown.
      let is_exact = !edits.are_many && !(is_video && first != start);
      let is_longer = end > media_end.saturating_add(edits.precision);
      return Some(if is_longer && !is_exact {
        end
      } else {
        end.min(media_end)
      });
    }
    let first_time = if is_in_header {
      0
    } else {
      edits.first_fragment
    };
    let first_decoded = edits.media_start.saturating_add(first_time);
    // Pictures are shown later than they are decoded, unless the file has signed composition offsets:
    // for these FFmpeg moves the decode times to before the first one in the file. An index has the
    // times at which they are shown.
    let is_late = is_video && first >= first_decoded;
    let first_shown = if is_late || movie.has_whole_index {
      start
    } else {
      first_decoded
    };
    Some(first_shown.saturating_add(duration.saturating_sub(first_time)))
  }

  /// See `StreamInfo::late`. FFmpeg says for AAC how many samples of an `iTunSMPB` tag are not to be
  /// heard, but lets the packets start at zero. With an edit list they start before it.
  fn uncounted_delay(&mut self, stream: &StreamInfo) -> i64 {
    let time_base = AVRational::new(stream.time_base.0, stream.time_base.1);
    let (AVCodecID::Aac, 1.., Some(rate @ 1..)) =
      (stream.codec_id, stream.priming, stream.sample_rate)
    else {
      return 0;
    };
    let starts_at_zero = self.key_frame_after(stream.index, i64::MIN) == Some(0);
    if !starts_at_zero || time_base.num < 1 || time_base.den < 1 {
      return 0;
    }
    let sample_time = AVRational::new(1, rate as i32);
    // SAFETY: only computes
    unsafe { av_rescale_q(stream.priming.into(), sample_time, time_base) }
  }

  /// Parse stream information from format context
  fn parse_streams(&mut self) {
    let nb_streams = unsafe { fffmt_get_nb_streams(self.ptr.as_ptr()) };

    self.streams.clear();
    self.streams.reserve(nb_streams as usize);

    for i in 0..nb_streams {
      let stream = unsafe { fffmt_get_stream(self.ptr.as_ptr(), i) };
      if stream.is_null() {
        continue;
      }

      let codecpar = unsafe { ffstream_get_codecpar(stream) };
      if codecpar.is_null() {
        continue;
      }

      // Get codec type
      let codec_type_raw = unsafe { ffcodecpar_get_codec_type(codecpar) };
      let Some(media_type) = MediaType::from_ffmpeg(codec_type_raw) else {
        continue; // Skip unknown stream types
      };

      // Get basic info
      let index = unsafe { ffstream_get_index(stream) };
      let codec_id_raw = unsafe { ffcodecpar_get_codec_id(codecpar) };
      let codec_id = AVCodecID::from_raw(codec_id_raw);
      let codec_tag = unsafe { ffcodecpar_get_codec_tag(codecpar) }.to_le_bytes();

      // Get time base
      let mut time_base_num = 0i32;
      let mut time_base_den = 0i32;
      unsafe {
        ffstream_get_time_base(stream, &mut time_base_num, &mut time_base_den);
      }

      // Get extradata
      let extradata_ptr = unsafe { ffcodecpar_get_extradata(codecpar) };
      let extradata_size = unsafe { ffcodecpar_get_extradata_size(codecpar) };
      let extradata = if !extradata_ptr.is_null() && extradata_size > 0 {
        Some(unsafe { std::slice::from_raw_parts(extradata_ptr, extradata_size as usize).to_vec() })
      } else {
        None
      };

      // Video-specific info
      let (width, height, pixel_format) = if media_type == MediaType::Video {
        let w = unsafe { ffcodecpar_get_width(codecpar) };
        let h = unsafe { ffcodecpar_get_height(codecpar) };
        let fmt = unsafe { ffcodecpar_get_format(codecpar) };
        let (w, h) = match (u32::try_from(w), u32::try_from(h)) {
          (Ok(w @ 1..), Ok(h @ 1..)) => (Some(w), Some(h)),
          _ => (None, None),
        };
        (w, h, Some(AVPixelFormat::from_raw(fmt)))
      } else {
        (None, None, None)
      };

      // Audio-specific info
      let (sample_rate, channels) = if media_type == MediaType::Audio {
        let sr = unsafe { ffcodecpar_get_sample_rate(codecpar) };
        let ch = unsafe { ffcodecpar_get_channels(codecpar) };
        (
          Some(u32::try_from(sr).unwrap_or(0)),
          Some(u32::try_from(ch).unwrap_or(0)),
        )
      } else {
        (None, None)
      };

      let mut frame_rate = (0, 0);
      let mut color = StreamColor::default();
      let mut display_matrix = None;
      let mut display_aspect = None;
      let mut coded_pixels_are_oblong = false;
      if media_type == MediaType::Video {
        unsafe {
          ffstream_get_avg_frame_rate(stream, &mut frame_rate.0, &mut frame_rate.1);
          color = StreamColor {
            primaries: ffcodecpar_get_color_primaries(codecpar),
            transfer: ffcodecpar_get_color_trc(codecpar),
            matrix: ffcodecpar_get_color_space(codecpar),
            range: ffcodecpar_get_color_range(codecpar),
          };
          let mut matrix = [0; 9];
          if ffcodecpar_get_display_matrix(codecpar, &mut matrix) != 0 {
            display_matrix = Some(matrix);
          }
          let pixel = av_guess_sample_aspect_ratio(self.ptr.as_ptr(), stream, ptr::null_mut());
          display_aspect = width
            .zip(height)
            .and_then(|size| aspect_of_picture(pixel, size));
          let mut coded = (0, 0);
          ffcodecpar_get_sample_aspect_ratio(codecpar, &mut coded.0, &mut coded.1);
          coded_pixels_are_oblong = coded.0 > 0 && coded.1 > 0 && coded.0 != coded.1;
        }
      }
      let disposition = unsafe { ffstream_get_disposition(stream) };

      self.streams.push(StreamInfo {
        index,
        media_type,
        codec_id,
        codec_tag,
        width,
        height,
        pixel_format,
        sample_rate,
        channels,
        priming: unsafe { ffcodecpar_get_initial_padding(codecpar) },
        late: 0,
        time_base: (time_base_num, time_base_den),
        duration: None,
        extradata,
        profile: unsafe { ffcodecpar_get_profile(codecpar) },
        level: unsafe { ffcodecpar_get_level(codecpar) },
        frame_rate,
        color,
        display_matrix,
        display_aspect,
        coded_pixels_are_oblong,
        attached_picture: disposition & disposition::ATTACHED_PIC != 0,
      });
    }
  }

  /// Get all streams
  pub fn streams(&self) -> &[StreamInfo] {
    &self.streams
  }

  /// Read the next packet from the container
  ///
  /// Returns `Ok(Some((packet, stream_index)))` if a packet was read,
  /// `Ok(None)` on EOF, or `Err` on error. A packet that the file ends in is left out.
  pub fn read_packet(&mut self) -> Result<Option<(super::Packet, i32)>, CodecError> {
    let mut packet = super::Packet::new()?;

    let ret = loop {
      let ret = unsafe { av_read_frame(self.ptr.as_ptr(), packet.as_mut_ptr()) };
      if ret < 0 || packet.flags() & pkt_flag::CORRUPT == 0 {
        break ret;
      }
      packet.unref();
    };

    if ret == AVERROR_EOF {
      // FFmpeg also reports a failed read as the end of the file
      return match self.io.error() {
        Some(code) => Err(FFmpegError::from_code(code).into()),
        None => Ok(None),
      };
    }

    if ret < 0 {
      return Err(FFmpegError::from_code(ret).into());
    }

    let stream_index = packet.stream_index();
    if let Some(rate) = self.coded_rates.get_mut(&stream_index)
      && !rate.note(&packet)
    {
      self.coded_rates.remove(&stream_index);
    }
    self.restore_duration(&mut packet);
    Ok(Some((packet, stream_index)))
  }

  /// Give a packet of VP8 or VP9 in MP4 the duration that it has in the file. FFmpeg makes one up from
  /// the average of the frame rate for these codecs.
  fn restore_duration(&self, packet: &mut super::Packet) {
    let Some(info) = self.get_stream(packet.stream_index()) else {
      return;
    };
    if self.container != InputContainer::IsoBmff
      || !matches!(info.codec_id, AVCodecID::Vp8 | AVCodecID::Vp9)
    {
      return;
    }
    // The last one lasts until the end of the track. If FFmpeg reads the fragments one after the
    // other, the last one that it knows is only that of a fragment.
    let end = info.duration.filter(|_| !self.reads_fragments_late);
    // SAFETY: the stream belongs to the context. These codecs do not reorder pictures, so the time in
    // the index is that of the packet.
    let duration = unsafe {
      let stream = fffmt_get_stream(self.ptr.as_ptr(), info.index as u32);
      ffstream_get_time_to_next(stream, packet.dts(), end.unwrap_or(AV_NOPTS_VALUE))
    };
    if duration > 0 {
      packet.set_duration(duration);
    }
  }

  /// Whether FFmpeg makes up the durations of a stream from a frame rate that is not that of the
  /// pictures. This can turn out later than with the first packet.
  pub fn makes_up_durations(&self, stream_index: i32) -> bool {
    let rate = self.coded_rates.get(&stream_index);
    rate.is_some_and(|rate| rate.is_wrong)
  }

  /// Whether the first packets can change what `makes_up_durations` says
  pub fn has_coded_rates(&self) -> bool {
    !self.coded_rates.is_empty()
  }

  /// Seek to the last keyframe at or before `timestamp`, which is in the time base of the stream, or
  /// in microseconds for the stream -1, which is any
  pub fn seek(&mut self, stream_index: i32, timestamp: i64) -> Result<(), CodecError> {
    // FFmpeg takes any index and reads what lies there
    let exists = |index| unsafe { !fffmt_get_stream(self.ptr.as_ptr(), index).is_null() };
    if stream_index != -1 && !u32::try_from(stream_index).is_ok_and(exists) {
      return Err(CodecError::InvalidState("No such stream".to_string()));
    }
    for rate in self.coded_rates.values_mut() {
      rate.last = None;
    }
    let ret = unsafe {
      av_seek_frame(
        self.ptr.as_ptr(),
        stream_index,
        timestamp,
        seek_flag::BACKWARD,
      )
    };

    match ret {
      0.. => Ok(()),
      // FFmpeg's "no" here, not the errno of the same value
      -1 => Err(CodecError::Container(
        "the stream has no key frame to seek to".into(),
      )),
      _ => Err(FFmpegError::from_code(ret).into()),
    }
  }

  /// The decode time of the first key frame after `timestamp`, as far as FFmpeg has an index. Both are
  /// in the time base of the stream.
  pub fn key_frame_after(&mut self, stream_index: i32, timestamp: i64) -> Option<i64> {
    let index = u32::try_from(stream_index).ok()?;
    let mut found = 0;
    // SAFETY: the context is valid, and the function checks the index of the stream
    let is_found =
      unsafe { fffmt_get_key_frame_after(self.ptr.as_ptr(), index, timestamp, &mut found) != 0 };
    is_found.then_some(found)
  }

  /// How many packets of all streams FFmpeg has in its index
  pub fn index_size(&self) -> i64 {
    let size_of = |index| i64::from(unsafe { fffmt_get_index_size(self.ptr.as_ptr(), index) });
    (0..unsafe { fffmt_get_nb_streams(self.ptr.as_ptr()) })
      .map(size_of)
      .sum()
  }

  /// Whether FFmpeg reads the index bit by bit, as in an MP4 file of many fragments. It goes to the
  /// fragment that it needs, so what lies between two parts of the index can be missing.
  pub fn index_grows(&self) -> bool {
    self.index_size() != self.first_index_size
  }

  /// When the media end, in microseconds from zero
  pub fn duration_us(&self) -> Option<i64> {
    self.duration.filter(|duration| *duration > 0)
  }

  /// Get stream info by index
  pub fn get_stream(&self, index: i32) -> Option<&StreamInfo> {
    self.streams.iter().find(|s| s.index == index)
  }
}

impl CodedRate {
  /// `None` when the bitstream of the stream names no rate
  ///
  /// # Safety
  /// `stream` must be valid.
  unsafe fn of(stream: *mut AVStream, info: &StreamInfo) -> Option<Self> {
    let (mut num, mut den) = (0, 0);
    unsafe { ffcodecpar_get_framerate(ffstream_get_codecpar(stream), &mut num, &mut den) };
    if info.media_type != MediaType::Video || num < 1 || den < 1 {
      return None;
    }
    let units = i64::from(info.time_base.0) * i64::from(num);
    let picture = (i64::from(info.time_base.1) * i64::from(den)).checked_div(units)?;
    (picture > 0).then_some(Self {
      picture,
      last: None,
      is_wrong: false,
    })
  }

  /// Compare the rate with the next packet. `false` when the file has durations after all.
  fn note(&mut self, packet: &super::Packet) -> bool {
    if packet.dts() != AV_NOPTS_VALUE
      && let Some(last) = self.last.replace(packet.dts())
    {
      // Timestamps are rounded
      let most = (self.picture / 8).max(1);
      let distance = packet.dts().saturating_sub(last);
      self.is_wrong |= !(self.picture - most..=self.picture + most).contains(&distance);
    }
    packet.duration() <= 0 || packet.duration() == self.picture
  }
}

/// When a movie ends whose tracks end at these times, or `None` when one of them is not known.
///
/// Subtitles and chapters only count when there is nothing else. They can go on for much longer, as in
/// a video that was cut.
fn end_of_movie(ends: &[(MediaType, Option<i64>)]) -> Option<i64> {
  let is_media = |media_type| matches!(media_type, MediaType::Video | MediaType::Audio);
  let has_media = ends.iter().any(|(media_type, _)| is_media(*media_type));
  let counted = ends
    .iter()
    .filter(|(media_type, _)| is_media(*media_type) == has_media);
  let ends: Option<Vec<i64>> = counted.map(|(_, end)| *end).collect();
  ends?.into_iter().max()
}

/// Width to height of a picture with this shape of a pixel, or `None` when that is square or not
/// known.
fn aspect_of_picture(pixel: AVRational, (width, height): (u32, u32)) -> Option<AVRational> {
  if pixel.num == pixel.den {
    return None;
  }
  let picture = AVRational::reduce(
    i64::from(pixel.num) * i64::from(width),
    i64::from(pixel.den) * i64::from(height),
  );
  (picture.num > 0 && picture.den > 0).then_some(picture)
}

/// # Safety
/// `ctx` must be a valid format context.
unsafe fn set_option(
  ctx: *mut AVFormatContext,
  name: &CStr,
  value: &CStr,
) -> Result<(), CodecError> {
  let ret = unsafe { av_opt_set(ctx.cast(), name.as_ptr(), value.as_ptr(), 0) };
  if ret < 0 {
    return Err(FFmpegError::from_code(ret).into());
  }
  Ok(())
}

impl Drop for DemuxerContext {
  fn drop(&mut self) {
    // Leaves our I/O alone, which FFmpeg knows it did not open
    let mut ptr = self.ptr.as_ptr();
    unsafe { avformat_close_input(&mut ptr) };
  }
}

// SAFETY: DemuxerContext owns all its resources and can be safely sent between threads
unsafe impl Send for DemuxerContext {}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::Packet;
  use crate::codec::io_buffer::BufferInput;
  use crate::codec::muxer::{
    AudioStreamConfig, ContainerFormat, Layout, MuxerContext, MuxerOutput,
  };
  use crate::ffi::AVSampleFormat;

  #[test]
  fn a_seek_needs_a_stream_of_the_file() {
    let mut muxer = MuxerContext::new(ContainerFormat::Mkv, MuxerOutput::Buffer).unwrap();
    let index = muxer
      .add_audio_stream(&AudioStreamConfig {
        codec_id: AVCodecID::Mp3,
        sample_rate: 48_000,
        channels: 2,
        sample_format: AVSampleFormat::Fltp,
        frame_size: Some(1152),
        priming: 0,
        bits_per_sample: None,
        extradata: None,
      })
      .unwrap();
    let layout = Layout::Matroska { live: false };
    muxer.write_header(layout, &[0]).unwrap();
    for i in 0..10 {
      let mut packet = Packet::new().unwrap();
      packet.copy_data_from(&[0xFF, 0xFB, 0x90, 0]).unwrap();
      packet.set_stream_index(index);
      packet.set_pts(24 * i);
      packet.set_dts(24 * i);
      muxer.write_packet(&mut packet).unwrap();
    }
    muxer.write_trailer().unwrap();
    let file = BufferInput::new(muxer.take_buffer().unwrap().concat());
    let mut demuxer = DemuxerContext::open(file, InputContainer::Matroska).unwrap();
    for missing in [1, 1000, -2, i32::MIN, i32::MAX] {
      assert!(demuxer.seek(missing, 0).is_err(), "{missing}");
    }
    demuxer.seek(index, 0).unwrap();
    demuxer.seek(-1, 0).unwrap();
  }

  #[test]
  fn test_media_type_conversion() {
    assert_eq!(
      MediaType::from_ffmpeg(media_type::VIDEO),
      Some(MediaType::Video)
    );
    assert_eq!(
      MediaType::from_ffmpeg(media_type::AUDIO),
      Some(MediaType::Audio)
    );
    assert_eq!(MediaType::from_ffmpeg(-1), None);
  }
}
