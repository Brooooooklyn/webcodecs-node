//! Demuxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for demuxing operations.

use super::CodecError;
use super::avio_context::{CustomIOContext, restrict_io};
use super::io_buffer::InputStream;
use crate::ffi::accessors::{
  ffcodecpar_get_channels, ffcodecpar_get_codec_id, ffcodecpar_get_codec_tag,
  ffcodecpar_get_codec_type, ffcodecpar_get_color_primaries, ffcodecpar_get_color_range,
  ffcodecpar_get_color_space, ffcodecpar_get_color_trc, ffcodecpar_get_display_matrix,
  ffcodecpar_get_extradata, ffcodecpar_get_extradata_size, ffcodecpar_get_format,
  ffcodecpar_get_height, ffcodecpar_get_initial_padding, ffcodecpar_get_level,
  ffcodecpar_get_profile, ffcodecpar_get_sample_aspect_ratio, ffcodecpar_get_sample_rate,
  ffcodecpar_get_width, fffmt_get_duration, fffmt_get_index_size, fffmt_get_key_frame_after,
  fffmt_get_nb_streams, fffmt_get_stream, fffmt_is_duration_guessed, fffmt_set_pb,
  ffstream_drop_uneven_frame_rate, ffstream_get_avg_frame_rate, ffstream_get_codecpar,
  ffstream_get_disposition, ffstream_get_end, ffstream_get_index, ffstream_get_time_base,
};
use crate::ffi::avformat::{
  AVFormatContext, av_find_input_format, av_guess_sample_aspect_ratio, av_read_frame,
  av_seek_frame, avformat_alloc_context, avformat_close_input, avformat_find_stream_info,
  avformat_free_context, avformat_open_input, disposition, media_type, seek_flag,
};
use crate::ffi::avutil::{av_opt_set, av_rescale_q};
use crate::ffi::error::{AVERROR_EOF, AVERROR_INVALIDDATA};
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
  AVPixelFormat, AVRational, FFmpegError, pkt_flag,
};
use std::ffi::CStr;
use std::io::{self, Read, SeekFrom};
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

/// Whether a file of ISO base media boxes is an AVIF or HEIF image: it has a `meta` box, but no
/// movie. An error when there are too many boxes to tell.
///
/// FFmpeg without our patches makes a track of each picture and tile in it. Some broken images
/// keep it busy for ever, and others take gigabytes.
fn is_image(input: &mut impl InputStream) -> io::Result<bool> {
  // Each one costs a read of its own
  const MAX_BOXES: usize = 10_000;

  let size = input.size()?;
  let mut position = 0_u64;
  let mut has_meta = false;
  for _ in 0..MAX_BOXES {
    let mut header = Vec::with_capacity(16);
    input.seek(SeekFrom::Start(position))?;
    input.by_ref().take(16).read_to_end(&mut header)?;
    let Some((length, rest)) = header.split_first_chunk() else {
      return Ok(has_meta);
    };
    let (kind, rest) = rest.split_at(rest.len().min(4));
    if kind == b"moov" {
      return Ok(false);
    }
    has_meta |= kind == b"meta";
    let length = match u32::from_be_bytes(*length) {
      1 => rest
        .first_chunk()
        .map_or(0, |long| u64::from_be_bytes(*long)),
      short => u64::from(short),
    };
    // 0 stands for the rest of the file
    if length < 8 || length >= size.saturating_sub(position) {
      return Ok(has_meta);
    }
    position += length;
  }
  if has_meta {
    return Ok(true);
  }
  let message = format!("The input has more than {MAX_BOXES} boxes before its moov box");
  Err(io::Error::new(io::ErrorKind::InvalidData, message))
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
  /// When the stream ends, in time_base units from zero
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
  /// Cached stream information
  streams: Vec<StreamInfo>,
  /// What `index_size()` was after opening
  first_index_size: i64,
}

impl DemuxerContext {
  /// Open an input for demuxing
  pub fn open(
    mut input: impl InputStream + 'static,
    container: InputContainer,
  ) -> Result<Self, CodecError> {
    if container == InputContainer::IsoBmff && input.is_seekable() {
      let image = is_image(&mut input).and_then(|image| input.rewind().map(|()| image));
      if image.map_err(|error| CodecError::Container(error.to_string()))? {
        return Err(CodecError::Container(
          "The input is an AVIF or HEIF image, not an MP4 movie".into(),
        ));
      }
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
      streams: Vec::new(),
      first_index_size: 0,
    };
    demuxer.parse_streams();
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
    for (stream, declared) in streams.iter_mut().zip(declared) {
      // What the container says is about pictures of the size that it gives. The bitstream may crop
      // them, for example from 1088 rows to 1080.
      stream.display_aspect = declared.display_aspect.or(stream.display_aspect);
      if container == InputContainer::IsoBmff {
        // The delay is in samples of the declared rate, not of the one that SBR makes of it
        stream.late = demuxer.uncounted_delay(&declared);
        let end = stream.duration.map(|end| end.saturating_sub(stream.late));
        stream.duration = end.filter(|end| *end > 0);
      }
    }
    demuxer.streams = streams;
    for index in 0..unsafe { fffmt_get_nb_streams(ctx) } {
      // SAFETY: the stream belongs to the context
      unsafe { ffstream_drop_uneven_frame_rate(fffmt_get_stream(ctx, index)) };
    }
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

      let duration = unsafe { ffstream_get_end(stream) };
      let duration = (duration > 0 && !self.is_duration_guessed()).then_some(duration);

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
        duration,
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
    Ok(Some((packet, stream_index)))
  }

  /// Seek to the last keyframe at or before `timestamp`, which is in the time base of the stream, or
  /// in microseconds for the stream -1, which is any
  pub fn seek(&mut self, stream_index: i32, timestamp: i64) -> Result<(), CodecError> {
    // FFmpeg takes any index and reads what lies there
    let exists = |index| unsafe { !fffmt_get_stream(self.ptr.as_ptr(), index).is_null() };
    if stream_index != -1 && !u32::try_from(stream_index).is_ok_and(exists) {
      return Err(CodecError::InvalidState("No such stream".to_string()));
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

  /// Get the container duration in AV_TIME_BASE units (microseconds)
  pub fn duration_us(&self) -> Option<i64> {
    // It counts a delay that `late` is about
    let duration = if self.streams.iter().any(|stream| stream.late > 0) {
      0
    } else {
      unsafe { fffmt_get_duration(self.ptr.as_ptr()) }
    };
    // FFmpeg counts from the first picture or sample on, if no track starts at zero
    let ends = self.streams.iter().filter_map(|stream| {
      let time_base = AVRational::new(stream.time_base.0, stream.time_base.1);
      let end = stream
        .duration
        .filter(|_| time_base.num > 0 && time_base.den > 0)?;
      // SAFETY: only computes
      Some(unsafe { av_rescale_q(end, time_base, AVRational::MICROSECONDS) })
    });
    let duration = ends.fold(duration, i64::max);
    (duration > 0 && !self.is_duration_guessed()).then_some(duration)
  }

  /// FFmpeg guesses for a file that does not say how long it is, and can be wrong by 40 times.
  fn is_duration_guessed(&self) -> bool {
    unsafe { fffmt_is_duration_guessed(self.ptr.as_ptr()) != 0 }
  }

  /// Get stream info by index
  pub fn get_stream(&self, index: i32) -> Option<&StreamInfo> {
    self.streams.iter().find(|s| s.index == index)
  }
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
  fn an_image_has_a_meta_box_and_no_movie() {
    fn file(boxes: &[(&[u8], u32, usize)]) -> BufferInput {
      let mut data = Vec::new();
      for &(kind, size, payload) in boxes {
        data.extend(size.to_be_bytes());
        data.extend(kind);
        data.extend(vec![0; payload]);
      }
      BufferInput::new(data)
    }
    let ftyp: (&[u8], u32, usize) = (b"ftyp", 16, 8);
    let meta: (&[u8], u32, usize) = (b"meta", 12, 4);
    let moov: (&[u8], u32, usize) = (b"moov", 12, 4);
    let free: (&[u8], u32, usize) = (b"free", 8, 0);
    // Whose size is in 64 bits
    let mut long = file(&[ftyp, (b"mdat", 1, 12), meta, moov]);
    let mut data = Vec::new();
    long.read_to_end(&mut data).unwrap();
    data[31] = 20;

    for (mut input, expected) in [
      (file(&[ftyp, meta, (b"mdat", 0, 9)]), true),
      (file(&[ftyp, (b"mdat", 9, 1), meta]), true),
      // Longer than the file
      (file(&[ftyp, (b"meta", 1000, 4)]), true),
      (file(&[ftyp, meta, moov]), false),
      (file(&[ftyp, moov, meta]), false),
      (BufferInput::new(data[..36].to_vec()), false),
      (BufferInput::new(data[..48].to_vec()), true),
      (BufferInput::new(data), false),
      (file(&[ftyp, (b"mdat", 7, 9), meta]), false),
      (file(&[ftyp, (b"mdat", 0, 0), meta]), false),
      (file(&[]), false),
      (BufferInput::new(b"text".to_vec()), false),
      (BufferInput::new(b"\0\0\0\x08me".to_vec()), false),
      (file(&vec![meta; 10_001]), true),
      (
        file(&[&[ftyp][..], &[free; 9_990], &[moov]].concat()),
        false,
      ),
    ] {
      assert_eq!(is_image(&mut input).unwrap(), expected);
    }
    for last in [meta, moov] {
      let boxes = [&[ftyp][..], &[free; 10_000], &[last]].concat();
      assert!(is_image(&mut file(&boxes)).is_err());
    }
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
