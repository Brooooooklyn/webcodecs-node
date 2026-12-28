//! Muxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for muxing operations.

use super::avio_context::{CustomIOContext, restrict_io};
use super::demuxer::StreamColor;
use super::io_buffer::StreamingBuffer;
use super::packet::data_size;
use super::{CodecError, Packet};
use crate::ffi::accessors::{
  ffcodecpar_set_bits_per_raw_sample, ffcodecpar_set_channels, ffcodecpar_set_codec_id,
  ffcodecpar_set_codec_tag, ffcodecpar_set_codec_type, ffcodecpar_set_color_primaries,
  ffcodecpar_set_color_range, ffcodecpar_set_color_space, ffcodecpar_set_color_trc,
  ffcodecpar_set_display_matrix, ffcodecpar_set_extradata, ffcodecpar_set_format,
  ffcodecpar_set_frame_size, ffcodecpar_set_height, ffcodecpar_set_initial_padding,
  ffcodecpar_set_sample_rate, ffcodecpar_set_unnamed_channels, ffcodecpar_set_width,
  fffmt_get_stream, fffmt_set_pb, ffstream_get_codecpar, ffstream_get_index,
  ffstream_get_time_base, ffstream_set_avg_frame_rate, ffstream_set_sample_aspect_ratio,
  ffstream_set_time_base,
};
use crate::ffi::avformat::{
  AVCodecParameters, AVFormatContext, AVStream, av_interleaved_write_frame, av_write_frame,
  av_write_trailer, avformat_alloc_output_context2, avformat_free_context, avformat_new_stream,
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
  /// How the pictures are to be shown
  pub presentation: Presentation,
  /// Codec extradata (avcC, hvcC, av1C, etc.)
  pub extradata: Option<Vec<u8>>,
  /// Four-character code of the MP4 sample entry, instead of FFmpeg's choice
  pub codec_tag: Option<[u8; 4]>,
}

/// How the pictures of a stream are to be shown
#[derive(Debug, Clone, Copy, Default)]
pub struct Presentation {
  pub color: StreamColor,
  /// How to rotate and mirror them, see libavutil/display.h
  pub display_matrix: Option<[i32; 9]>,
  /// Width to height of a pixel, when it is known
  pub pixel_aspect: Option<AVRational>,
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
  /// Samples from the encoder's delay at the start, which are not part of the audio
  pub priming: u32,
  /// Bits of a sample, for the lossless codecs
  pub bits_per_sample: Option<u8>,
  /// Codec extradata
  pub extradata: Option<Vec<u8>>,
}

/// How the container is laid out
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
  /// MP4 with one `moov`, after the media data or (fast start) before it
  Mp4 {
    fast_start: bool,
    /// Whether pictures are shown before zero
    before_zero: bool,
  },
  /// MP4 whose media data comes in fragments. Key frames start them.
  FragmentedMp4 {
    /// Whether they also end after a second. Without that, a file without key frames is one
    /// fragment, which nobody can read before the end.
    timed: bool,
    /// Whether to leave out the index of the fragments at the end
    skip_index: bool,
  },
  /// WebM or Matroska. Live ones are written without seeking back.
  Matroska { live: bool },
}

impl Layout {
  /// The muxer options in FFmpeg's names.
  fn options(self) -> Vec<(&'static CStr, &'static CStr)> {
    match self {
      Self::Mp4 {
        fast_start,
        before_zero,
      } => {
        let mut options = Vec::new();
        if fast_start {
          options.push((c"movflags", c"+faststart"));
        }
        // Signed composition offsets keep the presentation time of reordered pictures without an
        // edit list. A track that starts before zero has one anyway, and FFmpeg's demuxer shows it
        // some pictures too early with them when its decode times start only a little too soon.
        if !before_zero {
          options.push((c"movflags", c"+negative_cts_offsets"));
        }
        options
      }
      Self::FragmentedMp4 { timed, skip_index } => {
        // Not signed composition offsets: FFmpeg's own demuxer reads them
        // wrong in fragments
        let mut options = vec![(
          c"movflags",
          c"frag_keyframe+default_base_moof+delay_moov+frag_discont",
        )];
        if timed {
          options.push((c"frag_duration", c"1000000"));
        }
        if skip_index {
          options.push((c"movflags", c"+skip_trailer"));
        }
        options
      }
      Self::Matroska { live } => {
        // FFmpeg would move all times so that the first packet is not before zero, whatever comes
        // before it later
        let mut options = vec![(c"avoid_negative_ts", c"disabled")];
        if live {
          options.push((c"live", c"1"));
        }
        options
      }
    }
  }
}

/// Muxer context wrapper
///
/// Provides RAII wrapper around AVFormatContext for muxing operations.
///
/// FFmpeg frees parts of a context when a call fails, and later calls trust them. So after the
/// first failure all methods return an error without calling it.
pub struct MuxerContext {
  /// Pointer to AVFormatContext
  ptr: NonNull<AVFormatContext>,
  /// The output. Dropped after the context that writes to it.
  io: CustomIOContext,
  /// How the header was written. `None` before.
  layout: Option<Layout>,
  /// Whether the trailer was written
  finished: bool,
  /// Whether no packet has come since the last flush
  flushed: bool,
  /// Whether a call has failed
  failed: bool,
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
    Ok(Self {
      ptr,
      io,
      layout: None,
      finished: false,
      flushed: false,
      failed: false,
    })
  }

  /// Fails unless streams can be added and the header written.
  fn check_before_header(&self) -> Result<(), CodecError> {
    if self.failed {
      return Err(CodecError::InvalidState("the muxer failed before".into()));
    }
    match self.layout {
      Some(_) => Err(CodecError::InvalidState("the header is written".into())),
      None => Ok(()),
    }
  }

  /// Fails unless the header is written and the trailer is not. Before and after that FFmpeg's muxers
  /// have no memory of their own, which they do not check.
  fn check_writing(&self) -> Result<(), CodecError> {
    if self.failed || (self.layout.is_some() && !self.finished) {
      // What failed, `call()` says.
      return Ok(());
    }
    let message = if self.finished {
      "the trailer is written"
    } else {
      "the header is not written"
    };
    Err(CodecError::InvalidState(message.into()))
  }

  /// Call FFmpeg, unless it failed before. The output only remembers its errors.
  fn call(&mut self, f: impl FnOnce(*mut AVFormatContext) -> c_int) -> Result<(), CodecError> {
    if self.failed {
      let message = "the muxer failed before".to_string();
      return Err(CodecError::InvalidState(message));
    }
    let result = match (check_error(f(self.ptr.as_ptr())), self.io.error()) {
      (Err(error), _) => Err(error.into()),
      (Ok(_), Some(code)) => Err(FFmpegError::from_code(code).into()),
      (Ok(_), None) => Ok(()),
    };
    self.failed = result.is_err();
    result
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
      set_presentation(stream, codecpar, &config.presentation)?;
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
      match config.codec_id {
        // The codec has an order of its own. FFmpeg's default for 3 and 4 channels is another, which
        // it would write into Matroska files.
        AVCodecID::Flac => ffcodecpar_set_unnamed_channels(codecpar, config.channels as c_int),
        _ => ffcodecpar_set_channels(codecpar, config.channels as c_int),
      }
      ffcodecpar_set_format(codecpar, config.sample_format as c_int);
      if let Some(frame_size) = config.frame_size {
        ffcodecpar_set_frame_size(codecpar, frame_size as c_int);
      }
      ffcodecpar_set_initial_padding(codecpar, config.priming as c_int);
      if let Some(bits) = config.bits_per_sample {
        ffcodecpar_set_bits_per_raw_sample(codecpar, bits.into());
      }
      ffstream_set_time_base(stream, 1, config.sample_rate as c_int);
      Ok(ffstream_get_index(stream))
    }
  }

  fn new_stream(
    &mut self,
    extradata: Option<&[u8]>,
  ) -> Result<(*mut AVStream, *mut AVCodecParameters), CodecError> {
    self.check_before_header()?;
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
    if self.failed {
      return Err(CodecError::InvalidState("the muxer failed before".into()));
    }
    let stream = self.stream(stream_index)?;
    set_extradata(unsafe { ffstream_get_codecpar(stream) }, data)
  }

  /// The same for how the pictures of a video stream are to be shown.
  pub fn set_presentation(
    &mut self,
    stream_index: i32,
    presentation: &Presentation,
  ) -> Result<(), CodecError> {
    if self.failed {
      return Err(CodecError::InvalidState("the muxer failed before".into()));
    }
    let stream = self.stream(stream_index)?;
    // SAFETY: the stream belongs to `self`
    unsafe { set_presentation(stream, ffstream_get_codecpar(stream), presentation) }
  }

  fn stream(&self, stream_index: i32) -> Result<*mut AVStream, CodecError> {
    let index = u32::try_from(stream_index).unwrap_or(u32::MAX);
    let stream = unsafe { fffmt_get_stream(self.ptr.as_ptr(), index) };
    if stream.is_null() {
      return Err(CodecError::InvalidState("No such stream".to_string()));
    }
    Ok(stream)
  }

  /// Write the container header
  ///
  /// Must be called after adding streams and before writing packets.
  ///
  /// `starts` has the earliest decode timestamp of each stream, zero or less, in units of the
  /// stream. Fragments cannot hold negative ones, so their header says how far they are shifted.
  pub fn write_header(&mut self, layout: Layout, starts: &[i64]) -> Result<(), CodecError> {
    self.check_before_header()?;
    for (name, value) in layout.options() {
      self.set_option(name, value)?;
    }
    self.call(|context| unsafe { avformat_write_header(context, ptr::null_mut()) })?;
    self.layout = Some(layout);
    if let Layout::FragmentedMp4 { .. } = layout {
      for (index, &start) in (0..).zip(starts) {
        self.set_fragments_start(index, start)?;
      }
      // Now it has what it needs for the header
      self.write_unqueued(None)?;
    }
    Ok(())
  }

  /// Tell the MP4 muxer at which decode timestamp a stream starts. It would take that of the first
  /// packet, and say in the header how much later than zero that is. Players of live streams
  /// overlook this. From an earlier start it counts the time in the fragments instead, and a track
  /// that starts after the header is written gets the right time too.
  fn set_fragments_start(&mut self, stream_index: i32, start: i64) -> Result<(), CodecError> {
    // The start comes with an empty packet. The second one only makes FFmpeg accept a first real
    // packet with the same timestamp, which it does when the last one was zero.
    for dts in [start, 0] {
      let mut packet = Packet::new()?;
      packet.set_stream_index(stream_index);
      packet.set_pts(0);
      packet.set_dts(dts);
      self.write_unqueued(Some(&mut packet))?;
    }
    Ok(())
  }

  /// A fragment starts where the last one ended, going by the duration of its last packet. That
  /// may be wrong, so ask for the packet's own time. FFmpeg forgets this each time.
  fn keep_fragment_time(&mut self, packet: &Packet) -> Result<(), CodecError> {
    let own_time = c"+frag_discont";
    if std::mem::take(&mut self.flushed) {
      // It compares the first packet with that end before it looks at the option, so let it see
      // the option with an empty one
      let mut empty = Packet::new()?;
      empty.set_stream_index(packet.stream_index());
      empty.set_pts(packet.dts() - 1);
      empty.set_dts(packet.dts() - 1);
      self.set_option(c"movflags", own_time)?;
      self.write_unqueued(Some(&mut empty))?;
    }
    self.set_option(c"movflags", own_time)
  }

  fn set_option(&mut self, name: &CStr, value: &CStr) -> Result<(), CodecError> {
    self.call(|context| unsafe {
      let (name, value) = (name.as_ptr(), value.as_ptr());
      av_opt_set(context.cast(), name, value, opt_flag::SEARCH_CHILDREN)
    })
  }

  /// The time base of a stream, which is final once the header is written.
  pub fn time_base(&self, stream_index: i32) -> Option<AVRational> {
    let stream = self.stream(stream_index).ok()?;
    let mut time_base = AVRational::new(0, 1);
    unsafe { ffstream_get_time_base(stream, &mut time_base.num, &mut time_base.den) };
    Some(time_base)
  }

  /// Write a packet to the muxer
  ///
  /// The packet's stream_index must match a stream added to this muxer, and
  /// the header must be written. In a fragmented MP4 file, the first one after
  /// a flush has to come at least two units after the last one of its stream.
  pub fn write_packet(&mut self, packet: &mut Packet) -> Result<(), CodecError> {
    self.check_writing()?;
    if let Some(Layout::FragmentedMp4 { .. }) = self.layout {
      self.keep_fragment_time(packet)?;
    }
    self.call(|context| unsafe { av_interleaved_write_frame(context, packet.as_mut_ptr()) })
  }

  /// Write the packets that wait for those of the other streams
  pub fn write_queued(&mut self) -> Result<(), CodecError> {
    self.check_writing()?;
    self.call(|context| unsafe { av_interleaved_write_frame(context, ptr::null_mut()) })
  }

  /// Write a packet past the queue, or without one end the fragment or cluster.
  fn write_unqueued(&mut self, packet: Option<&mut Packet>) -> Result<(), CodecError> {
    self.check_writing()?;
    let packet = packet.map_or(ptr::null_mut(), Packet::as_mut_ptr);
    self.call(|context| unsafe { av_write_frame(context, packet) })
  }

  /// Write all packets, and end the fragment or cluster that they are in, so that they can be
  /// read. `last_audio` is the stream and the decode timestamp of the last audio packet.
  pub fn flush(&mut self, last_audio: Option<(i32, i64)>) -> Result<(), CodecError> {
    self.write_queued()?;
    if let (Some(Layout::Matroska { .. }), Some((stream_index, dts))) = (self.layout, last_audio) {
      // FFmpeg keeps an audio packet until the next one, which may be empty
      let mut packet = Packet::new()?;
      packet.set_stream_index(stream_index);
      packet.set_pts(dts);
      packet.set_dts(dts);
      self.write_unqueued(Some(&mut packet))?;
    }
    self.flushed = true;
    self.write_unqueued(None)
  }

  /// Write the trailer. Must be called once, after the header and all packets.
  pub fn write_trailer(&mut self) -> Result<(), CodecError> {
    self.check_writing()?;
    self.finished = true;
    self.call(|context| unsafe { av_write_trailer(context) })?;
    self.io.flush();
    self.call(|_| 0)
  }

  /// How many bytes [`Self::take_buffer`] has. 0 when the output is streamed.
  pub fn buffer_len(&mut self) -> usize {
    self.io.memory_len()
  }

  /// Take the written bytes, in blocks. `None` when the output is streamed.
  pub fn take_buffer(&mut self) -> Option<Vec<Vec<u8>>> {
    self.io.take_memory()
  }

  /// The queue to read from. `None` unless the output is streamed.
  pub fn streaming_buffer(&mut self) -> Option<StreamingBuffer> {
    self.io.streaming_buffer()
  }
}

fn set_extradata(codecpar: *mut AVCodecParameters, data: &[u8]) -> Result<(), CodecError> {
  let size = data_size(data.len())?;
  check_error(unsafe { ffcodecpar_set_extradata(codecpar, data.as_ptr(), size) })?;
  Ok(())
}

/// # Safety
/// `codecpar` must be that of `stream`, which must be valid.
unsafe fn set_presentation(
  stream: *mut AVStream,
  codecpar: *mut AVCodecParameters,
  presentation: &Presentation,
) -> Result<(), CodecError> {
  let Presentation {
    color,
    display_matrix,
    pixel_aspect,
  } = presentation;
  unsafe {
    ffcodecpar_set_color_primaries(codecpar, color.primaries);
    ffcodecpar_set_color_trc(codecpar, color.transfer);
    ffcodecpar_set_color_space(codecpar, color.matrix);
    ffcodecpar_set_color_range(codecpar, color.range);
    if let Some(matrix) = display_matrix {
      check_error(ffcodecpar_set_display_matrix(codecpar, matrix))?;
    }
    if let Some(pixel) = pixel_aspect {
      ffstream_set_sample_aspect_ratio(stream, pixel.num, pixel.den);
    }
  }
  Ok(())
}

impl Drop for MuxerContext {
  fn drop(&mut self) {
    // Frees what the muxer still holds too; `io` is our own
    unsafe { avformat_free_context(self.ptr.as_ptr()) };
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::decode_order::from_microseconds;

  fn mp4(fast_start: bool, before_zero: bool) -> Layout {
    Layout::Mp4 {
      fast_start,
      before_zero,
    }
  }

  #[test]
  fn every_layout_has_options_that_ffmpeg_knows() {
    let mp4 = [
      mp4(false, false),
      mp4(true, false),
      mp4(false, true),
      mp4(true, true),
      Layout::FragmentedMp4 {
        timed: true,
        skip_index: true,
      },
      Layout::FragmentedMp4 {
        timed: false,
        skip_index: false,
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
          priming: 312,
          bits_per_sample: None,
          extradata: Some(b"OpusHead\x01\x02\0\0\x80\xBB\0\0\0\0\0".to_vec()),
        })
        .unwrap();
      let time_base = match format {
        ContainerFormat::Mp4 => AVRational::new(1, 48_000),
        ContainerFormat::WebM | ContainerFormat::Mkv => AVRational::new(1, 1_000),
      };
      let start = from_microseconds(-6_500, time_base);
      muxer
        .write_header(layout, &[start])
        .unwrap_or_else(|e| panic!("{format:?} {layout:?}: {e}"));
      assert_eq!(muxer.time_base(index), Some(time_base));
      let mut packet = Packet::new().unwrap();
      packet.copy_data_from(&[0xFC, 0xFF, 0xFE]).unwrap();
      packet.set_stream_index(index);
      packet.set_pts(start);
      packet.set_dts(start);
      packet.set_duration(960);
      muxer.write_packet(&mut packet).unwrap();
      muxer.flush(Some((index, start))).unwrap();
      muxer.write_trailer().unwrap();
      assert!(!muxer.take_buffer().unwrap().is_empty());
    }
  }

  /// FFmpeg's muxers crash when these come out of order.
  #[test]
  fn nothing_is_written_before_the_header_or_after_the_trailer() {
    let layouts = [
      (ContainerFormat::Mp4, mp4(false, false)),
      (ContainerFormat::Mkv, Layout::Matroska { live: false }),
    ];
    for (format, layout) in layouts {
      let mut muxer = MuxerContext::new(format, MuxerOutput::Buffer).unwrap();
      let stream = AudioStreamConfig {
        codec_id: AVCodecID::Mp3,
        sample_rate: 48_000,
        channels: 2,
        sample_format: AVSampleFormat::Fltp,
        frame_size: Some(1152),
        priming: 0,
        bits_per_sample: None,
        extradata: None,
      };
      let index = muxer.add_audio_stream(&stream).unwrap();
      let refuses = |muxer: &mut MuxerContext| {
        let mut packet = Packet::new().unwrap();
        packet.copy_data_from(&[1, 2, 3]).unwrap();
        packet.set_stream_index(index);
        packet.set_pts(0);
        packet.set_dts(0);
        muxer.write_packet(&mut packet).is_err()
          && muxer.write_queued().is_err()
          && muxer.flush(Some((index, 0))).is_err()
          && muxer.write_trailer().is_err()
      };
      assert!(refuses(&mut muxer));
      muxer.write_header(layout, &[0]).unwrap();
      assert!(muxer.write_header(layout, &[0]).is_err());
      assert!(muxer.add_audio_stream(&stream).is_err());
      muxer.write_trailer().unwrap();
      assert!(refuses(&mut muxer));
      assert!(!muxer.take_buffer().unwrap().is_empty());
    }
  }

  #[test]
  fn a_wrong_option_is_an_error() {
    // Matroska has no movflags
    let mut muxer = MuxerContext::new(ContainerFormat::Mkv, MuxerOutput::Buffer).unwrap();
    assert!(muxer.write_header(mp4(true, false), &[]).is_err());
  }

  #[test]
  fn nothing_calls_ffmpeg_after_a_failure() {
    // FFmpeg frees its state when it cannot write the header, and crashes in the next call
    let mut muxer = MuxerContext::new(ContainerFormat::Mkv, MuxerOutput::Buffer).unwrap();
    let index = muxer
      .add_audio_stream(&AudioStreamConfig {
        codec_id: AVCodecID::Vorbis,
        sample_rate: 48_000,
        channels: 2,
        sample_format: AVSampleFormat::Fltp,
        frame_size: None,
        priming: 0,
        bits_per_sample: None,
        extradata: Some(vec![1, 2, 3]),
      })
      .unwrap();
    let layout = Layout::Matroska { live: false };
    let first = muxer.write_header(layout, &[0]).unwrap_err().to_string();
    assert!(first.contains("FFmpeg error"), "{first}");
    let mut packet = Packet::new().unwrap();
    packet.copy_data_from(&[1]).unwrap();
    packet.set_stream_index(index);
    let later = [
      muxer.write_header(layout, &[0]),
      muxer.set_extradata(index, &[1]),
      muxer.set_presentation(index, &Presentation::default()),
      muxer.write_packet(&mut packet),
      muxer.write_queued(),
      muxer.flush(None),
      muxer.write_trailer(),
    ];
    for result in later {
      let error = result.unwrap_err().to_string();
      assert!(error.contains("failed before"), "{error}");
    }
  }

  #[test]
  fn a_muxer_that_is_dropped_early_frees_everything() {
    for output in [MuxerOutput::Buffer, MuxerOutput::Streaming(16)] {
      drop(MuxerContext::new(ContainerFormat::Mp4, output).unwrap());
    }
  }
}
