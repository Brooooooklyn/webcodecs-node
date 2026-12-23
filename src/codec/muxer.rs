//! Muxer context wrapper for FFmpeg libavformat
//!
//! Provides RAII wrapper around AVFormatContext for muxing operations.

use super::CodecError;
use super::avio_context::{CustomIOContext, restrict_io};
use super::io_buffer::StreamingBuffer;
use crate::ffi::accessors::{
  ffcodecpar_set_bit_rate, ffcodecpar_set_channels, ffcodecpar_set_codec_id,
  ffcodecpar_set_codec_tag, ffcodecpar_set_codec_type, ffcodecpar_set_extradata,
  ffcodecpar_set_format, ffcodecpar_set_frame_size, ffcodecpar_set_height,
  ffcodecpar_set_sample_rate, ffcodecpar_set_width, fffmt_get_oformat_flags, fffmt_get_stream,
  fffmt_set_pb, ffstream_get_codecpar, ffstream_get_index, ffstream_get_time_base,
  ffstream_set_time_base,
};
use crate::ffi::avformat::{
  AVFormatContext, av_interleaved_write_frame, av_write_trailer, avfmt_flag,
  avformat_alloc_output_context2, avformat_free_context, avformat_new_stream,
  avformat_write_header, media_type,
};
use crate::ffi::{AVCodecID, AVPixelFormat, AVRational, AVSampleFormat};
use std::ffi::CString;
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
  pub fn short_name(&self) -> &'static str {
    match self {
      ContainerFormat::Mp4 => "mp4",
      ContainerFormat::WebM => "webm",
      ContainerFormat::Mkv => "matroska",
    }
  }

  /// Get file extension
  pub fn extension(&self) -> &'static str {
    match self {
      ContainerFormat::Mp4 => "mp4",
      ContainerFormat::WebM => "webm",
      ContainerFormat::Mkv => "mkv",
    }
  }
}

/// Output destination for muxer
pub enum MuxerOutput {
  /// Write to memory buffer
  Buffer,
  /// Write to streaming buffer with specified capacity
  Streaming(usize),
}

/// HEVC sample-entry override for MP4 muxing
///
/// Selects the fourcc written into the MP4 sample description for an HEVC
/// track. The default, `Auto`, picks 'hvc1' when the hvcC record is
/// well-formed, single-layer, and complete; `Hev1` keeps 'hev1' so streams
/// that legally carry in-band parameter-set additions remux without
/// rejection; `Hvc1` forces 'hvc1' and requires a qualifying description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HevcSampleEntry {
  #[default]
  Auto,
  Hev1,
  Hvc1,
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
  /// Time base for timestamps (typically 1/1000000 for microseconds)
  pub time_base: AVRational,
  /// Bitrate in bits per second (optional)
  pub bitrate: Option<u64>,
  /// Codec extradata (avcC, hvcC, av1C, etc.)
  pub extradata: Option<Vec<u8>>,
  /// HEVC sample-entry override (MP4 only; ignored for other codecs)
  pub hevc_sample_entry: HevcSampleEntry,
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
  /// Time base for timestamps (typically 1/sample_rate)
  pub time_base: AVRational,
  /// Bitrate in bits per second (optional)
  pub bitrate: Option<u64>,
  /// Frame size (samples per frame, for codecs like AAC)
  pub frame_size: Option<u32>,
  /// Codec extradata
  pub extradata: Option<Vec<u8>>,
}

/// Muxer options
#[derive(Debug, Clone, Default)]
pub struct MuxerOptions {
  /// Move moov atom to beginning for MP4 (faststart)
  pub fast_start: bool,
  /// Use fragmented MP4 for streaming
  pub fragmented: bool,
  /// Enable live streaming mode for WebM/MKV
  /// When enabled, clusters are output as soon as complete (cluster-at-a-time)
  pub live: bool,
}

/// HEVC 'hvc1' selection context
///
/// Captured when the MP4 muxer selects the 'hvc1' sample entry: the NAL
/// length-prefix size and parameter-set payloads parsed from the hvcC, plus
/// the raw hvcC bytes so mid-stream description changes can be detected.
#[derive(Debug, Clone)]
pub struct Hvc1Context {
  /// NAL length-prefix size from the hvcC record (1-4 bytes)
  pub nal_len_size: usize,
  /// VPS/SPS/PPS payloads from the hvcC
  pub parameter_sets: Vec<Vec<u8>>,
  /// Raw hvcC bytes from the track configuration
  pub extradata: Vec<u8>,
}

/// Muxer context wrapper
///
/// Provides RAII wrapper around AVFormatContext for muxing operations.
pub struct MuxerContext {
  /// Pointer to AVFormatContext
  ptr: NonNull<AVFormatContext>,
  /// Custom I/O context (for buffer/streaming output)
  io_ctx: Option<CustomIOContext>,
  /// Video stream index
  video_stream_index: Option<i32>,
  /// Audio stream index
  audio_stream_index: Option<i32>,
  /// Whether header has been written
  header_written: bool,
  /// Whether trailer has been written (finalized)
  finalized: bool,
  /// Container format
  format: ContainerFormat,
  /// HEVC 'hvc1' selection context (None when the tag was left as FFmpeg's
  /// default 'hev1')
  hvc1: Option<Hvc1Context>,
}

impl MuxerContext {
  /// Create a new muxer context
  ///
  /// # Arguments
  /// * `format` - Container format (MP4, WebM, MKV)
  /// * `output` - Output destination (Buffer or Streaming)
  pub fn new(format: ContainerFormat, output: MuxerOutput) -> Result<Self, CodecError> {
    let format_name = CString::new(format.short_name()).unwrap();

    // Allocate output format context
    let mut ctx_ptr: *mut AVFormatContext = ptr::null_mut();
    let ret = unsafe {
      avformat_alloc_output_context2(&mut ctx_ptr, ptr::null(), format_name.as_ptr(), ptr::null())
    };

    if ret < 0 || ctx_ptr.is_null() {
      return Err(CodecError::AllocationFailed("AVFormatContext"));
    }

    // Create custom I/O context based on output mode
    // Must be done before wrapping ctx_ptr in NonNull to ensure proper cleanup on failure
    let io_ctx = match output {
      MuxerOutput::Buffer => match CustomIOContext::memory_writer() {
        Ok(ctx) => Some(ctx),
        Err(e) => {
          // Free the format context before returning error
          unsafe { avformat_free_context(ctx_ptr) };
          return Err(CodecError::AllocationFailed(e));
        }
      },
      MuxerOutput::Streaming(capacity) => match CustomIOContext::streaming_writer(capacity) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
          // Free the format context before returning error
          unsafe { avformat_free_context(ctx_ptr) };
          return Err(CodecError::AllocationFailed(e));
        }
      },
    };

    let ptr = unsafe { NonNull::new_unchecked(ctx_ptr) };

    // Set the custom I/O context
    if let Some(ref io) = io_ctx {
      unsafe {
        fffmt_set_pb(ctx_ptr, io.as_ptr());
        restrict_io(ctx_ptr);
      }
    }

    Ok(Self {
      ptr,
      io_ctx,
      video_stream_index: None,
      audio_stream_index: None,
      header_written: false,
      finalized: false,
      format,
      hvc1: None,
    })
  }

  /// Add a video stream to the muxer
  ///
  /// Must be called before `write_header`.
  pub fn add_video_stream(&mut self, config: &VideoStreamConfig) -> Result<i32, CodecError> {
    if self.header_written {
      return Err(CodecError::InvalidState(
        "Cannot add stream after header is written".to_string(),
      ));
    }

    // Select the HEVC sample-entry context before mutating anything, so a
    // rejected forced 'hvc1' leaves no stream behind for retries.
    // 'Auto' selects 'hvc1' when the hvcC record is well-formed, single-layer,
    // within movenc's parameter-set count limits, and carries a complete set
    // of VPS/SPS/PPS — otherwise keep 'hev1', which permits in-band parameter
    // sets. Input completeness bits are not consulted: x265/FFmpeg emitters
    // write array_completeness=0 while never sending in-band sets, so the bit
    // does not predict them (and movenc itself ignores it when declaring
    // output arrays complete). The caller strips in-band sets that duplicate
    // the hvcC using the returned context; streams with in-band additions are
    // rejected loudly, and callers who need to remux such streams can force
    // 'hev1'.
    let mut hvc1 = None;
    if self.format == ContainerFormat::Mp4
      && config.codec_id == AVCodecID::Hevc
      && config.hevc_sample_entry != HevcSampleEntry::Hev1
    {
      hvc1 = config.extradata.as_deref().and_then(|extradata| {
        parse_hvcc_parameter_sets_complete(extradata).map(|(nal_len_size, parameter_sets)| {
          Hvc1Context {
            nal_len_size,
            parameter_sets,
            extradata: extradata.to_vec(),
          }
        })
      });
      if config.hevc_sample_entry == HevcSampleEntry::Hvc1 && hvc1.is_none() {
        return Err(CodecError::InvalidConfig(
          "hvc1 sample entry requested but the description is not a well-formed, complete, single-layer hvcC"
            .to_string(),
        ));
      }
    }

    // Validate codec for format
    self.validate_video_codec(config.codec_id)?;

    // Create new stream
    let stream = unsafe { avformat_new_stream(self.ptr.as_ptr(), ptr::null()) };
    if stream.is_null() {
      return Err(CodecError::AllocationFailed("AVStream"));
    }

    // Configure codec parameters
    let codecpar = unsafe { ffstream_get_codecpar(stream) };
    if codecpar.is_null() {
      return Err(CodecError::AllocationFailed("AVCodecParameters"));
    }

    unsafe {
      // Set codec type and ID
      ffcodecpar_set_codec_type(codecpar, media_type::VIDEO);
      ffcodecpar_set_codec_id(codecpar, config.codec_id as c_int);

      // Set dimensions
      ffcodecpar_set_width(codecpar, config.width as c_int);
      ffcodecpar_set_height(codecpar, config.height as c_int);

      // Set pixel format
      ffcodecpar_set_format(codecpar, config.pixel_format as c_int);

      // Set bitrate if provided
      if let Some(bitrate) = config.bitrate {
        ffcodecpar_set_bit_rate(codecpar, bitrate as i64);
      }

      // Set extradata if provided
      if let Some(ref extradata) = config.extradata {
        let ret = ffcodecpar_set_extradata(codecpar, extradata.as_ptr(), extradata.len() as c_int);
        if ret < 0 {
          return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
        }
      }

      // MP4/HEVC: FFmpeg only emits 'hvc1' when the codec tag is set
      // explicitly (its default is 'hev1'); with the tag set, movenc also
      // marks hvcC arrays complete, per ISO/IEC 14496-15.
      if hvc1.is_some() {
        ffcodecpar_set_codec_tag(codecpar, u32::from_le_bytes(*b"hvc1"));
      }

      // Set time base on stream
      ffstream_set_time_base(stream, config.time_base.num, config.time_base.den);
    }

    // Get stream index
    let index = unsafe { ffstream_get_index(stream) };
    self.video_stream_index = Some(index);
    self.hvc1 = hvc1;

    Ok(index)
  }

  /// Add an audio stream to the muxer
  ///
  /// Must be called before `write_header`.
  pub fn add_audio_stream(&mut self, config: &AudioStreamConfig) -> Result<i32, CodecError> {
    if self.header_written {
      return Err(CodecError::InvalidState(
        "Cannot add stream after header is written".to_string(),
      ));
    }

    // Validate codec for format
    self.validate_audio_codec(config.codec_id)?;

    // Create new stream
    let stream = unsafe { avformat_new_stream(self.ptr.as_ptr(), ptr::null()) };
    if stream.is_null() {
      return Err(CodecError::AllocationFailed("AVStream"));
    }

    // Configure codec parameters
    let codecpar = unsafe { ffstream_get_codecpar(stream) };
    if codecpar.is_null() {
      return Err(CodecError::AllocationFailed("AVCodecParameters"));
    }

    unsafe {
      // Set codec type and ID
      ffcodecpar_set_codec_type(codecpar, media_type::AUDIO);
      ffcodecpar_set_codec_id(codecpar, config.codec_id as c_int);

      // Set audio parameters
      ffcodecpar_set_sample_rate(codecpar, config.sample_rate as c_int);
      ffcodecpar_set_channels(codecpar, config.channels as c_int);
      ffcodecpar_set_format(codecpar, config.sample_format as c_int);

      // Set bitrate if provided
      if let Some(bitrate) = config.bitrate {
        ffcodecpar_set_bit_rate(codecpar, bitrate as i64);
      }

      // Set frame size if provided
      if let Some(frame_size) = config.frame_size {
        ffcodecpar_set_frame_size(codecpar, frame_size as c_int);
      }

      // Set extradata if provided
      if let Some(ref extradata) = config.extradata {
        let ret = ffcodecpar_set_extradata(codecpar, extradata.as_ptr(), extradata.len() as c_int);
        if ret < 0 {
          return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
        }
      }

      // Set time base on stream
      ffstream_set_time_base(stream, config.time_base.num, config.time_base.den);
    }

    // Get stream index
    let index = unsafe { ffstream_get_index(stream) };
    self.audio_stream_index = Some(index);

    Ok(index)
  }

  /// Write the container header
  ///
  /// Must be called after adding streams and before writing packets.
  pub fn write_header(&mut self, options: Option<&MuxerOptions>) -> Result<(), CodecError> {
    if self.header_written {
      return Err(CodecError::InvalidState(
        "Header already written".to_string(),
      ));
    }

    if self.video_stream_index.is_none() && self.audio_stream_index.is_none() {
      return Err(CodecError::InvalidConfig("No streams added".to_string()));
    }

    // Apply options if provided
    let mut dict_ptr: *mut crate::ffi::types::AVDictionary = ptr::null_mut();

    if let Some(opts) = options {
      if self.format == ContainerFormat::Mp4 {
        // negative_cts_offsets: Use CTTS version 1 with signed composition offsets.
        // This allows proper B-frame timing without destroying PTS/DTS relationship.
        // Chromium and modern players support signed CTS offsets (int32).
        let movflags = if opts.fragmented {
          "frag_keyframe+empty_moov+default_base_moof+negative_cts_offsets"
        } else if opts.fast_start {
          "faststart+negative_cts_offsets"
        } else {
          "negative_cts_offsets"
        };

        let key = CString::new("movflags").unwrap();
        let value = CString::new(movflags).unwrap();
        unsafe {
          crate::ffi::avutil::av_dict_set(&mut dict_ptr, key.as_ptr(), value.as_ptr(), 0);
        }
      } else if (self.format == ContainerFormat::WebM || self.format == ContainerFormat::Mkv)
        && opts.live
      {
        // For WebM/Matroska, enable live mode for cluster-at-a-time output
        let key = CString::new("live").unwrap();
        let value = CString::new("1").unwrap();
        unsafe {
          crate::ffi::avutil::av_dict_set(&mut dict_ptr, key.as_ptr(), value.as_ptr(), 0);
        }
      }
    }

    // Write header
    let ret = unsafe { avformat_write_header(self.ptr.as_ptr(), &mut dict_ptr) };

    // Free dictionary if allocated
    if !dict_ptr.is_null() {
      unsafe {
        crate::ffi::avutil::av_dict_free(&mut dict_ptr);
      }
    }

    if ret < 0 {
      return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
    }

    self.header_written = true;
    Ok(())
  }

  /// Write a packet to the muxer
  ///
  /// The packet's stream_index must match a stream added to this muxer.
  pub fn write_packet(&mut self, packet: &mut super::Packet) -> Result<(), CodecError> {
    if !self.header_written {
      return Err(CodecError::InvalidState("Header not written".to_string()));
    }

    if self.finalized {
      return Err(CodecError::InvalidState(
        "Muxer already finalized".to_string(),
      ));
    }

    let ret = unsafe { av_interleaved_write_frame(self.ptr.as_ptr(), packet.as_mut_ptr()) };

    if ret < 0 {
      return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
    }

    Ok(())
  }

  /// Flush any buffered packets
  pub fn flush(&mut self) -> Result<(), CodecError> {
    if !self.header_written || self.finalized {
      return Ok(());
    }

    // Flush interleaver by passing NULL packet
    let ret = unsafe { av_interleaved_write_frame(self.ptr.as_ptr(), ptr::null_mut()) };

    if ret < 0 {
      return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
    }

    Ok(())
  }

  /// Finalize the muxer (write trailer)
  ///
  /// Must be called after all packets have been written.
  pub fn finalize(&mut self) -> Result<(), CodecError> {
    if !self.header_written {
      return Err(CodecError::InvalidState("Header not written".to_string()));
    }

    if self.finalized {
      return Ok(());
    }

    let ret = unsafe { av_write_trailer(self.ptr.as_ptr()) };

    if ret < 0 {
      return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
    }

    self.finalized = true;

    // Flush the I/O context
    if let Some(ref mut io) = self.io_ctx {
      io.flush();
    }

    Ok(())
  }

  /// Take the output buffer data (for buffer mode)
  ///
  /// Returns the muxed data and clears the buffer.
  /// Returns None if not in buffer mode or not finalized.
  pub fn take_buffer(&mut self) -> Option<Vec<u8>> {
    if !self.finalized {
      return None;
    }

    self.io_ctx.as_mut().and_then(|io| io.take_memory())
  }

  /// Get a handle to the streaming buffer (for streaming mode)
  ///
  /// Returns None if not in streaming mode.
  pub fn get_streaming_handle(&mut self) -> Option<StreamingBuffer> {
    self.io_ctx.as_mut().and_then(|io| io.streaming_buffer())
  }

  /// Finish streaming (for streaming mode)
  ///
  /// Signals that no more data will be written.
  pub fn finish_streaming(&mut self) {
    if let Some(ref mut io) = self.io_ctx {
      io.flush();
      if let Some(buffer) = io.streaming_buffer() {
        buffer.finish();
      }
    }
  }

  /// Get video stream index
  pub fn video_stream_index(&self) -> Option<i32> {
    self.video_stream_index
  }

  /// HEVC 'hvc1' selection context, or None when 'hev1' is in use
  pub fn hvc1_context(&self) -> Option<&Hvc1Context> {
    self.hvc1.as_ref()
  }

  /// Get audio stream index
  pub fn audio_stream_index(&self) -> Option<i32> {
    self.audio_stream_index
  }

  /// Get video stream time_base (after header is written)
  /// Returns None if no video stream or header not written yet
  pub fn video_time_base(&self) -> Option<AVRational> {
    if !self.header_written {
      return None;
    }
    let stream_idx = self.video_stream_index?;
    unsafe {
      let stream = fffmt_get_stream(self.ptr.as_ptr(), stream_idx as u32);
      if stream.is_null() {
        return None;
      }
      let mut num: i32 = 0;
      let mut den: i32 = 0;
      ffstream_get_time_base(stream, &mut num, &mut den);
      Some(AVRational::new(num, den))
    }
  }

  /// Check if header has been written
  pub fn is_header_written(&self) -> bool {
    self.header_written
  }

  /// Check if muxer is finalized
  pub fn is_finalized(&self) -> bool {
    self.finalized
  }

  /// Check if format needs global header
  pub fn needs_global_header(&self) -> bool {
    let flags = unsafe { fffmt_get_oformat_flags(self.ptr.as_ptr()) };
    (flags & avfmt_flag::GLOBALHEADER) != 0
  }

  /// Update video stream extradata dynamically
  ///
  /// This can be used to update codec-specific parameters (avcC, hvcC, av1C)
  /// when they become available from encoder metadata.
  pub fn update_video_extradata(&mut self, extradata: &[u8]) -> Result<(), CodecError> {
    let video_idx = self
      .video_stream_index
      .ok_or_else(|| CodecError::InvalidState("No video stream to update".to_string()))?;

    unsafe {
      let stream = crate::ffi::accessors::fffmt_get_stream(self.ptr.as_ptr(), video_idx as u32);
      if stream.is_null() {
        return Err(CodecError::InvalidState(
          "Video stream not found".to_string(),
        ));
      }

      let codecpar = ffstream_get_codecpar(stream);
      if codecpar.is_null() {
        return Err(CodecError::AllocationFailed("AVCodecParameters"));
      }

      let ret = ffcodecpar_set_extradata(codecpar, extradata.as_ptr(), extradata.len() as c_int);
      if ret < 0 {
        return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
      }
    }

    Ok(())
  }

  /// Update audio stream extradata dynamically
  ///
  /// This can be used to update codec-specific parameters (esds, OpusHead)
  /// when they become available from encoder metadata.
  pub fn update_audio_extradata(&mut self, extradata: &[u8]) -> Result<(), CodecError> {
    let audio_idx = self
      .audio_stream_index
      .ok_or_else(|| CodecError::InvalidState("No audio stream to update".to_string()))?;

    unsafe {
      let stream = crate::ffi::accessors::fffmt_get_stream(self.ptr.as_ptr(), audio_idx as u32);
      if stream.is_null() {
        return Err(CodecError::InvalidState(
          "Audio stream not found".to_string(),
        ));
      }

      let codecpar = ffstream_get_codecpar(stream);
      if codecpar.is_null() {
        return Err(CodecError::AllocationFailed("AVCodecParameters"));
      }

      let ret = ffcodecpar_set_extradata(codecpar, extradata.as_ptr(), extradata.len() as c_int);
      if ret < 0 {
        return Err(CodecError::Ffmpeg(crate::ffi::FFmpegError::from_code(ret)));
      }
    }

    Ok(())
  }

  /// Validate video codec for the container format
  fn validate_video_codec(&self, codec_id: AVCodecID) -> Result<(), CodecError> {
    let valid = match self.format {
      ContainerFormat::Mp4 => {
        matches!(codec_id, AVCodecID::H264 | AVCodecID::Hevc | AVCodecID::Av1)
      }
      ContainerFormat::WebM => matches!(codec_id, AVCodecID::Vp8 | AVCodecID::Vp9 | AVCodecID::Av1),
      ContainerFormat::Mkv => true, // MKV accepts most codecs
    };

    if valid {
      Ok(())
    } else {
      Err(CodecError::InvalidConfig(format!(
        "Video codec {:?} is not supported in {:?} container",
        codec_id, self.format
      )))
    }
  }

  /// Validate audio codec for the container format
  fn validate_audio_codec(&self, codec_id: AVCodecID) -> Result<(), CodecError> {
    let valid = match self.format {
      ContainerFormat::Mp4 => matches!(
        codec_id,
        AVCodecID::Aac | AVCodecID::Mp3 | AVCodecID::Flac | AVCodecID::Opus
      ),
      ContainerFormat::WebM => matches!(codec_id, AVCodecID::Opus | AVCodecID::Vorbis),
      ContainerFormat::Mkv => true, // MKV accepts most codecs
    };

    if valid {
      Ok(())
    } else {
      Err(CodecError::InvalidConfig(format!(
        "Audio codec {:?} is not supported in {:?} container",
        codec_id, self.format
      )))
    }
  }
}

/// Parse an hvcC (HVCDecoderConfigurationRecord). When the record is
/// well-formed and carries at least one VPS, SPS, and PPS NAL, return the
/// length-prefix size (1-4 bytes) together with the parameter-set payloads.
/// Returns None for malformed or incomplete records.
///
/// Layout per ISO/IEC 14496-15: byte 0 is configurationVersion (must be 1) in
/// a 23-byte fixed header, byte 21 low 2 bits are lengthSizeMinusOne (only
/// 0, 1, 3 are defined — 2 is reserved and rejected), byte 22
/// is numOfArrays, then per array: 1 header byte (low 6 bits are the NAL unit
/// type), u16-be numNalus, and per NAL a u16-be length followed by the NAL
/// data. Every payload must hold at least the 2-byte NAL header, with
/// forbidden_zero_bit clear and nuh_temporal_id_plus1 nonzero, and its
/// header type must match the array's declared type. Multi-layer records
/// (nuh_layer_id != 0 in any parameter set, e.g. HEVC alpha) are rejected:
/// movenc drops nonzero-layer arrays when writing hvcC, so 'hvc1' would lose
/// the additional layers and 'hev1' must be used instead. Records exceeding
/// movenc's parameter-set count limits (16 VPS, 16 SPS, 64 PPS) are likewise
/// rejected: FFmpeg's hvcc_write fails on them and mov_write_hvcc_tag ignores
/// that error, producing an empty hvcC box.
fn parse_hvcc_parameter_sets_complete(extradata: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
  const NAL_TYPE_VPS: u8 = 32;
  const NAL_TYPE_SPS: u8 = 33;
  const NAL_TYPE_PPS: u8 = 34;
  // FFmpeg's HEVC_MAX_VPS_COUNT / HEVC_MAX_SPS_COUNT / HEVC_MAX_PPS_COUNT
  const MAX_VPS_COUNT: usize = 16;
  const MAX_SPS_COUNT: usize = 16;
  const MAX_PPS_COUNT: usize = 64;

  if extradata.len() < 23 || extradata[0] != 1 {
    return None;
  }
  // lengthSizeMinusOne is unsigned int(2): only 0/1/3 (1/2/4-byte prefixes)
  // are defined; the reserved value 2 would misparse ordinary samples as
  // 3-byte-prefixed NALs under 'hvc1'
  let len_size_minus_one = extradata[21] & 0x03;
  if len_size_minus_one == 2 {
    return None;
  }
  let len_size = usize::from(len_size_minus_one) + 1;
  let num_arrays = usize::from(extradata[22]);

  let mut offset = 23;
  let mut parameter_sets = Vec::new();
  let (mut has_vps, mut has_sps, mut has_pps) = (false, false, false);
  let (mut vps_count, mut sps_count, mut pps_count) = (0usize, 0usize, 0usize);
  for _ in 0..num_arrays {
    let header = *extradata.get(offset)?;
    let array_type = header & 0x3f;
    let num_nalus = usize::from(u16::from_be_bytes([
      *extradata.get(offset + 1)?,
      *extradata.get(offset + 2)?,
    ]));
    offset += 3;
    for _ in 0..num_nalus {
      let nal_len = usize::from(u16::from_be_bytes([
        *extradata.get(offset)?,
        *extradata.get(offset + 1)?,
      ]));
      offset += 2;
      if nal_len < 2 || extradata.len() - offset < nal_len {
        return None;
      }
      let payload = &extradata[offset..offset + nal_len];
      // The NAL header must itself be valid — forbidden_zero_bit clear and
      // nuh_temporal_id_plus1 nonzero. A malformed header still type-matches
      // (the forbidden bit is masked off below) but poisons the cached
      // parameter sets: valid in-band copies then differ and get rejected
      // instead of being preserved under the 'hev1' fallback
      if payload[0] & 0x80 != 0 || payload[1] & 0x07 == 0 {
        return None;
      }
      // The NAL header type must match the array's declared type
      if (payload[0] >> 1) & 0x3f != array_type {
        return None;
      }
      // Reject multi-layer records ('hev1'): movenc drops nonzero-layer
      // arrays when writing hvcC, which would lose e.g. the alpha layer
      let nuh_layer_id = (u32::from(payload[0] & 0x01) << 5) | u32::from(payload[1] >> 3);
      if (NAL_TYPE_VPS..=NAL_TYPE_PPS).contains(&array_type) && nuh_layer_id != 0 {
        return None;
      }
      match array_type {
        NAL_TYPE_VPS => {
          has_vps = true;
          vps_count += 1;
        }
        NAL_TYPE_SPS => {
          has_sps = true;
          sps_count += 1;
        }
        NAL_TYPE_PPS => {
          has_pps = true;
          pps_count += 1;
        }
        _ => {}
      }
      if (NAL_TYPE_VPS..=NAL_TYPE_PPS).contains(&array_type) {
        parameter_sets.push(payload.to_vec());
      }
      offset += nal_len;
    }
  }

  // movenc's hvcc_write rejects records over these limits and the caller
  // ignores the error, yielding an empty hvcC box
  if vps_count > MAX_VPS_COUNT || sps_count > MAX_SPS_COUNT || pps_count > MAX_PPS_COUNT {
    return None;
  }

  if offset == extradata.len() && has_vps && has_sps && has_pps {
    Some((len_size, parameter_sets))
  } else {
    None
  }
}

impl Drop for MuxerContext {
  fn drop(&mut self) {
    // Write trailer if not already done
    if self.header_written && !self.finalized {
      let _ = self.finalize();
    }

    // Clear pb before freeing context to avoid double-free
    // (CustomIOContext owns the AVIO buffer)
    unsafe {
      fffmt_set_pb(self.ptr.as_ptr(), ptr::null_mut());
    }

    // Free format context
    unsafe {
      avformat_free_context(self.ptr.as_ptr());
    }

    // io_ctx is dropped automatically
  }
}

// SAFETY: MuxerContext owns all its resources and can be safely sent between threads
unsafe impl Send for MuxerContext {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_container_format_names() {
    assert_eq!(ContainerFormat::Mp4.short_name(), "mp4");
    assert_eq!(ContainerFormat::WebM.short_name(), "webm");
    assert_eq!(ContainerFormat::Mkv.short_name(), "matroska");
  }

  #[test]
  fn test_muxer_creation() {
    let muxer = MuxerContext::new(ContainerFormat::Mp4, MuxerOutput::Buffer);
    assert!(muxer.is_ok());
  }

  /// Minimal hvcC builder: 23-byte header + arrays of (type, payloads).
  /// NAL payloads use valid 2-byte headers: [type << 1, 0x01].
  fn build_hvcc(configuration_version: u8, arrays: &[(u8, Vec<Vec<u8>>)]) -> Vec<u8> {
    let mut out = vec![0u8; 23];
    out[0] = configuration_version;
    out[21] = 0xff; // lengthSizeMinusOne = 3 -> 4-byte prefixes
    out[22] = arrays.len() as u8;
    for (nal_type, nals) in arrays {
      out.push(0x80 | nal_type); // array_completeness | NAL_unit_type
      out.extend_from_slice(&(nals.len() as u16).to_be_bytes());
      for nal in nals {
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
      }
    }
    out
  }

  fn vps() -> Vec<u8> {
    vec![0x40, 0x01, 0xaa]
  }
  fn sps() -> Vec<u8> {
    vec![0x42, 0x01, 0xbb]
  }
  fn pps() -> Vec<u8> {
    vec![0x44, 0x01, 0xcc]
  }

  #[test]
  fn hvcc_complete_record_parses() {
    let hvcc = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    let (len_size, sets) = parse_hvcc_parameter_sets_complete(&hvcc).expect("valid hvcC");
    assert_eq!(len_size, 4);
    assert_eq!(sets, vec![vps(), sps(), pps()]);
  }

  #[test]
  fn hvcc_incomplete_or_malformed_records_rejected() {
    // configurationVersion must be 1
    let v0 = build_hvcc(
      0,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&v0).is_none());

    // Missing PPS
    let no_pps = build_hvcc(1, &[(32, vec![vps()]), (33, vec![sps()])]);
    assert!(parse_hvcc_parameter_sets_complete(&no_pps).is_none());

    // Payload shorter than the 2-byte NAL header
    let short = build_hvcc(
      1,
      &[(32, vec![vec![0x40]]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&short).is_none());

    // Payload NAL header type disagrees with the array's declared type
    let mismatched = build_hvcc(
      1,
      &[(32, vec![pps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&mismatched).is_none());

    // Trailing garbage after the arrays
    let mut trailing = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    trailing.push(0);
    assert!(parse_hvcc_parameter_sets_complete(&trailing).is_none());

    // Truncated record
    let truncated = &build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    )[..26];
    assert!(parse_hvcc_parameter_sets_complete(truncated).is_none());

    // lengthSizeMinusOne == 2 is reserved: hvcC defines only 1/2/4-byte
    // prefixes, so the record is malformed and must keep 'hev1'
    let mut reserved_len_size = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    reserved_len_size[21] = 0xfc | 2;
    assert!(parse_hvcc_parameter_sets_complete(&reserved_len_size).is_none());

    // forbidden_zero_bit set: the type bits still match (the forbidden bit
    // is masked off the type field) but the NAL header is invalid
    let fzb_set = build_hvcc(
      1,
      &[
        (32, vec![vec![0x40 | 0x80, 0x01, 0xaa]]),
        (33, vec![sps()]),
        (34, vec![pps()]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&fzb_set).is_none());

    // nuh_temporal_id_plus1 == 0 (payload[1] low 3 bits): type and layer
    // checks pass, but the NAL header is invalid
    let tid_zero = build_hvcc(
      1,
      &[
        (32, vec![vps()]),
        (33, vec![vec![0x42, 0x00, 0xbb]]),
        (34, vec![pps()]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&tid_zero).is_none());
  }

  #[test]
  fn hvcc_multi_layer_records_rejected() {
    // nuh_layer_id = 1: payload[0] low bit set, payload[1] high 5 bits zero
    let layer1_sps = vec![0x42 | 0x01, 0x01, 0xbb];
    let multi = build_hvcc(
      1,
      &[
        (32, vec![vps()]),
        (33, vec![sps(), layer1_sps]),
        (34, vec![pps()]),
      ],
    );
    assert!(
      parse_hvcc_parameter_sets_complete(&multi).is_none(),
      "multi-layer hvcC must keep hev1: movenc would drop the nonzero-layer arrays"
    );
  }

  fn hevc_stream_config(extradata: Vec<u8>, sample_entry: HevcSampleEntry) -> VideoStreamConfig {
    VideoStreamConfig {
      codec_id: crate::ffi::AVCodecID::Hevc,
      width: 64,
      height: 64,
      pixel_format: crate::ffi::AVPixelFormat::Yuv420p,
      time_base: AVRational::new(1, 15360),
      bitrate: None,
      extradata: Some(extradata),
      hevc_sample_entry: sample_entry,
    }
  }

  #[test]
  fn hevc_sample_entry_override() {
    let hvcc = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );

    // Forced 'hev1' keeps the default tag even for a qualifying description
    let mut muxer = MuxerContext::new(ContainerFormat::Mp4, MuxerOutput::Buffer).unwrap();
    muxer
      .add_video_stream(&hevc_stream_config(hvcc.clone(), HevcSampleEntry::Hev1))
      .unwrap();
    assert!(muxer.hvc1_context().is_none());

    // Forced 'hvc1' selects the tag for a qualifying description
    let mut muxer = MuxerContext::new(ContainerFormat::Mp4, MuxerOutput::Buffer).unwrap();
    muxer
      .add_video_stream(&hevc_stream_config(hvcc.clone(), HevcSampleEntry::Hvc1))
      .unwrap();
    assert!(muxer.hvc1_context().is_some());

    // Forced 'hvc1' with an incomplete description is an error, not a
    // fallback — and must leave no stream behind so retries are clean
    let incomplete = build_hvcc(1, &[(32, vec![vps()]), (33, vec![sps()])]);
    let mut muxer = MuxerContext::new(ContainerFormat::Mp4, MuxerOutput::Buffer).unwrap();
    let err = muxer.add_video_stream(&hevc_stream_config(incomplete, HevcSampleEntry::Hvc1));
    assert!(err.is_err());
    assert!(muxer.video_stream_index().is_none());
    assert!(muxer.hvc1_context().is_none());
    // Retry with a valid forced 'hev1' track succeeds on a clean context
    muxer
      .add_video_stream(&hevc_stream_config(hvcc.clone(), HevcSampleEntry::Hev1))
      .unwrap();
    assert!(muxer.video_stream_index().is_some());
    assert!(muxer.hvc1_context().is_none());

    // 'Auto' still selects from content
    let mut muxer = MuxerContext::new(ContainerFormat::Mp4, MuxerOutput::Buffer).unwrap();
    muxer
      .add_video_stream(&hevc_stream_config(hvcc, HevcSampleEntry::Auto))
      .unwrap();
    assert!(muxer.hvc1_context().is_some());
  }

  #[test]
  fn hvcc_over_count_records_rejected() {
    // movenc's hvcc_write caps arrays at 16 VPS / 16 SPS / 64 PPS and writes
    // an empty hvcC box beyond that, so the gate must keep hev1
    let ok = build_hvcc(
      1,
      &[
        (32, vec![vps(); 16]),
        (33, vec![sps(); 16]),
        (34, vec![pps(); 64]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&ok).is_some());

    let too_many_vps = build_hvcc(
      1,
      &[(32, vec![vps(); 17]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_vps).is_none());

    let too_many_sps = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps(); 17]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_sps).is_none());

    let too_many_pps = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps(); 65])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_pps).is_none());
  }
}
