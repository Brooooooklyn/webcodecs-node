//! Safe wrapper around FFmpeg AVCodecContext
//!
//! Provides encoding and decoding functionality with RAII cleanup.

use crate::ffi::{
  self, AVCodec, AVCodecContext, AVCodecID, AVHWDeviceType, AVPixelFormat, AVRational,
  accessors::{
    ffctx_get_extradata, ffctx_get_extradata_size, ffctx_get_frame_size, ffctx_get_height,
    ffctx_get_pix_fmt, ffctx_get_sample_rate, ffctx_get_time_base, ffctx_get_width,
    ffctx_set_bit_rate, ffctx_set_channels, ffctx_set_has_b_frames, ffctx_set_height,
    ffctx_set_hw_device_ctx, ffctx_set_hw_frames_ctx, ffctx_set_pix_fmt, ffctx_set_sample_fmt,
    ffctx_set_sample_rate, ffctx_set_thread_count, ffctx_set_thread_type, ffctx_set_time_base,
    ffctx_set_width,
  },
  avcodec::{
    avcodec_alloc_context3, avcodec_find_decoder, avcodec_find_encoder,
    avcodec_find_encoder_by_name, avcodec_flush_buffers, avcodec_free_context, avcodec_open2,
    avcodec_receive_frame, avcodec_receive_packet, avcodec_send_frame, avcodec_send_packet,
  },
  error::{AVERROR_EAGAIN, AVERROR_EOF},
};
use std::ffi::CString;
use std::ptr::NonNull;

use super::{
  AudioDecoderConfig, AudioEncoderConfig, CodecError, CodecResult, DecoderConfig, Frame,
  HwDeviceContext, HwFrameContext, Packet,
};

/// Result of decoder creation with metadata about hardware acceleration
pub struct DecoderCreationResult {
  /// The created codec context
  pub context: CodecContext,
  /// Whether the decoder uses hardware acceleration
  pub is_hardware: bool,
  /// Hardware pixel format as raw FFmpeg value if using hardware decoding
  /// This is the raw AV_PIX_FMT_* value (e.g., 157 for VideoToolbox in FFmpeg 9.x)
  pub hw_pix_fmt_raw: Option<i32>,
}

/// Type of codec (encoder or decoder)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecType {
  Encoder,
  Decoder,
}

/// Result of a receive operation indicating the actual state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveResult<T> {
  /// Successfully received data
  Ok(T),
  /// Decoder needs more input (EAGAIN)
  NeedMoreInput,
  /// End of stream reached (EOF)
  EndOfStream,
}

/// Safe wrapper around AVCodecContext
pub struct CodecContext {
  ptr: NonNull<AVCodecContext>,
  codec: *const AVCodec,
  codec_type: CodecType,
  hw_device: Option<HwDeviceContext>,
  hw_frames: Option<HwFrameContext>,
}

impl CodecContext {
  // ========================================================================
  // Encoder Creation
  // ========================================================================

  /// Create a new encoder context for the given codec ID
  pub fn new_encoder(codec_id: AVCodecID) -> CodecResult<Self> {
    let codec = unsafe { avcodec_find_encoder(codec_id.as_raw()) };
    if codec.is_null() {
      return Err(CodecError::EncoderNotFound(codec_id));
    }
    Self::from_codec(codec, CodecType::Encoder)
  }

  /// Create a new encoder context by codec name (e.g., "libx264", "h264_videotoolbox")
  pub fn new_encoder_by_name(name: &str) -> CodecResult<Self> {
    let c_name =
      CString::new(name).map_err(|_| CodecError::InvalidConfig("Invalid codec name".into()))?;
    let codec = unsafe { avcodec_find_encoder_by_name(c_name.as_ptr()) };
    if codec.is_null() {
      return Err(CodecError::CodecNotFound(name.to_string()));
    }
    Self::from_codec(codec, CodecType::Encoder)
  }

  /// Create decoder with hardware acceleration preference
  pub fn new_decoder_with_hw(
    codec_id: AVCodecID,
    hw_type: Option<AVHWDeviceType>,
  ) -> CodecResult<Self> {
    // Create the software decoder (hardware decoding uses the same decoder
    // with hw_device_ctx attached)
    let mut ctx = Self::new_decoder(codec_id)?;

    // Attach hardware device context if requested
    if let Some(hw) = hw_type
      && let Ok(hw_device) = HwDeviceContext::new(hw)
    {
      ctx.set_hw_device(hw_device);
    }
    // Hardware decode will fall back to software if device creation fails

    Ok(ctx)
  }

  /// Create decoder with hardware acceleration preference and return metadata
  ///
  /// Unlike `new_decoder_with_hw`, this function returns information about
  /// whether hardware acceleration was actually used, enabling runtime fallback.
  pub fn new_decoder_with_hw_info(
    codec_id: AVCodecID,
    hw_type: Option<AVHWDeviceType>,
  ) -> CodecResult<DecoderCreationResult> {
    // For AV1, try libdav1d first to avoid libaom stability issues
    let codec = if codec_id == AVCodecID::Av1 {
      let decoder_name = c"libdav1d";
      let codec = unsafe { ffi::avcodec::avcodec_find_decoder_by_name(decoder_name.as_ptr()) };
      if !codec.is_null() {
        codec
      } else {
        unsafe { avcodec_find_decoder(codec_id.as_raw()) }
      }
    } else {
      unsafe { avcodec_find_decoder(codec_id.as_raw()) }
    };

    if codec.is_null() {
      return Err(CodecError::DecoderNotFound(codec_id));
    }

    let mut is_hardware = false;
    let mut hw_pix_fmt_raw = None;

    // Check if hardware acceleration is requested and supported
    if let Some(hw) = hw_type {
      // Check if the codec supports this hardware type
      let pix_fmt_raw = unsafe { ffi::accessors::ff_codec_get_hw_pix_fmt(codec, hw.as_raw()) };

      // AV_PIX_FMT_NONE is -1
      if pix_fmt_raw != -1 {
        // Hardware is supported by this codec
        if let Ok(hw_device) = HwDeviceContext::new(hw) {
          // Create context from codec
          let mut ctx = Self::from_codec(codec, CodecType::Decoder)?;
          ctx.set_hw_device(hw_device);
          is_hardware = true;
          hw_pix_fmt_raw = Some(pix_fmt_raw);

          return Ok(DecoderCreationResult {
            context: ctx,
            is_hardware,
            hw_pix_fmt_raw,
          });
        }
      }
      // Hardware not supported or device creation failed, fall through to software
      tracing::debug!(
        codec = ?codec_id,
        hw_type = ?hw,
        "Hardware decoding not supported for this codec, falling back to software"
      );
    }

    // Software decoder
    let ctx = Self::from_codec(codec, CodecType::Decoder)?;
    Ok(DecoderCreationResult {
      context: ctx,
      is_hardware,
      hw_pix_fmt_raw,
    })
  }

  // ========================================================================
  // Decoder Creation
  // ========================================================================

  /// Create a new decoder context for the given codec ID.
  /// For AV1, we prefer libdav1d over libaom because:
  /// 1. libdav1d is more stable on darwin/aarch64 (Apple Silicon)
  /// 2. libaom has known SIGSEGV issues during cleanup on some platforms
  /// 3. libdav1d generally has better performance
  pub fn new_decoder(codec_id: AVCodecID) -> CodecResult<Self> {
    // For AV1, try libdav1d first to avoid libaom stability issues
    if codec_id == AVCodecID::Av1 {
      let decoder_name = c"libdav1d";
      let codec = unsafe { ffi::avcodec::avcodec_find_decoder_by_name(decoder_name.as_ptr()) };
      if !codec.is_null() {
        return Self::from_codec(codec, CodecType::Decoder);
      }
      // Fall back to default if libdav1d not available
    }

    let codec = unsafe { avcodec_find_decoder(codec_id.as_raw()) };
    if codec.is_null() {
      return Err(CodecError::DecoderNotFound(codec_id));
    }
    Self::from_codec(codec, CodecType::Decoder)
  }

  fn from_codec(codec: *const AVCodec, codec_type: CodecType) -> CodecResult<Self> {
    let ptr = unsafe { avcodec_alloc_context3(codec) };
    NonNull::new(ptr)
      .map(|ptr| Self {
        ptr,
        codec,
        codec_type,
        hw_device: None,
        hw_frames: None,
      })
      .ok_or(CodecError::AllocationFailed("AVCodecContext"))
  }

  // ========================================================================
  // Configuration
  // ========================================================================

  /// Configure the audio encoder with the given settings
  pub fn configure_audio_encoder(&mut self, config: &AudioEncoderConfig) -> CodecResult<()> {
    if self.codec_type != CodecType::Encoder {
      return Err(CodecError::InvalidState("Not an encoder context".into()));
    }

    unsafe {
      let ctx = self.ptr.as_ptr();

      // Audio parameters
      ffctx_set_sample_rate(ctx, config.sample_rate as i32);
      ffctx_set_sample_fmt(ctx, config.sample_format.as_raw());
      ffctx_set_channels(ctx, config.channels as i32);

      // Bitrate
      if config.bitrate > 0 {
        ffctx_set_bit_rate(ctx, config.bitrate as i64);
      }

      // Threading
      if config.thread_count > 0 {
        ffctx_set_thread_count(ctx, config.thread_count as i32);
      }

      // Time base: 1/sample_rate for audio
      ffctx_set_time_base(ctx, 1, config.sample_rate as i32);
    }

    Ok(())
  }

  /// Configure the audio decoder with the given settings
  pub fn configure_audio_decoder(&mut self, config: &AudioDecoderConfig) -> CodecResult<()> {
    if self.codec_type != CodecType::Decoder {
      return Err(CodecError::InvalidState("Not a decoder context".into()));
    }

    unsafe {
      let ctx = self.ptr.as_ptr();

      // Set sample rate and channels if known
      if config.sample_rate > 0 {
        ffctx_set_sample_rate(ctx, config.sample_rate as i32);
      }
      if config.channels > 0 {
        ffctx_set_channels(ctx, config.channels as i32);
      }

      // Threading
      if config.thread_count > 0 {
        ffctx_set_thread_count(ctx, config.thread_count as i32);
      } else {
        ffctx_set_thread_count(ctx, 0);
      }

      // Set extradata if provided (e.g., STREAMINFO for FLAC, OpusHead for
      // Opus, AudioSpecificConfig for AAC, header packets for Vorbis).
      // Vorbis and >2-channel Opus cannot initialize without it — the
      // WebCodecs `description` field was parsed but silently dropped here.
      if let Some(ref extradata) = config.extradata
        && !extradata.is_empty()
      {
        let ret =
          ffi::accessors::ffctx_set_extradata(ctx, extradata.as_ptr(), extradata.len() as i32);
        if ret < 0 {
          return Err(CodecError::HardwareError(format!(
            "Failed to set extradata: {}",
            ffi::FFmpegError::from_code(ret)
          )));
        }
      }
    }

    Ok(())
  }

  /// Configure the decoder with the given settings
  pub fn configure_decoder(&mut self, config: &DecoderConfig) -> CodecResult<()> {
    if self.codec_type != CodecType::Decoder {
      return Err(CodecError::InvalidState("Not a decoder context".into()));
    }

    unsafe {
      let ctx = self.ptr.as_ptr();

      // Threading configuration
      // For hardware decoders, thread_count=1 is passed to disable frame threading
      // which can cause race conditions during flush with hardware acceleration.
      // For software decoders, thread_count=0 (auto-detect) is used for performance.
      tracing::debug!(target: "webcodecs", "configure_decoder: thread_count={}", config.thread_count);
      if config.thread_count > 0 {
        ffctx_set_thread_count(ctx, config.thread_count as i32);
        // When single-threaded (thread_count=1), also disable threading mode
        // thread_type=0 means no threading (FF_THREAD_NONE)
        if config.thread_count == 1 {
          tracing::debug!(target: "webcodecs", "configure_decoder: setting thread_type=0 for single-threaded mode");
          ffctx_set_thread_type(ctx, 0);
        }
      } else {
        // Auto-detect thread count for software decoders
        tracing::debug!(target: "webcodecs", "configure_decoder: using auto-detect thread_count=0");
        ffctx_set_thread_count(ctx, 0);
      }

      // Set decoder flags
      let mut flags = 0;

      // Low-latency mode (for optimizeForLatency in WebCodecs)
      // Forces low delay output to reduce buffering
      if config.low_latency {
        flags |= ffi::accessors::codec_flag::LOW_DELAY;
      }

      // Output even potentially corrupted frames
      // This ensures we get all frames even if the decoder thinks some are invalid
      // Important for B-frame content where frame ordering can be complex
      flags |= ffi::accessors::codec_flag::OUTPUT_CORRUPT;

      // Propagate packet opaque to output frames so callers can recover exact
      // chunk identity through B-frame reordering. All software decoders honor
      // it via ff_get_buffer — including hwaccel users like VideoToolbox,
      // whose frames are stamped before the hwaccel fills them. Decoders that
      // set frame props themselves (libdav1d, cuvid, mediacodec) may not, so
      // callers must keep a pts-based fallback.
      flags |= ffi::accessors::codec_flag::COPY_OPAQUE;

      if flags != 0 {
        ffi::accessors::ffctx_set_flags(ctx, flags);
      }

      // Set flags2: SHOW_ALL ensures all frames are output including B-frames
      // that might otherwise be held back due to recovery state
      let flags2 = ffi::accessors::codec_flag2::SHOW_ALL;
      ffi::accessors::ffctx_set_flags2(ctx, flags2);

      // For H.264 and HEVC, set has_b_frames BEFORE opening the codec
      // This tells the decoder to allocate a proper reorder buffer for B-frames.
      // Without this, the decoder may drop frames when reordering is needed.
      // The value 2 matches what avformat typically sets based on SPS analysis.
      // Note: This MUST be set before avcodec_open2() for proper buffer allocation.
      if matches!(config.codec_id, AVCodecID::H264 | AVCodecID::Hevc) {
        ffctx_set_has_b_frames(ctx, 2);
      }

      // Set width/height if provided (may be required for hardware decoding)
      // These values help the decoder allocate proper output buffers.
      if let Some(w) = config.width {
        ffctx_set_width(ctx, w as i32);
      }
      if let Some(h) = config.height {
        ffctx_set_height(ctx, h as i32);
      }

      // Set extradata if provided (e.g., SPS/PPS for H.264, VPS/SPS/PPS for HEVC)
      // This is critical for hardware decoding - without extradata, the decoder
      // cannot determine stream parameters and may fail to produce output.
      if let Some(ref extradata) = config.extradata
        && !extradata.is_empty()
      {
        let ret =
          ffi::accessors::ffctx_set_extradata(ctx, extradata.as_ptr(), extradata.len() as i32);
        if ret < 0 {
          return Err(CodecError::HardwareError(format!(
            "Failed to set extradata: {}",
            ffi::FFmpegError::from_code(ret)
          )));
        }
      }
    }

    Ok(())
  }

  /// Set hardware device context for hardware-accelerated encoding/decoding
  pub fn set_hw_device(&mut self, hw_device: HwDeviceContext) {
    unsafe {
      ffctx_set_hw_device_ctx(self.ptr.as_ptr(), hw_device.as_ptr());
    }
    self.hw_device = Some(hw_device);
  }

  /// Set hardware frames context for hardware-accelerated encoding
  ///
  /// This must be called BEFORE opening the encoder when using hardware frames.
  /// The hw_frames_ctx tells the encoder that input frames will be GPU-resident
  /// and belong to this specific hardware frames pool.
  ///
  /// This also updates the encoder's pixel format to match the hardware format,
  /// which is required by FFmpeg for hardware encoding with hw_frames_ctx.
  pub fn set_hw_frames(&mut self, hw_frames: HwFrameContext) {
    unsafe {
      // Set the encoder's pix_fmt to the hardware format
      // FFmpeg requires ctx->pix_fmt to match hw_frames_ctx->format
      ffctx_set_pix_fmt(self.ptr.as_ptr(), hw_frames.hw_format().as_raw());
      // Attach the hardware frames context
      ffctx_set_hw_frames_ctx(self.ptr.as_ptr(), hw_frames.as_ptr());
    }
    self.hw_frames = Some(hw_frames);
  }

  /// Open the codec (must be called after configuration)
  pub fn open(&mut self) -> CodecResult<()> {
    let ret = unsafe { avcodec_open2(self.ptr.as_ptr(), self.codec, std::ptr::null_mut()) };
    ffi::check_error(ret)?;
    Ok(())
  }

  // ========================================================================
  // Encoding
  // ========================================================================

  /// Send a frame to the encoder
  ///
  /// Returns Ok(true) if frame was accepted, Ok(false) if encoder needs output drained first
  pub fn send_frame(&mut self, frame: Option<&Frame>) -> CodecResult<bool> {
    let frame_ptr = frame.map(|f| f.as_ptr()).unwrap_or(std::ptr::null());
    let ret = unsafe { avcodec_send_frame(self.ptr.as_ptr(), frame_ptr) };

    if ret == AVERROR_EAGAIN {
      return Ok(false);
    }
    ffi::check_error(ret)?;
    Ok(true)
  }

  /// Receive an encoded packet from the encoder
  ///
  /// Returns Ok(Some(packet)) if a packet is available, Ok(None) if more input needed
  pub fn receive_packet(&mut self) -> CodecResult<Option<Packet>> {
    let mut pkt = Packet::new()?;
    let ret = unsafe { avcodec_receive_packet(self.ptr.as_ptr(), pkt.as_mut_ptr()) };

    if ret == AVERROR_EAGAIN || ret == AVERROR_EOF {
      return Ok(None);
    }
    ffi::check_error(ret)?;
    Ok(Some(pkt))
  }

  /// Encode a frame and return all available packets
  pub fn encode(&mut self, frame: Option<&Frame>) -> CodecResult<Vec<Packet>> {
    let mut packets = Vec::new();

    // Send frame
    if !self.send_frame(frame)? {
      // Encoder is full, drain first
      while let Some(pkt) = self.receive_packet()? {
        packets.push(pkt);
      }
      // Retry sending frame
      self.send_frame(frame)?;
    }

    // Receive all available packets
    while let Some(pkt) = self.receive_packet()? {
      packets.push(pkt);
    }

    Ok(packets)
  }

  /// Flush the encoder (call with None frame, then drain all packets)
  pub fn flush_encoder(&mut self) -> CodecResult<Vec<Packet>> {
    self.encode(None)
  }

  // ========================================================================
  // Decoding
  // ========================================================================

  /// Send a packet to the decoder
  ///
  /// Returns Ok(true) if packet was accepted, Ok(false) if decoder needs output drained first
  pub fn send_packet(&mut self, packet: Option<&Packet>) -> CodecResult<bool> {
    let pkt_ptr = packet.map(|p| p.as_ptr()).unwrap_or(std::ptr::null());
    let ret = unsafe { avcodec_send_packet(self.ptr.as_ptr(), pkt_ptr) };

    if ret == AVERROR_EAGAIN {
      tracing::debug!("send_packet: EAGAIN");
      return Ok(false);
    }
    if ret == AVERROR_EOF {
      tracing::debug!("send_packet: EOF");
    }
    ffi::check_error(ret)?;
    tracing::debug!("send_packet: accepted");
    Ok(true)
  }

  /// Receive a decoded frame from the decoder with detailed status
  ///
  /// Returns ReceiveResult indicating success, need for more input, or end of stream
  pub fn receive_frame_with_status(&mut self) -> CodecResult<ReceiveResult<Frame>> {
    let mut frame = Frame::new()?;
    let ret = unsafe { avcodec_receive_frame(self.ptr.as_ptr(), frame.as_mut_ptr()) };

    if ret == AVERROR_EAGAIN {
      return Ok(ReceiveResult::NeedMoreInput);
    }
    if ret == AVERROR_EOF {
      return Ok(ReceiveResult::EndOfStream);
    }
    ffi::check_error(ret)?;
    tracing::debug!(
      "receive_frame_with_status: got frame! pts={}, format={:?}",
      frame.pts(),
      frame.format()
    );
    Ok(ReceiveResult::Ok(frame))
  }

  /// Receive a decoded frame from the decoder
  ///
  /// Returns Ok(Some(frame)) if a frame is available, Ok(None) if more input needed or EOF
  pub fn receive_frame(&mut self) -> CodecResult<Option<Frame>> {
    match self.receive_frame_with_status()? {
      ReceiveResult::Ok(frame) => Ok(Some(frame)),
      ReceiveResult::NeedMoreInput | ReceiveResult::EndOfStream => Ok(None),
    }
  }

  /// Decode a packet and return all available frames
  pub fn decode(&mut self, packet: Option<&Packet>) -> CodecResult<Vec<Frame>> {
    let mut frames = Vec::new();

    // Send packet
    if !self.send_packet(packet)? {
      // Decoder is full, drain first
      while let Some(frame) = self.receive_frame()? {
        frames.push(frame);
      }
      // Retry sending packet
      self.send_packet(packet)?;
    }

    // Receive all available frames
    while let Some(frame) = self.receive_frame()? {
      frames.push(frame);
    }

    tracing::debug!("decode: returning {} frames", frames.len());
    Ok(frames)
  }

  /// Flush the decoder
  ///
  /// Sends NULL packet to enter drain mode and receives all remaining frames.
  /// For decoders with B-frames, this ensures all reordered frames are output.
  ///
  /// FFmpeg drain protocol:
  /// 1. Send NULL packet with avcodec_send_packet(ctx, NULL) to enter drain mode
  /// 2. Keep calling avcodec_receive_frame() until AVERROR_EOF
  /// 3. AVERROR_EOF is the ONLY reliable signal that draining is complete
  pub fn flush_decoder(&mut self) -> CodecResult<Vec<Frame>> {
    tracing::debug!(target: "webcodecs", "flush_decoder: starting flush");
    let mut frames = Vec::new();

    // First, drain any already-decoded frames that are buffered
    while let Some(frame) = self.receive_frame()? {
      frames.push(frame);
    }

    // Send NULL packet to enter drain mode.
    // One NULL packet is sufficient - FFmpeg docs state that after sending NULL,
    // we should keep calling receive_frame() until AVERROR_EOF.
    let send_result = self.send_packet(None)?;
    tracing::debug!("flush_decoder: sent NULL packet, accepted={}", send_result);

    // Drain all remaining frames until we get EOF.
    // CRITICAL: Only exit on AVERROR_EOF, not on EAGAIN.
    // For B-frame content, the decoder buffers frames for reordering and only
    // outputs them all when it receives the drain signal (NULL packet).
    //
    // Safety: Track consecutive EAGAINs without progress to prevent infinite loops
    // from buggy decoders. Normal decoders should never return EAGAIN during drain.
    let mut consecutive_eagain = 0;
    const MAX_CONSECUTIVE_EAGAIN: u32 = 100;

    loop {
      match self.receive_frame_with_status()? {
        ReceiveResult::Ok(frame) => {
          frames.push(frame);
          consecutive_eagain = 0; // Reset on progress
        }
        ReceiveResult::NeedMoreInput => {
          consecutive_eagain += 1;
          if consecutive_eagain > MAX_CONSECUTIVE_EAGAIN {
            // This should never happen with a well-behaved decoder.
            // Log a warning and exit to prevent infinite loop.
            tracing::warn!(
              "flush_decoder: exceeded {} consecutive EAGAINs without progress, \
               decoder may be misbehaving (frames_so_far={})",
              MAX_CONSECUTIVE_EAGAIN,
              frames.len()
            );
            break;
          }
          // EAGAIN during drain mode is unusual but can happen with some decoders.
          // According to FFmpeg docs, we should continue calling receive_frame()
          // until we get EOF. The decoder will eventually return EOF when done.
          continue;
        }
        ReceiveResult::EndOfStream => {
          // True EOF - all frames have been output
          break;
        }
      }
    }

    tracing::debug!("flush_decoder: returning {} frames", frames.len());
    Ok(frames)
  }

  // ========================================================================
  // Utility
  // ========================================================================

  /// Flush internal codec buffers
  pub fn flush(&mut self) {
    unsafe { avcodec_flush_buffers(self.ptr.as_ptr()) }
  }

  /// Get raw pointer (for FFmpeg API calls)
  #[inline]
  pub fn as_ptr(&self) -> *const AVCodecContext {
    self.ptr.as_ptr()
  }

  /// Get mutable raw pointer
  #[inline]
  pub fn as_mut_ptr(&mut self) -> *mut AVCodecContext {
    self.ptr.as_ptr()
  }

  /// Get codec type
  #[inline]
  pub fn codec_type(&self) -> CodecType {
    self.codec_type
  }

  /// Get configured width
  pub fn width(&self) -> u32 {
    unsafe { ffctx_get_width(self.as_ptr()) as u32 }
  }

  /// Get configured height
  pub fn height(&self) -> u32 {
    unsafe { ffctx_get_height(self.as_ptr()) as u32 }
  }

  /// Get configured pixel format
  pub fn pixel_format(&self) -> AVPixelFormat {
    let fmt = unsafe { ffctx_get_pix_fmt(self.as_ptr()) };
    match fmt {
      0 => AVPixelFormat::Yuv420p,
      4 => AVPixelFormat::Yuv422p,
      5 => AVPixelFormat::Yuv444p,
      23 => AVPixelFormat::Nv12,
      26 => AVPixelFormat::Rgba,
      28 => AVPixelFormat::Bgra,
      _ => AVPixelFormat::None,
    }
  }

  /// Get configured sample rate (for audio)
  pub fn sample_rate(&self) -> u32 {
    unsafe { ffctx_get_sample_rate(self.as_ptr()) as u32 }
  }

  /// Get codec frame size (samples per frame for audio)
  pub fn frame_size(&self) -> u32 {
    unsafe { ffctx_get_frame_size(self.as_ptr()) as u32 }
  }

  /// Get codec extradata (e.g., SPS/PPS for H.264)
  pub fn extradata(&self) -> Option<&[u8]> {
    unsafe {
      let ptr = ffctx_get_extradata(self.as_ptr());
      let size = ffctx_get_extradata_size(self.as_ptr());
      if ptr.is_null() || size <= 0 {
        None
      } else {
        Some(std::slice::from_raw_parts(ptr, size as usize))
      }
    }
  }

  /// Get configured time base
  pub fn time_base(&self) -> AVRational {
    unsafe {
      let mut num: i32 = 0;
      let mut den: i32 = 0;
      ffctx_get_time_base(self.as_ptr(), &mut num, &mut den);
      AVRational::new(num, den)
    }
  }
}

impl Drop for CodecContext {
  fn drop(&mut self) {
    unsafe {
      // avcodec_free_context handles both closing the codec and freeing the context.
      // Do NOT call avcodec_close separately - it's deprecated and calling both
      // can cause issues with some codecs (e.g., libaom-av1).
      let mut ptr = self.ptr.as_ptr();
      avcodec_free_context(&mut ptr);
    }
  }
}

// CodecContext is NOT Sync - FFmpeg contexts are not thread-safe
unsafe impl Send for CodecContext {}

impl std::fmt::Debug for CodecContext {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("CodecContext")
      .field("type", &self.codec_type)
      .field("width", &self.width())
      .field("height", &self.height())
      .field("pixel_format", &self.pixel_format())
      .finish()
  }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Get software encoder name for an audio codec
pub fn get_audio_encoder_name(codec_id: AVCodecID) -> Option<&'static str> {
  match codec_id {
    AVCodecID::Aac => Some("aac"), // Native FFmpeg AAC or libfdk_aac if available
    AVCodecID::Opus => Some("libopus"),
    AVCodecID::Mp3 => Some("libmp3lame"),
    AVCodecID::Flac => Some("flac"),
    AVCodecID::Vorbis => Some("libvorbis"),
    AVCodecID::PcmS16le => None, // PCM doesn't need encoder
    AVCodecID::PcmS16be => None,
    AVCodecID::PcmF32le => None,
    AVCodecID::PcmF32be => None,
    AVCodecID::Ac3 => Some("ac3"),
    AVCodecID::Alac => Some("alac"),
    _ => None,
  }
}
