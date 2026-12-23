//! Demuxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for demuxing operations.

use super::CodecError;
use super::avio_context::{CustomIOContext, restrict_io};
use super::io_buffer::{BufferInput, FileInput, InputStream};
use crate::ffi::accessors::{
  ffcodecpar_get_channels, ffcodecpar_get_codec_id, ffcodecpar_get_codec_type,
  ffcodecpar_get_color_primaries, ffcodecpar_get_color_range, ffcodecpar_get_color_space,
  ffcodecpar_get_color_trc, ffcodecpar_get_extradata, ffcodecpar_get_extradata_size,
  ffcodecpar_get_format, ffcodecpar_get_height, ffcodecpar_get_level, ffcodecpar_get_profile,
  ffcodecpar_get_sample_rate, ffcodecpar_get_width, fffmt_get_duration, fffmt_get_nb_streams,
  fffmt_get_stream, fffmt_set_pb, ffstream_get_avg_frame_rate, ffstream_get_codecpar_const,
  ffstream_get_disposition, ffstream_get_duration, ffstream_get_index, ffstream_get_time_base,
};
use crate::ffi::avformat::{
  AVFormatContext, av_find_best_stream, av_find_input_format, av_read_frame, av_seek_frame,
  avformat_alloc_context, avformat_close_input, avformat_find_stream_info, avformat_free_context,
  avformat_open_input, disposition, media_type, seek_flag,
};
use crate::ffi::avutil::av_opt_set;
use crate::ffi::error::AVERROR_EOF;
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
  AVPixelFormat, AVSampleFormat, FFmpegError,
};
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
  /// MP4, MOV, AVIF and the other files made of ISO base media boxes
  IsoBmff,
  /// Matroska and its subset WebM
  Matroska,
  /// JPEG XL, animated or not
  JpegXl,
}

/// Decoders that `avformat_find_stream_info` may run to learn what a container
/// does not say. The rest of FFmpeg's decoders never see the input.
///
/// AV1 is not among them: its decoders really decode a picture, while the
/// configuration record and the parser already tell all there is to know.
const PROBE_DECODERS: &CStr = c"h264,hevc,vp8,vp9,\
  aac,opus,libopus,mp3,mp3float,flac,vorbis,alac,\
  pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,\
  pcm_alaw,pcm_mulaw,libjxl,libjxl_anim";

/// With more audio and video tracks than this, only what the container says of
/// them is used. A decoder for each could take gigabytes, for a file that holds
/// little more than the track headers.
const MAX_PROBED_TRACKS: usize = 16;

impl InputContainer {
  /// The FFmpeg demuxer, or `None` when it is probed for among `whitelist`.
  fn demuxer(self) -> Option<&'static CStr> {
    match self {
      Self::IsoBmff => Some(c"mov"),
      Self::Matroska => Some(c"matroska"),
      Self::JpegXl => None,
    }
  }

  /// The names of the FFmpeg demuxers that may run.
  fn whitelist(self) -> &'static CStr {
    match self {
      Self::IsoBmff => c"mov,mp4,m4a,3gp,3g2,mj2",
      Self::Matroska => c"matroska,webm",
      Self::JpegXl => c"jpegxl_anim,jpegxl_pipe",
    }
  }

  fn name(self) -> &'static str {
    match self {
      Self::IsoBmff => "MP4",
      Self::Matroska => "Matroska or WebM",
      Self::JpegXl => "JPEG XL",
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
  /// Convert to FFmpeg media type constant
  fn ffmpeg_type(&self) -> c_int {
    match self {
      MediaType::Video => media_type::VIDEO,
      MediaType::Audio => media_type::AUDIO,
      MediaType::Subtitle => media_type::SUBTITLE,
      MediaType::Data => media_type::DATA,
    }
  }

  /// Convert from FFmpeg media type constant
  fn from_ffmpeg(value: c_int) -> Option<Self> {
    match value {
      x if x == media_type::VIDEO => Some(MediaType::Video),
      x if x == media_type::AUDIO => Some(MediaType::Audio),
      x if x == media_type::SUBTITLE => Some(MediaType::Subtitle),
      x if x == media_type::DATA => Some(MediaType::Data),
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
  /// Video width (if video)
  pub width: Option<u32>,
  /// Video height (if video)
  pub height: Option<u32>,
  /// Video pixel format (if video)
  pub pixel_format: Option<AVPixelFormat>,
  /// Audio sample rate (if audio)
  pub sample_rate: Option<u32>,
  /// Audio channels (if audio)
  pub channels: Option<u32>,
  /// Audio sample format (if audio)
  pub sample_format: Option<AVSampleFormat>,
  /// Stream time base (num, den)
  pub time_base: (i32, i32),
  /// Stream duration in time_base units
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
}

impl DemuxerContext {
  /// Open a file for demuxing
  ///
  /// `path` is only ever a file name, never an FFmpeg URL.
  pub fn open_file(path: &str, container: InputContainer) -> Result<Self, CodecError> {
    let file = FileInput::open(path).map_err(|e| CodecError::Container(e.to_string()))?;
    Self::open(file, container)
  }

  /// Open a buffer for demuxing
  pub fn open_buffer(data: Vec<u8>, container: InputContainer) -> Result<Self, CodecError> {
    Self::open(BufferInput::new(data), container)
  }

  fn open(
    input: impl InputStream + 'static,
    container: InputContainer,
  ) -> Result<Self, CodecError> {
    let mut io = CustomIOContext::reader(input).map_err(CodecError::AllocationFailed)?;

    let format = match container.demuxer() {
      Some(name) => {
        let format = unsafe { av_find_input_format(name.as_ptr()) };
        if format.is_null() {
          let name = container.name();
          return Err(CodecError::Container(format!(
            "This FFmpeg build cannot read {name} files"
          )));
        }
        format
      }
      None => ptr::null(),
    };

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
      let error = FFmpegError::from_code(ret);
      return Err(match InputContainer::detect(&io.input_head()) {
        Some(found) if found != container && io.error().is_none() => {
          CodecError::Container(format!(
            "The input is a {} file, not {}",
            found.name(),
            container.name()
          ))
        }
        _ => error.into(),
      });
    }

    let mut demuxer = Self {
      // SAFETY: avformat_open_input leaves the context in place when it succeeds
      ptr: unsafe { NonNull::new_unchecked(ctx) },
      io,
      streams: Vec::new(),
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
    demuxer.parse_streams();
    Ok(demuxer)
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

      let codecpar = unsafe { ffstream_get_codecpar_const(stream) };
      if codecpar.is_null() {
        continue;
      }

      // Get codec type
      let codec_type_raw = unsafe { ffcodecpar_get_codec_type(codecpar) };
      let media_type = match MediaType::from_ffmpeg(codec_type_raw) {
        Some(t) => t,
        None => continue, // Skip unknown stream types
      };

      // Get basic info
      let index = unsafe { ffstream_get_index(stream) };
      let codec_id_raw = unsafe { ffcodecpar_get_codec_id(codecpar) };
      let codec_id = AVCodecID::from_raw(codec_id_raw);

      // Get time base
      let mut time_base_num = 0i32;
      let mut time_base_den = 0i32;
      unsafe {
        ffstream_get_time_base(stream, &mut time_base_num, &mut time_base_den);
      }

      // Get duration
      let duration_raw = unsafe { ffstream_get_duration(stream) };
      let duration = if duration_raw > 0 {
        Some(duration_raw)
      } else {
        None
      };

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
        (
          Some(u32::try_from(w).unwrap_or(0)),
          Some(u32::try_from(h).unwrap_or(0)),
          Some(AVPixelFormat::from_raw(fmt)),
        )
      } else {
        (None, None, None)
      };

      // Audio-specific info
      let (sample_rate, channels, sample_format) = if media_type == MediaType::Audio {
        let sr = unsafe { ffcodecpar_get_sample_rate(codecpar) };
        let ch = unsafe { ffcodecpar_get_channels(codecpar) };
        let fmt = unsafe { ffcodecpar_get_format(codecpar) };
        (
          Some(u32::try_from(sr).unwrap_or(0)),
          Some(u32::try_from(ch).unwrap_or(0)),
          Some(AVSampleFormat::from_raw(fmt)),
        )
      } else {
        (None, None, None)
      };

      let mut frame_rate = (0, 0);
      let mut color = StreamColor::default();
      if media_type == MediaType::Video {
        unsafe {
          ffstream_get_avg_frame_rate(stream, &mut frame_rate.0, &mut frame_rate.1);
          color = StreamColor {
            primaries: ffcodecpar_get_color_primaries(codecpar),
            transfer: ffcodecpar_get_color_trc(codecpar),
            matrix: ffcodecpar_get_color_space(codecpar),
            range: ffcodecpar_get_color_range(codecpar),
          };
        }
      }
      let disposition = unsafe { ffstream_get_disposition(stream) };

      self.streams.push(StreamInfo {
        index,
        media_type,
        codec_id,
        width,
        height,
        pixel_format,
        sample_rate,
        channels,
        sample_format,
        time_base: (time_base_num, time_base_den),
        duration,
        extradata,
        profile: unsafe { ffcodecpar_get_profile(codecpar) },
        level: unsafe { ffcodecpar_get_level(codecpar) },
        frame_rate,
        color,
        attached_picture: disposition & disposition::ATTACHED_PIC != 0,
      });
    }
  }

  /// Get all streams
  pub fn streams(&self) -> &[StreamInfo] {
    &self.streams
  }

  /// Find the best stream of a given type
  pub fn find_best_stream(&self, media_type: MediaType) -> Option<&StreamInfo> {
    let stream_index = unsafe {
      av_find_best_stream(
        self.ptr.as_ptr(),
        media_type.ffmpeg_type(),
        -1,
        -1,
        ptr::null_mut(),
        0,
      )
    };

    if stream_index < 0 {
      return None;
    }

    self.streams.iter().find(|s| s.index == stream_index)
  }

  /// Read the next packet from the container
  ///
  /// Returns `Ok(Some((packet, stream_index)))` if a packet was read,
  /// `Ok(None)` on EOF, or `Err` on error.
  pub fn read_packet(&mut self) -> Result<Option<(super::Packet, i32)>, CodecError> {
    let mut packet = super::Packet::new()?;

    let ret = unsafe { av_read_frame(self.ptr.as_ptr(), packet.as_mut_ptr()) };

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

  /// Seek to a timestamp in the stream
  ///
  /// # Arguments
  /// * `stream_index` - Stream index to seek (-1 for default)
  /// * `timestamp` - Timestamp in stream time base units
  /// * `backward` - If true, seek to keyframe before timestamp
  pub fn seek(
    &mut self,
    stream_index: i32,
    timestamp: i64,
    backward: bool,
  ) -> Result<(), CodecError> {
    let flags = if backward { seek_flag::BACKWARD } else { 0 };

    let ret = unsafe { av_seek_frame(self.ptr.as_ptr(), stream_index, timestamp, flags) };

    match ret {
      0.. => Ok(()),
      // FFmpeg's "no" here, not the errno of the same value
      -1 => Err(CodecError::Container(
        "the stream has no key frame to seek to".into(),
      )),
      _ => Err(FFmpegError::from_code(ret).into()),
    }
  }

  /// Get the container duration in AV_TIME_BASE units (microseconds)
  pub fn duration_us(&self) -> Option<i64> {
    let duration = unsafe { fffmt_get_duration(self.ptr.as_ptr()) };
    if duration > 0 { Some(duration) } else { None }
  }

  /// Get stream info by index
  pub fn get_stream(&self, index: i32) -> Option<&StreamInfo> {
    self.streams.iter().find(|s| s.index == index)
  }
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

  #[test]
  fn test_media_type_conversion() {
    assert_eq!(MediaType::Video.ffmpeg_type(), media_type::VIDEO);
    assert_eq!(MediaType::Audio.ffmpeg_type(), media_type::AUDIO);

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
