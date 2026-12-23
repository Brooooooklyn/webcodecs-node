//! Safe wrapper around FFmpeg AVCodecContext
//!
//! Provides encoding and decoding functionality with RAII cleanup.

use crate::ffi::{
  self, AVCodec, AVCodecContext, AVCodecID, AVFrame, AVHWDeviceType, AVPixelFormat, AVRational,
  accessors::{
    ffctx_get_extradata, ffctx_get_extradata_size, ffctx_get_frame_size, ffctx_get_has_b_frames,
    ffctx_get_height, ffctx_get_opaque, ffctx_get_pix_fmt, ffctx_get_sample_rate,
    ffctx_get_time_base, ffctx_get_width, ffctx_set_get_buffer, ffctx_set_has_b_frames,
    ffctx_set_height, ffctx_set_hw_device_ctx, ffctx_set_hw_frames_ctx, ffctx_set_pix_fmt,
    ffctx_set_thread_count, ffctx_set_thread_type, ffctx_set_width, ffframe_get_opaque,
  },
  avcodec::{
    avcodec_alloc_context3, avcodec_default_get_buffer2, avcodec_find_decoder,
    avcodec_find_decoder_by_name, avcodec_find_encoder, avcodec_find_encoder_by_name,
    avcodec_flush_buffers, avcodec_free_context, avcodec_open2, avcodec_receive_frame,
    avcodec_receive_packet, avcodec_send_frame, avcodec_send_packet,
  },
  avutil::{av_opt_set_int, opt_flag},
  error::{AVERROR_EAGAIN, AVERROR_EOF, AVERROR_OPTION_NOT_FOUND},
};
use std::ffi::{CString, c_int};
use std::ptr::NonNull;

use parking_lot::Mutex;

use super::packet::data_size;
use super::{
  CodecError, CodecResult, DecoderConfig, Frame, HwDeviceContext, HwFrameContext, Packet,
};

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

/// The opaque values of the packets that a decoder allocated a picture for.
type StartedPictures = Mutex<Vec<u64>>;

/// avcodec_default_get_buffer2 that writes them down. FFmpeg calls it on its frame threads too.
unsafe extern "C" fn get_buffer(
  ctx: *mut AVCodecContext,
  frame: *mut AVFrame,
  flags: c_int,
) -> c_int {
  unsafe {
    let started = &*ffctx_get_opaque(ctx).cast::<StartedPictures>();
    started.lock().push(ffframe_get_opaque(frame) as u64);
    avcodec_default_get_buffer2(ctx, frame, flags)
  }
}

/// Safe wrapper around AVCodecContext
pub struct CodecContext {
  ptr: NonNull<AVCodecContext>,
  /// Boxed, because `ptr` points to it.
  started_pictures: Option<Box<StartedPictures>>,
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

  /// Create a new decoder context by codec name (e.g., "libopus")
  pub fn new_decoder_by_name(name: &str) -> CodecResult<Self> {
    let c_name =
      CString::new(name).map_err(|_| CodecError::InvalidConfig("Invalid codec name".into()))?;
    let codec = unsafe { ffi::avcodec::avcodec_find_decoder_by_name(c_name.as_ptr()) };
    if codec.is_null() {
      return Err(CodecError::CodecNotFound(name.to_string()));
    }
    Self::from_codec(codec, CodecType::Decoder)
  }

  // ========================================================================
  // Decoder Creation
  // ========================================================================

  /// A software decoder for the given codec. AV1 uses libdav1d when it is linked: it is faster
  /// than libaom, and it has a one-in, one-out mode. FFmpeg's own `av1` decoder needs hardware.
  pub fn new_decoder(codec_id: AVCodecID) -> CodecResult<Self> {
    let mut codec = std::ptr::null();
    if codec_id == AVCodecID::Av1 {
      codec = unsafe { avcodec_find_decoder_by_name(c"libdav1d".as_ptr()) };
    }
    if codec.is_null() {
      codec = unsafe { avcodec_find_decoder(codec_id.as_raw()) };
    }
    if codec.is_null() {
      return Err(CodecError::DecoderNotFound(codec_id));
    }
    Self::from_codec(codec, CodecType::Decoder)
  }

  /// The format of the frames that FFmpeg's native decoder gives on a device of the type. `None`
  /// when this build cannot decode the codec there.
  pub fn hw_decoder_format(codec_id: AVCodecID, hw: AVHWDeviceType) -> Option<std::ffi::c_int> {
    let codec = native_decoder(codec_id);
    let format = unsafe { ffi::accessors::ff_codec_get_hw_pix_fmt(codec, hw.as_raw()) };
    (format != AVPixelFormat::None.as_raw()).then_some(format)
  }

  /// A decoder that runs on a hardware device: FFmpeg's native decoder with that device attached.
  /// Fails when the decoder has no support for the device type or the device cannot be opened.
  pub fn new_hw_decoder(codec_id: AVCodecID, hw: AVHWDeviceType) -> CodecResult<Self> {
    let Some(pix_fmt) = Self::hw_decoder_format(codec_id, hw) else {
      return Err(CodecError::HardwareError(format!(
        "{codec_id:?} cannot be decoded with {hw:?}"
      )));
    };
    if !HwDeviceContext::is_present(hw) {
      return Err(CodecError::HardwareError(format!("No {hw:?} device")));
    }
    let device = HwDeviceContext::new(hw)?;
    let mut ctx = Self::from_codec(native_decoder(codec_id), CodecType::Decoder)?;
    ctx.set_hw_device(device);
    unsafe { ffi::accessors::ffctx_set_hw_get_format(ctx.as_mut_ptr(), pix_fmt) };
    Ok(ctx)
  }

  fn from_codec(codec: *const AVCodec, codec_type: CodecType) -> CodecResult<Self> {
    let ptr = unsafe { avcodec_alloc_context3(codec) };
    NonNull::new(ptr)
      .map(|ptr| Self {
        ptr,
        started_pictures: None,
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
      // whose frames are stamped before the hwaccel fills them. libdav1d does
      // it itself. Decoders that set frame props another way (cuvid,
      // mediacodec) may not, so callers must keep a pts-based fallback.
      flags |= ffi::accessors::codec_flag::COPY_OPAQUE;

      if flags != 0 {
        ffi::accessors::ffctx_set_flags(ctx, flags);
      }

      // Set flags2: SHOW_ALL ensures all frames are output including B-frames
      // that might otherwise be held back due to recovery state
      let flags2 = ffi::accessors::codec_flag2::SHOW_ALL;
      ffi::accessors::ffctx_set_flags2(ctx, flags2);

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
        let size = data_size(extradata.len())?;
        let ret = ffi::accessors::ffctx_set_extradata(ctx, extradata.as_ptr(), size);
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

  /// Frames the decoder holds back to put them in output order. FFmpeg raises it when the stream
  /// turns out to need more, never lowers it. With frame threads, call it before `open()`, which
  /// copies it to them.
  pub fn set_reorder_depth(&mut self, frames: u8) {
    unsafe { ffctx_set_has_b_frames(self.ptr.as_ptr(), i32::from(frames)) }
  }

  /// What `set_reorder_depth` set, or what FFmpeg raised it to since.
  pub fn reorder_depth(&self) -> i32 {
    unsafe { ffctx_get_has_b_frames(self.ptr.as_ptr()) }
  }

  /// Makes a software decoder tell which packets it starts a picture for. Call it before `open()`.
  pub fn track_pictures(&mut self) {
    let started = self.started_pictures.insert(Box::default());
    let started = std::ptr::from_ref(&**started).cast_mut().cast();
    unsafe { ffctx_set_get_buffer(self.ptr.as_ptr(), get_buffer, started) }
  }

  /// The opaque values of the packets that a picture was started for since the last call, after
  /// `track_pictures`. The one of the last packet may be missing as long as it is with a frame
  /// thread.
  pub fn take_started_pictures(&self) -> Option<Vec<u64>> {
    let started = self.started_pictures.as_ref()?;
    Some(std::mem::take(&mut *started.lock()))
  }

  /// AV1: how many frames libdav1d may decode at once, 0 to let it choose. It holds back as many,
  /// unless that is one. libaom has no such option: it gives every frame at once.
  pub fn set_max_frame_delay(&mut self, frames: u8) -> CodecResult<()> {
    let ret = unsafe {
      av_opt_set_int(
        self.ptr.as_ptr().cast(),
        c"max_frame_delay".as_ptr(),
        i64::from(frames),
        opt_flag::SEARCH_CHILDREN,
      )
    };
    if ret == AVERROR_OPTION_NOT_FOUND {
      return Ok(());
    }
    ffi::check_error(ret)?;
    Ok(())
  }

  /// A decoder fails for a picture that has more pixels.
  pub fn set_max_pixels(&mut self, pixels: u64) -> CodecResult<()> {
    let pixels = pixels.min(i64::MAX as u64) as i64;
    let ret =
      unsafe { av_opt_set_int(self.ptr.as_ptr().cast(), c"max_pixels".as_ptr(), pixels, 0) };
    ffi::check_error(ret)?;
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
    self.decode_into(packet, &mut frames)?;
    tracing::debug!("decode: returning {} frames", frames.len());
    Ok(frames)
  }

  /// Decode a packet and append all available frames. `frames` keeps those that came out before
  /// an error.
  pub fn decode_into(
    &mut self,
    packet: Option<&Packet>,
    frames: &mut Vec<Frame>,
  ) -> CodecResult<()> {
    if !self.send_packet(packet)? {
      // Decoder is full, drain first
      self.receive_available(frames)?;
      if !self.send_packet(packet)? {
        return Err(CodecError::InvalidState(
          "The decoder accepts no packet although its output was read".into(),
        ));
      }
    }
    self.receive_available(frames)
  }

  fn receive_available(&mut self, frames: &mut Vec<Frame>) -> CodecResult<()> {
    while let Some(frame) = self.receive_frame()? {
      frames.push(frame);
    }
    Ok(())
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
    let mut frames = Vec::new();
    self.drain_into(&mut frames)?;
    Ok(frames)
  }

  /// Like `flush_decoder`, appending to `frames`, which keeps those that came out before an error.
  pub fn drain_into(&mut self, frames: &mut Vec<Frame>) -> CodecResult<()> {
    tracing::debug!(target: "webcodecs", "flush_decoder: starting flush");

    // First, drain any already-decoded frames that are buffered
    self.receive_available(frames)?;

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
    Ok(())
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

  /// The sample rates the codec says it takes; empty when it does not say
  pub fn sample_rates(&self) -> &'static [std::ffi::c_int] {
    let mut rates = std::ptr::null();
    // SAFETY: the codec and its list are static
    unsafe {
      match ffi::accessors::ffcodec_get_sample_rates(self.codec, &mut rates) {
        0 => &[],
        count => std::slice::from_raw_parts(rates, count as usize),
      }
    }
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

/// FFmpeg's own decoder for a codec, the one its hardware acceleration plugs into. The registry
/// lists libdav1d and libaom before `av1`, so that one has to be asked for by name.
fn native_decoder(codec_id: AVCodecID) -> *const AVCodec {
  match codec_id {
    AVCodecID::Av1 => unsafe { avcodec_find_decoder_by_name(c"av1".as_ptr()) },
    _ => unsafe { avcodec_find_decoder(codec_id.as_raw()) },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_hardware_decoder_falls_back_to_the_best_software_format() {
    use AVPixelFormat as F;
    let choose = |offered: &[F]| {
      let offered: Vec<_> = offered
        .iter()
        .chain([&F::None])
        .map(|format| format.as_raw())
        .collect();
      F::from_raw(unsafe { ffi::accessors::ff_choose_format(offered.as_ptr(), F::Cuda.as_raw()) })
    };
    assert_eq!(choose(&[F::Vaapi, F::Cuda, F::Yuv420p]), F::Cuda);
    // The device refused the stream.
    assert_eq!(choose(&[F::Vaapi, F::Yuv420p]), F::Yuv420p);
    // HEVC with an alpha layer, which hardware would drop.
    let alpha = [F::Vaapi, F::Cuda, F::Yuva420p, F::Yuv420p];
    assert_eq!(choose(&alpha), F::Yuva420p);
    // No software at all
    assert_eq!(choose(&[F::Vaapi, F::Cuda]), F::Cuda);
    assert_eq!(choose(&[F::Vaapi]), F::None);
  }
}
