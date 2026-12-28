//! Demuxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for demuxing operations.

use super::CodecError;
use super::avio_context::{CustomIOContext, restrict_io};
use super::io_buffer::{InputStream, Rereadable};
use super::mp4_boxes::{self, Contents, LateFragments, Movie};
use super::picture_times::PictureTimes;
use crate::ffi::accessors::{
  ffcodecpar_get_channels, ffcodecpar_get_codec_id, ffcodecpar_get_codec_tag,
  ffcodecpar_get_codec_type, ffcodecpar_get_color_primaries, ffcodecpar_get_color_range,
  ffcodecpar_get_color_space, ffcodecpar_get_color_trc, ffcodecpar_get_display_matrix,
  ffcodecpar_get_extradata, ffcodecpar_get_extradata_size, ffcodecpar_get_format,
  ffcodecpar_get_framerate, ffcodecpar_get_height, ffcodecpar_get_initial_padding,
  ffcodecpar_get_level, ffcodecpar_get_profile, ffcodecpar_get_sample_aspect_ratio,
  ffcodecpar_get_sample_rate, ffcodecpar_get_width, fffmt_find_stream_info, fffmt_get_duration,
  fffmt_get_index_size, fffmt_get_key_frame_after, fffmt_get_nb_streams, fffmt_get_stream,
  fffmt_set_pb, ffstream_drop_uneven_frame_rate, ffstream_get_avg_frame_rate,
  ffstream_get_codecpar, ffstream_get_disposition, ffstream_get_duration, ffstream_get_id,
  ffstream_get_index, ffstream_get_real_frame_rate, ffstream_get_start_time,
  ffstream_get_time_base, ffstream_get_time_to_next, ffstream_is_encrypted,
  ffstream_mark_time_base, ffstream_set_rate_of_one_unit, ffstream_set_time_base,
};
use crate::ffi::avformat::{
  AVFormatContext, AVStream, av_find_input_format, av_guess_sample_aspect_ratio, av_read_frame,
  av_seek_frame, avformat_alloc_context, avformat_close_input, avformat_free_context,
  avformat_open_input, disposition, media_type, seek_flag,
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
  /// Whether a track of Matroska needs a key, so that its packets cannot be looked into
  pub is_encrypted: bool,
}

impl StreamInfo {
  fn time_base(&self) -> AVRational {
    AVRational::new(self.time_base.0, self.time_base.1)
  }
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
  /// The fragments of an MP4 file that FFmpeg reads only when it gets there
  late_fragments: Option<LateFragments>,
  /// The videos of a Matroska file that does not name their frame rate, with their time bases. Their
  /// packets have a duration in the file, or none.
  videos_without_rate: Vec<(i32, AVRational)>,
  /// Those of them whose bitstream can name one
  marked: Vec<(i32, AVRational)>,
  /// What `index_size()` was after opening
  first_index_size: i64,
  /// How many of the packets are left that FFmpeg read when it opened the file
  first_packets: usize,
  /// By stream, for the packets without a duration: that of pictures which come at even times
  even_durations: HashMap<i32, i64>,
  /// By stream, for VP8/VP9 fragmented MP4 tracks: exact `(dts, duration)` of fragment-end samples
  /// followed by a timestamp discontinuity
  vpx_gap_durations: HashMap<i32, HashMap<i64, i64>>,
}

impl DemuxerContext {
  /// Open an input for demuxing
  pub fn open(
    input: impl InputStream + 'static,
    container: InputContainer,
  ) -> Result<Self, CodecError> {
    let is_seekable = input.is_seekable();
    let mut input = Rereadable::new(input);
    let contents = match container {
      InputContainer::IsoBmff => mp4_boxes::read(&mut input),
      InputContainer::Matroska => Ok(Contents::Movie(Movie::default())),
    };
    let contents = contents.and_then(|found| input.start_again().map(|()| found));
    let movie = match contents.map_err(|error| CodecError::Container(error.to_string()))? {
      Contents::Movie(movie) => movie,
      Contents::Image => {
        return Err(CodecError::Container(
          "The input is an AVIF or HEIF image, not an MP4 movie".into(),
        ));
      }
    };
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
    // FFmpeg looks at so many pictures of a video without a rate, but at none when it believes the rate
    // in the bitstream, or when the units of the file are long
    let pictures = (container == InputContainer::Matroska).then_some((c"fpsprobesize", c"40"));
    for (name, value) in options.into_iter().chain(pictures) {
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
      late_fragments: movie.late_fragments,
      videos_without_rate: Vec::new(),
      marked: Vec::new(),
      first_index_size: 0,
      first_packets: 0,
      even_durations: HashMap::new(),
      vpx_gap_durations: HashMap::new(),
    };
    demuxer.parse_streams();
    // avformat_find_stream_info() fills in guesses for what the file does not say
    let stream_at = |index| unsafe { fffmt_get_stream(ctx, index) };
    let times_in_header: Vec<_> = (0..unsafe { fffmt_get_nb_streams(ctx) })
      .map(|index| unsafe {
        (
          ffstream_get_start_time(stream_at(index)),
          ffstream_get_duration(stream_at(index)),
        )
      })
      .collect();
    let duration = unsafe { fffmt_get_duration(ctx) };
    let is_media = |s: &&StreamInfo| matches!(s.media_type, MediaType::Video | MediaType::Audio);
    if demuxer.streams.iter().filter(is_media).count() > MAX_PROBED_TRACKS {
      unsafe { set_option(ctx, c"codec_whitelist", c"none")? };
    }
    if container == InputContainer::Matroska {
      let is_video =
        |stream: &&StreamInfo| stream.media_type == MediaType::Video && !stream.attached_picture;
      // SAFETY: the streams belong to the context
      let has_no_rate =
        |stream: &&StreamInfo| unsafe { real_frame_rate(stream_at(stream.index as u32)) }.num == 0;
      let videos = demuxer.streams.iter().filter(is_video).filter(has_no_rate);
      for video in videos {
        unsafe { ffstream_set_rate_of_one_unit(stream_at(video.index as u32)) };
        let video_and_time_base = (video.index, video.time_base());
        demuxer.videos_without_rate.push(video_and_time_base);
        // FFmpeg does not parse HEVC in Matroska, and the others name none
        if !matches!(
          video.codec_id,
          AVCodecID::Hevc | AVCodecID::Vp8 | AVCodecID::Vp9
        ) {
          demuxer.marked.push(video_and_time_base);
        }
      }
    }
    // Those that count when FFmpeg cannot tell how long the packets are that it has read
    let mut time_bases = vec![AVRational::new(0, 1); times_in_header.len()];
    let is_below_ms =
      |time_base: AVRational| i64::from(time_base.num) * 1001 < time_base.den.into();
    let is_misled = demuxer
      .marked
      .iter()
      .any(|(_, time_base)| is_below_ms(*time_base));
    for stream in demuxer.streams.iter().filter(is_media) {
      let is_counted = is_misled && !stream.attached_picture;
      if is_counted || demuxer.is_without_rate(stream.index) {
        time_bases[stream.index as usize] = stream.time_base();
      }
    }
    let mut kept = 0;
    demuxer.mark(true);
    // SAFETY: there is a time base for each stream that the context has now
    let ret = unsafe { fffmt_find_stream_info(ctx, time_bases.as_ptr(), &mut kept) };
    demuxer.mark(false);
    demuxer.first_packets = kept as usize;
    if ret < 0 {
      return Err(FFmpegError::from_code(ret).into());
    }
    let declared = std::mem::take(&mut demuxer.streams);
    demuxer.parse_streams();
    demuxer.mark(true);
    let mut streams = std::mem::take(&mut demuxer.streams);
    // Of fragments from a pipe FFmpeg has only seen the first
    let is_end_known = is_seekable || !movie.is_fragmented;
    for stream in &mut streams {
      let prior = declared.iter().find(|d| d.index == stream.index);
      if let Some(prior) = prior {
        // What the container says is about pictures of the size that it gives. The bitstream may crop
        // them, for example from 1088 rows to 1080.
        stream.display_aspect = prior.display_aspect.or(stream.display_aspect);
      }
      // SAFETY: the stream belongs to the context
      let of_context = stream_at(stream.index as u32);
      if of_context.is_null() {
        continue;
      }
      if container == InputContainer::Matroska {
        if demuxer.is_without_rate(stream.index) {
          // FFmpeg counted the durations of one unit
          stream.frame_rate = (0, 0);
        }
        continue;
      }
      // SAFETY: as above
      unsafe { ffstream_drop_uneven_frame_rate(of_context) };
      if let Some(duration) = duration_at_rate(stream, unsafe { real_frame_rate(of_context) })
        // Rounded as FFmpeg does it
        && duration >= 1.0
      {
        demuxer.even_durations.insert(stream.index, duration as i64);
      }
      // The delay is in samples of the declared rate, not of the one that SBR makes of it
      stream.late = demuxer.uncounted_delay(prior.unwrap_or(stream));
      let times = times_in_header.get(stream.index as usize);
      let &(start, duration) = times.unwrap_or(&(0, 0));
      let id = unsafe { ffstream_get_id(of_context) } as u32;
      let is_video = stream.media_type == MediaType::Video;
      let end = movie.end_of_track(id, stream.time_base(), is_video, duration.max(0));
      // FFmpeg only has a start here if an edit list says it. Else the duration counts from zero.
      let in_header = (duration > 0).then(|| start.max(0).saturating_add(duration));
      let end = end.or(in_header).map(|end| end.saturating_sub(stream.late));
      stream.duration = end.filter(|end| *end > 0 && is_end_known);
      if matches!(stream.codec_id, AVCodecID::Vp8 | AVCodecID::Vp9) {
        let gaps = movie.fragment_gap_durations(id, stream.time_base());
        if !gaps.is_empty() {
          demuxer.vpx_gap_durations.insert(stream.index, gaps);
        }
      }
    }
    demuxer.duration = match container {
      InputContainer::IsoBmff => end_of_movie(&streams),
      InputContainer::Matroska => Some(duration),
    };
    demuxer.streams = streams;
    demuxer.first_index_size = demuxer.index_size();
    Ok(demuxer)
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
        // SAFETY: the stream belongs to the context
        is_encrypted: unsafe { ffstream_is_encrypted(stream) } != 0,
      });
    }
  }

  /// Let FFmpeg give the packets without a duration that of one unit, see
  /// `ffstream_mark_time_base()`. Whatever uses the time bases of FFmpeg needs them unmarked.
  fn mark(&mut self, is_marked: bool) {
    for (index, time_base) in &self.marked {
      // SAFETY: the stream belongs to the context
      unsafe {
        let stream = fffmt_get_stream(self.ptr.as_ptr(), *index as u32);
        match is_marked {
          true => ffstream_mark_time_base(stream),
          false => ffstream_set_time_base(stream, time_base.num, time_base.den),
        }
      }
    }
  }

  /// Whether the file may leave out durations of the stream
  pub fn is_without_rate(&self, stream_index: i32) -> bool {
    let mut streams = self.videos_without_rate.iter();
    streams.any(|(index, _)| *index == stream_index)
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

    let (ret, from_probe) = loop {
      let from_probe = self.first_packets > 0;
      self.first_packets = self.first_packets.saturating_sub(1);
      let ret = unsafe { av_read_frame(self.ptr.as_ptr(), packet.as_mut_ptr()) };
      if ret < 0 || packet.flags() & pkt_flag::CORRUPT == 0 {
        break (ret, from_probe);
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
    if packet.duration() == 1 && self.may_have_made_up_unit_duration(stream_index, from_probe) {
      packet.set_duration(0);
    }
    if self.container == InputContainer::IsoBmff {
      self.restore_duration(&mut packet);
    }
    Ok(Some((packet, stream_index)))
  }

  /// Whether a Matroska packet duration of 1 unit could have been synthesized by FFmpeg rather
  /// than read from an explicit `BlockDuration`.
  ///
  /// Marked streams (e.g. H.264/AV1) always synthesize `duration = 1` via `MARK`, and packets
  /// buffered during `find_stream_info` may have been computed before `drop_made_up_durations`.
  /// Once probe packets are drained on an unmarked parserless stream whose `r_frame_rate` is
  /// `INT_MAX/1` (with `tb.den < INT_MAX * tb.num`), FFmpeg synthesizes `0`, so `duration == 1`
  /// is a genuine 1-tick `BlockDuration`.
  fn may_have_made_up_unit_duration(&self, stream_index: i32, from_probe: bool) -> bool {
    let Some(&(_, time_base)) = self
      .videos_without_rate
      .iter()
      .find(|(index, _)| *index == stream_index)
    else {
      return false;
    };
    if from_probe || self.marked.iter().any(|(index, _)| *index == stream_index) {
      return true;
    }
    if i64::from(time_base.den) >= i64::from(i32::MAX) * i64::from(time_base.num.max(0)) {
      return true;
    }
    let Some(index) = u32::try_from(stream_index).ok() else {
      return true;
    };
    // SAFETY: the stream belongs to the context
    let stream = unsafe { fffmt_get_stream(self.ptr.as_ptr(), index) };
    if stream.is_null() {
      return true;
    }
    unsafe { real_frame_rate(stream) != AVRational::new(i32::MAX, 1) }
  }

  /// Give a packet of VP8 or VP9 in MP4 the duration that it has in the file. FFmpeg makes one up from
  /// the average of the frame rate for these codecs.
  fn restore_duration(&self, packet: &mut super::Packet) {
    let Some(info) = self.get_stream(packet.stream_index()) else {
      return;
    };
    if !matches!(info.codec_id, AVCodecID::Vp8 | AVCodecID::Vp9) {
      return;
    }
    if let Some(gaps) = self.vpx_gap_durations.get(&info.index)
      && let Some(&duration) = gaps.get(&packet.dts())
      && duration > 0
    {
      packet.set_duration(duration);
      return;
    }
    // The last one lasts until the end of the track
    let end = info.duration.unwrap_or(AV_NOPTS_VALUE);
    let late = self.late_fragments;
    let known = late.map_or(i64::MAX, |late| late.index as i64);
    let whole = late.and_then(|late| late.single);
    let whole = whole.map_or(i64::MAX, |start| start as i64);
    // SAFETY: the stream belongs to the context. These codecs do not reorder pictures, so the time in
    // the index is that of the packet.
    let duration = unsafe {
      let stream = fffmt_get_stream(self.ptr.as_ptr(), info.index as u32);
      ffstream_get_time_to_next(stream, packet.dts(), known, whole, end)
    };
    if duration > 0 {
      packet.set_duration(duration);
    }
  }

  /// How many bytes were read of the input so far, some of them again and again
  pub fn bytes_read(&mut self) -> u64 {
    self.io.bytes_read()
  }

  /// Whether FFmpeg has read the next packet already, when it opened the file
  pub fn has_first_packet(&self) -> bool {
    self.first_packets > 0
  }

  /// Whether the input has ended. FFmpeg can still have some of it, but does not wait for more.
  pub fn is_at_end(&self) -> bool {
    self.io.is_at_end()
  }

  /// Find out from the first packets of the file whether the pictures of the videos without a rate come
  /// at even times. `reordered` says how many can be decoded before one that is shown earlier, or `None`
  /// when these are all packets.
  pub fn find_even_durations<'a>(
    &mut self,
    packets: impl Iterator<Item = &'a (super::Packet, i32)>,
    reordered: impl Fn(&StreamInfo) -> Option<usize>,
  ) {
    let mut found: HashMap<i32, (Vec<i64>, Vec<i64>)> = HashMap::new();
    for (packet, stream_index) in packets.filter(|(packet, _)| self.is_shown(packet)) {
      let (times, durations) = found.entry(*stream_index).or_default();
      // Some tracks only have decode times
      times.push(match packet.pts() {
        AV_NOPTS_VALUE => packet.dts(),
        time => time,
      });
      durations.push(packet.duration());
    }
    for (stream_index, time_base) in &self.videos_without_rate {
      let mut streams = self.streams.iter_mut();
      let (Some((times, durations)), Some(info)) = (
        found.remove(stream_index),
        streams.find(|stream| stream.index == *stream_index),
      ) else {
        continue;
      };
      let Some(times) = PictureTimes::new(&times, reordered(info)) else {
        continue;
      };
      if let Some(rate) = times.usual_rate(durations, *time_base) {
        info.frame_rate = (rate.num, rate.den);
      }
      // SAFETY: the stream belongs to the context
      let coded = unsafe {
        let stream = fffmt_get_stream(self.ptr.as_ptr(), *stream_index as u32);
        coded_frame_rate(stream)
      };
      if let Some(duration) = times.even_duration(duration_at_rate(info, coded)) {
        self.even_durations.insert(*stream_index, duration);
      }
    }
  }

  /// Whether a packet has a picture to show. VP8 has others that later ones refer to, at the time of the
  /// next picture or just before it.
  pub fn is_shown(&self, packet: &super::Packet) -> bool {
    let stream = self.get_stream(packet.stream_index());
    let is_vp8 = stream.is_some_and(|s| s.codec_id == AVCodecID::Vp8 && !s.is_encrypted);
    const SHOW_FRAME: u8 = 1 << 4;
    let first = packet.as_slice().first();
    !is_vp8 || first.is_none_or(|first| first & SHOW_FRAME != 0)
  }

  /// Give a packet of a video that has no duration in the file the one that its pictures have, if they
  /// come at even times
  pub fn complete_duration(&self, packet: &mut super::Packet) {
    if packet.duration() == 0
      && let Some(duration) = self.even_durations.get(&packet.stream_index())
      && self.is_shown(packet)
    {
      packet.set_duration(*duration);
    }
  }

  /// Seek to the last keyframe at or before `timestamp`, which is in the time base of the stream, or
  /// in microseconds for the stream -1, which is any
  pub fn seek(&mut self, stream_index: i32, timestamp: i64) -> Result<(), CodecError> {
    // FFmpeg takes any index and reads what lies there
    let exists = |index| unsafe { !fffmt_get_stream(self.ptr.as_ptr(), index).is_null() };
    if stream_index != -1 && !u32::try_from(stream_index).is_ok_and(exists) {
      return Err(CodecError::InvalidState("No such stream".to_string()));
    }
    self.mark(false);
    let ret = unsafe {
      av_seek_frame(
        self.ptr.as_ptr(),
        stream_index,
        timestamp,
        seek_flag::BACKWARD,
      )
    };
    self.mark(true);

    match ret {
      0.. => {
        self.first_packets = 0;
        Ok(())
      }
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

/// The frame rate in the bitstream, or zero. Often it is only what an encoder was told once, and says
/// nothing about when the pictures come.
///
/// # Safety
/// `stream` must be valid.
unsafe fn coded_frame_rate(stream: *mut AVStream) -> AVRational {
  let mut rate = AVRational::new(0, 1);
  unsafe { ffcodecpar_get_framerate(ffstream_get_codecpar(stream), &mut rate.num, &mut rate.den) };
  rate
}

/// The frame rate that the file names, or that FFmpeg found in the first timestamps, see
/// `ffstream_drop_uneven_frame_rate()`. Zero if there is none.
///
/// # Safety
/// `stream` must be valid.
unsafe fn real_frame_rate(stream: *mut AVStream) -> AVRational {
  let mut rate = AVRational::new(0, 1);
  unsafe { ffstream_get_real_frame_rate(stream, &mut rate.num, &mut rate.den) };
  rate
}

/// How long a picture lasts, in the time base of the stream, if that is a video
fn duration_at_rate(info: &StreamInfo, rate: AVRational) -> Option<f64> {
  if info.media_type != MediaType::Video || rate.num < 1 || rate.den < 1 || info.time_base.0 < 1 {
    return None;
  }
  let per_picture = i64::from(info.time_base.1) * i64::from(rate.den);
  Some(per_picture as f64 / (i64::from(info.time_base.0) * i64::from(rate.num)) as f64)
}

/// When the last track of a movie ends, in microseconds from zero.
///
/// Subtitles and chapters only count when there is nothing else. They can go on for much longer, as in
/// a video that was cut.
fn end_of_movie(streams: &[StreamInfo]) -> Option<i64> {
  let is_media = |s: &&StreamInfo| matches!(s.media_type, MediaType::Video | MediaType::Audio);
  let tracks = || streams.iter().filter(|stream| !stream.attached_picture);
  let has_media = tracks().any(|stream| is_media(&stream));
  let counted = tracks().filter(|stream| is_media(stream) == has_media);
  // SAFETY: only computes
  let microseconds = |s: &StreamInfo| {
    Some(unsafe { av_rescale_q(s.duration?, s.time_base(), AVRational::MICROSECONDS) })
  };
  counted.filter_map(microseconds).max()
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
