//! Muxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for muxing operations.

use super::avio_context::{CustomIOContext, restrict_io};
use super::demuxer::StreamColor;
use super::io_buffer::StreamingBuffer;
use super::{CodecError, Packet};
use crate::ffi::accessors::{
  ffcodecpar_set_channels, ffcodecpar_set_codec_id, ffcodecpar_set_codec_tag,
  ffcodecpar_set_codec_type, ffcodecpar_set_color_primaries, ffcodecpar_set_color_range,
  ffcodecpar_set_color_space, ffcodecpar_set_color_trc, ffcodecpar_set_extradata,
  ffcodecpar_set_format, ffcodecpar_set_frame_size, ffcodecpar_set_height,
  ffcodecpar_set_sample_rate, ffcodecpar_set_width, fffmt_get_stream, fffmt_set_pb,
  ffstream_get_codecpar, ffstream_get_index, ffstream_get_time_base, ffstream_set_avg_frame_rate,
  ffstream_set_time_base,
};
use crate::ffi::avformat::{
  AVCodecParameters, AVFormatContext, AVStream, av_interleaved_write_frame, av_write_trailer,
  avformat_alloc_output_context2, avformat_free_context, avformat_new_stream,
  avformat_write_header, media_type,
};
use crate::ffi::avutil::{av_opt_set, opt_flag};
use crate::ffi::{AVCodecID, AVPixelFormat, AVRational, AVSampleFormat, FFmpegError, check_error};
use std::ffi::CStr;
use std::os::raw::c_int;
use std::ptr::{self, NonNull};

/// Container format for muxing
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
  /// MP4 container (MPEG-4 Part 14)
  Mp4,
  /// WebM container (Matroska subset for web)
  WebM,
  /// Matroska container
  Mkv,
}

impl ContainerFormat {
  /// Get FFmpeg format short name
  fn short_name(self) -> &'static CStr {
    match self {
      ContainerFormat::Mp4 => c"mp4",
      ContainerFormat::WebM => c"webm",
      ContainerFormat::Mkv => c"matroska",
    }
  }

  /// The name for people
  pub fn name(self) -> &'static str {
    match self {
      ContainerFormat::Mp4 => "MP4",
      ContainerFormat::WebM => "WebM",
      ContainerFormat::Mkv => "Matroska",
    }
  }

  /// Whether two packets of a stream may have the same decode timestamp
  pub fn allows_equal_timestamps(self) -> bool {
    self != ContainerFormat::Mp4
  }
}

/// Output destination for muxer
pub enum MuxerOutput {
  /// Write to memory buffer
  Buffer,
  /// Write to a queue; each read returns at most this many bytes
  Streaming(usize),
}

/// Video stream configuration
#[derive(Debug, Clone)]
pub struct VideoStreamConfig {
  /// Codec ID (H.264, H.265, VP8, VP9, AV1)
  pub codec_id: AVCodecID,
  /// Video width in pixels
  pub width: u32,
  /// Video height in pixels
  pub height: u32,
  /// Pixel format
  pub pixel_format: AVPixelFormat,
  /// Wanted time base for timestamps; the container may choose another
  pub time_base: AVRational,
  /// Frame rate, for containers that store it
  pub frame_rate: Option<AVRational>,
  /// Colour description, for containers that store it
  pub color: StreamColor,
  /// Codec extradata (avcC, hvcC, av1C, etc.)
  pub extradata: Option<Vec<u8>>,
  /// Four-character code of the MP4 sample entry, instead of FFmpeg's choice
  pub codec_tag: Option<[u8; 4]>,
}

/// Audio stream configuration
#[derive(Debug, Clone)]
pub struct AudioStreamConfig {
  /// Codec ID (AAC, Opus, etc.)
  pub codec_id: AVCodecID,
  /// Sample rate in Hz
  pub sample_rate: u32,
  /// Number of channels
  pub channels: u32,
  /// Sample format
  pub sample_format: AVSampleFormat,
  /// Frame size (samples per frame, for codecs like AAC)
  pub frame_size: Option<u32>,
  /// Codec extradata
  pub extradata: Option<Vec<u8>>,
}

/// How the container is laid out
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
  /// MP4 with one `moov`, after the media data or (fast start) before it
  Mp4 { fast_start: bool },
  /// MP4 whose media data comes in fragments
  FragmentedMp4 {
    /// Whether the first timestamps need an edit list: pictures are reordered,
    /// or the track starts before zero. FFmpeg only knows its values once the
    /// first fragment is there, so the `moov` is written then.
    edit_list: bool,
    /// Whether there is a video track, whose key frames start the fragments
    has_video: bool,
  },
  /// WebM or Matroska. Live ones are written without seeking back.
  Matroska { live: bool },
}

impl Layout {
  /// The muxer options in FFmpeg's names.
  fn options(self) -> Vec<(&'static CStr, &'static CStr)> {
    match self {
      // Signed composition offsets keep the presentation time of reordered
      // pictures without a shift of the whole track
      Self::Mp4 { fast_start: false } => vec![(c"movflags", c"negative_cts_offsets")],
      Self::Mp4 { fast_start: true } => vec![(c"movflags", c"faststart+negative_cts_offsets")],
      Self::FragmentedMp4 {
        edit_list,
        has_video,
      } => {
        let movflags = if edit_list {
          // Not signed composition offsets: FFmpeg's own demuxer reads them
          // wrong in fragments
          c"frag_keyframe+default_base_moof+delay_moov"
        } else {
          // frag_discont: fragments keep the time the track starts at
          c"frag_keyframe+default_base_moof+empty_moov+frag_discont+negative_cts_offsets"
        };
        let mut options = vec![(c"movflags", movflags)];
        if !has_video {
          // Without video key frames nothing else would end a fragment
          options.push((c"frag_duration", c"1000000"));
        }
        options
      }
      Self::Matroska { live: false } => vec![],
      Self::Matroska { live: true } => vec![(c"live", c"1")],
    }
  }
}

/// Muxer context wrapper
///
/// Provides RAII wrapper around AVFormatContext for muxing operations.
pub struct MuxerContext {
  /// Pointer to AVFormatContext
  ptr: NonNull<AVFormatContext>,
  /// The output. Dropped after the context that writes to it.
  io: CustomIOContext,
}

impl MuxerContext {
  /// Create a new muxer context
  pub fn new(format: ContainerFormat, output: MuxerOutput) -> Result<Self, CodecError> {
    let io = match output {
      MuxerOutput::Buffer => CustomIOContext::memory_writer(),
      MuxerOutput::Streaming(chunk_size) => CustomIOContext::streaming_writer(chunk_size),
    }
    .map_err(CodecError::AllocationFailed)?;

    let mut ptr: *mut AVFormatContext = ptr::null_mut();
    let name = format.short_name().as_ptr();
    check_error(unsafe {
      avformat_alloc_output_context2(&mut ptr, ptr::null(), name, ptr::null())
    })?;
    let ptr = NonNull::new(ptr).ok_or(CodecError::AllocationFailed("AVFormatContext"))?;
    unsafe {
      fffmt_set_pb(ptr.as_ptr(), io.as_ptr());
      restrict_io(ptr.as_ptr());
    }
    Ok(Self { ptr, io })
  }

  /// Add a video stream and return its index. Must be called before `write_header`.
  pub fn add_video_stream(&mut self, config: &VideoStreamConfig) -> Result<i32, CodecError> {
    let (stream, codecpar) = self.new_stream(config.extradata.as_deref())?;
    // SAFETY: both pointers were just checked, and belong to `self`
    unsafe {
      ffcodecpar_set_codec_type(codecpar, media_type::VIDEO);
      ffcodecpar_set_codec_id(codecpar, config.codec_id as c_int);
      ffcodecpar_set_width(codecpar, config.width as c_int);
      ffcodecpar_set_height(codecpar, config.height as c_int);
      ffcodecpar_set_format(codecpar, config.pixel_format as c_int);
      ffcodecpar_set_color_primaries(codecpar, config.color.primaries);
      ffcodecpar_set_color_trc(codecpar, config.color.transfer);
      ffcodecpar_set_color_space(codecpar, config.color.matrix);
      ffcodecpar_set_color_range(codecpar, config.color.range);
      if let Some(tag) = config.codec_tag {
        ffcodecpar_set_codec_tag(codecpar, u32::from_le_bytes(tag));
      }
      if let Some(rate) = config.frame_rate {
        ffstream_set_avg_frame_rate(stream, rate.num, rate.den);
      }
      ffstream_set_time_base(stream, config.time_base.num, config.time_base.den);
      Ok(ffstream_get_index(stream))
    }
  }

  /// Add an audio stream and return its index. Must be called before `write_header`.
  pub fn add_audio_stream(&mut self, config: &AudioStreamConfig) -> Result<i32, CodecError> {
    let (stream, codecpar) = self.new_stream(config.extradata.as_deref())?;
    // SAFETY: both pointers were just checked, and belong to `self`
    unsafe {
      ffcodecpar_set_codec_type(codecpar, media_type::AUDIO);
      ffcodecpar_set_codec_id(codecpar, config.codec_id as c_int);
      ffcodecpar_set_sample_rate(codecpar, config.sample_rate as c_int);
      ffcodecpar_set_channels(codecpar, config.channels as c_int);
      ffcodecpar_set_format(codecpar, config.sample_format as c_int);
      if let Some(frame_size) = config.frame_size {
        ffcodecpar_set_frame_size(codecpar, frame_size as c_int);
      }
      ffstream_set_time_base(stream, 1, config.sample_rate as c_int);
      Ok(ffstream_get_index(stream))
    }
  }

  fn new_stream(
    &mut self,
    extradata: Option<&[u8]>,
  ) -> Result<(*mut AVStream, *mut AVCodecParameters), CodecError> {
    let stream = unsafe { avformat_new_stream(self.ptr.as_ptr(), ptr::null()) };
    if stream.is_null() {
      return Err(CodecError::AllocationFailed("AVStream"));
    }
    let codecpar = unsafe { ffstream_get_codecpar(stream) };
    if codecpar.is_null() {
      return Err(CodecError::AllocationFailed("AVCodecParameters"));
    }
    if let Some(data) = extradata {
      set_extradata(codecpar, data)?;
    }
    Ok((stream, codecpar))
  }

  /// Give a stream the extradata that was not known when its header was
  /// written. Only an MP4 file that is not fragmented takes it that late, and
  /// only before the first packet of the stream.
  pub fn set_extradata(&mut self, stream_index: i32, data: &[u8]) -> Result<(), CodecError> {
    let stream = self
      .stream(stream_index)
      .ok_or_else(|| CodecError::InvalidState("No such stream".to_string()))?;
    set_extradata(unsafe { ffstream_get_codecpar(stream) }, data)
  }

  fn stream(&self, stream_index: i32) -> Option<*mut AVStream> {
    let index = u32::try_from(stream_index).ok()?;
    let stream = unsafe { fffmt_get_stream(self.ptr.as_ptr(), index) };
    (!stream.is_null()).then_some(stream)
  }

  /// Write the container header
  ///
  /// Must be called after adding streams and before writing packets.
  pub fn write_header(&mut self, layout: Layout) -> Result<(), CodecError> {
    for (name, value) in layout.options() {
      check_error(unsafe {
        av_opt_set(
          self.ptr.as_ptr().cast(),
          name.as_ptr(),
          value.as_ptr(),
          opt_flag::SEARCH_CHILDREN,
        )
      })?;
    }
    check_error(unsafe { avformat_write_header(self.ptr.as_ptr(), ptr::null_mut()) })?;
    self.check_output()
  }

  /// The time base of a stream, which is final once the header is written.
  pub fn time_base(&self, stream_index: i32) -> Option<AVRational> {
    let stream = self.stream(stream_index)?;
    let mut time_base = AVRational::new(0, 1);
    unsafe { ffstream_get_time_base(stream, &mut time_base.num, &mut time_base.den) };
    Some(time_base)
  }

  /// Write a packet to the muxer
  ///
  /// The packet's stream_index must match a stream added to this muxer, and
  /// the header must be written.
  pub fn write_packet(&mut self, packet: &mut Packet) -> Result<(), CodecError> {
    check_error(unsafe { av_interleaved_write_frame(self.ptr.as_ptr(), packet.as_mut_ptr()) })?;
    self.check_output()
  }

  /// Write the packets that wait for those of the other streams
  pub fn flush(&mut self) -> Result<(), CodecError> {
    check_error(unsafe { av_interleaved_write_frame(self.ptr.as_ptr(), ptr::null_mut()) })?;
    self.check_output()
  }

  /// Write the trailer. Must be called once, after the header and all packets.
  pub fn write_trailer(&mut self) -> Result<(), CodecError> {
    check_error(unsafe { av_write_trailer(self.ptr.as_ptr()) })?;
    self.io.flush();
    self.check_output()
  }

  /// An error of the output, which FFmpeg only remembers.
  fn check_output(&self) -> Result<(), CodecError> {
    match self.io.error() {
      Some(code) => Err(FFmpegError::from_code(code).into()),
      None => Ok(()),
    }
  }

  /// Take the written bytes. `None` when the output is streamed.
  pub fn take_buffer(&mut self) -> Option<Vec<u8>> {
    self.io.take_memory()
  }

  /// The queue to read from. `None` unless the output is streamed.
  pub fn streaming_buffer(&mut self) -> Option<StreamingBuffer> {
    self.io.streaming_buffer()
  }
}

fn set_extradata(codecpar: *mut AVCodecParameters, data: &[u8]) -> Result<(), CodecError> {
  let size = c_int::try_from(data.len())
    .map_err(|_| CodecError::InvalidConfig("The description is too large".to_string()))?;
  check_error(unsafe { ffcodecpar_set_extradata(codecpar, data.as_ptr(), size) })?;
  Ok(())
}

impl Drop for MuxerContext {
  fn drop(&mut self) {
    // Frees what the muxer still holds too; `io` is our own
    unsafe { avformat_free_context(self.ptr.as_ptr()) };
  }
}

// SAFETY: MuxerContext owns all its resources and can be safely sent between threads
unsafe impl Send for MuxerContext {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn every_layout_has_options_that_ffmpeg_knows() {
    let mp4 = [
      Layout::Mp4 { fast_start: false },
      Layout::Mp4 { fast_start: true },
      Layout::FragmentedMp4 {
        edit_list: true,
        has_video: true,
      },
      Layout::FragmentedMp4 {
        edit_list: false,
        has_video: false,
      },
    ];
    let matroska = [false, true].map(|live| Layout::Matroska { live });
    let layouts = mp4.map(|l| (ContainerFormat::Mp4, l)).into_iter().chain(
      [ContainerFormat::WebM, ContainerFormat::Mkv]
        .into_iter()
        .flat_map(|format| matroska.map(|l| (format, l))),
    );
    for (format, layout) in layouts {
      let mut muxer = MuxerContext::new(format, MuxerOutput::Buffer).unwrap();
      let index = muxer
        .add_audio_stream(&AudioStreamConfig {
          codec_id: AVCodecID::Opus,
          sample_rate: 48_000,
          channels: 2,
          sample_format: AVSampleFormat::Fltp,
          frame_size: Some(960),
          extradata: Some(b"OpusHead\x01\x02\0\0\x80\xBB\0\0\0\0\0".to_vec()),
        })
        .unwrap();
      muxer
        .write_header(layout)
        .unwrap_or_else(|e| panic!("{format:?} {layout:?}: {e}"));
      let mut packet = Packet::new().unwrap();
      packet.copy_data_from(&[0xFC, 0xFF, 0xFE]).unwrap();
      packet.set_stream_index(index);
      packet.set_pts(0);
      packet.set_dts(0);
      packet.set_duration(960);
      muxer.write_packet(&mut packet).unwrap();
      muxer.write_trailer().unwrap();
      assert!(!muxer.take_buffer().unwrap().is_empty());
    }
  }

  #[test]
  fn a_wrong_option_is_an_error() {
    // Matroska has no movflags
    let mut muxer = MuxerContext::new(ContainerFormat::Mkv, MuxerOutput::Buffer).unwrap();
    assert!(
      muxer
        .write_header(Layout::Mp4 { fast_start: true })
        .is_err()
    );
  }

  #[test]
  fn a_muxer_that_is_dropped_early_frees_everything() {
    for output in [MuxerOutput::Buffer, MuxerOutput::Streaming(16)] {
      drop(MuxerContext::new(ContainerFormat::Mp4, output).unwrap());
    }
  }
}
