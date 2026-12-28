//! Safe wrapper around FFmpeg AVCodecContext
//!
//! Provides encoding and decoding functionality with RAII cleanup.

use crate::ffi::{
  self, AVCodec, AVCodecContext, AVCodecID, AVFrame, AVHWDeviceType, AVPixelFormat,
  accessors::{
    ffctx_get_extradata, ffctx_get_extradata_size, ffctx_get_frame_size, ffctx_get_has_b_frames,
    ffctx_get_opaque, ffctx_set_get_buffer, ffctx_set_has_b_frames, ffctx_set_height,
    ffctx_set_hw_device_ctx, ffctx_set_hw_frames_ctx, ffctx_set_pix_fmt, ffctx_set_thread_count,
    ffctx_set_thread_type, ffctx_set_width, ffframe_get_opaque,
  },
  avcodec::{
    RECEIVE_FRAME_SYNCHRONOUS, avcodec_alloc_context3, avcodec_default_get_buffer2,
    avcodec_find_decoder, avcodec_find_decoder_by_name, avcodec_find_encoder_by_name,
    avcodec_flush_buffers, avcodec_free_context, avcodec_open2, avcodec_receive_frame_flags,
    avcodec_receive_packet, avcodec_send_frame, avcodec_send_packet,
  },
  avutil::{av_opt_set_int, opt_flag},
  error::{AVERROR_EAGAIN, AVERROR_EOF, AVERROR_OPTION_NOT_FOUND},
  picture_buffer::ffframe_leave_pool,
};
use std::ffi::{CString, c_char, c_int, c_uint};
use std::ptr::NonNull;
use std::sync::Arc;

use parking_lot::Mutex;

use super::packet::data_size;
use super::{
  CodecError, CodecResult, DecoderConfig, Frame, HwDeviceContext, HwFrameContext, Packet,
};

/// What `avcodec_receive_frame_flags` gave
enum Received {
  Frame(Frame),
  /// The decoder needs more input first (EAGAIN).
  NeedMoreInput,
  /// The decoder is drained (EOF).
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
  /// `ptr` points to it, so it is shared and not boxed: a `Box` that moves with this may assume
  /// that nothing else refers to what is in it.
  started_pictures: Option<Arc<StartedPictures>>,
  codec: *const AVCodec,
}

impl CodecContext {
  /// An encoder by FFmpeg's name, for example "libx264" or "h264_videotoolbox"
  pub fn new_encoder_by_name(name: &str) -> CodecResult<Self> {
    Self::new_by_name(name, avcodec_find_encoder_by_name)
  }

  /// A decoder by FFmpeg's name, for example "libopus"
  pub fn new_decoder_by_name(name: &str) -> CodecResult<Self> {
    Self::new_by_name(name, avcodec_find_decoder_by_name)
  }

  fn new_by_name(
    name: &str,
    find: unsafe extern "C" fn(*const c_char) -> *const AVCodec,
  ) -> CodecResult<Self> {
    let not_found = || CodecError::CodecNotFound(name.to_string());
    let c_name = CString::new(name).map_err(|_| not_found())?;
    let codec = unsafe { find(c_name.as_ptr()) };
    if codec.is_null() {
      return Err(not_found());
    }
    Self::from_codec(codec)
  }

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
    Self::from_codec(codec)
  }

  /// The format of the frames that FFmpeg's native decoder gives on a device of the type. `None`
  /// when this build cannot decode the codec there.
  pub fn hw_decoder_format(codec_id: AVCodecID, hw: AVHWDeviceType) -> Option<c_int> {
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
    let device = HwDeviceContext::open_if_present(hw)?;
    let mut ctx = Self::from_codec(native_decoder(codec_id))?;
    ctx.set_hw_device(&device);
    unsafe { ffi::accessors::ffctx_set_hw_get_format(ctx.as_mut_ptr(), pix_fmt) };
    Ok(ctx)
  }

  fn from_codec(codec: *const AVCodec) -> CodecResult<Self> {
    let ptr = unsafe { avcodec_alloc_context3(codec) };
    NonNull::new(ptr)
      .map(|ptr| Self {
        ptr,
        started_pictures: None,
        codec,
      })
      .ok_or(CodecError::AllocationFailed("AVCodecContext"))
  }

  // ========================================================================
  // Configuration
  // ========================================================================

  /// Call it before `open()`.
  pub fn configure_decoder(&mut self, config: &DecoderConfig) -> CodecResult<()> {
    use ffi::accessors::{
      codec_flag, codec_flag2, ffctx_set_extradata, ffctx_set_flags, ffctx_set_flags2,
    };
    // OUTPUT_CORRUPT and SHOW_ALL: every chunk gives its frame, also one that FFmpeg thinks is
    // damaged or that comes before a recovery point.
    //
    // COPY_OPAQUE propagates packet opaque to output frames so callers can recover exact
    // chunk identity through B-frame reordering. All software decoders honor
    // it via ff_get_buffer — including hwaccel users like VideoToolbox,
    // whose frames are stamped before the hwaccel fills them. libdav1d does
    // it itself. Decoders that set frame props another way (cuvid,
    // mediacodec) may not, so callers must keep a pts-based fallback.
    let mut flags = codec_flag::OUTPUT_CORRUPT | codec_flag::COPY_OPAQUE;
    if config.low_latency {
      flags |= codec_flag::LOW_DELAY;
    }
    tracing::debug!(
      target: "webcodecs",
      "configure_decoder: thread_count={}, low_latency={}",
      config.thread_count,
      config.low_latency
    );

    let ctx = self.ptr.as_ptr();
    unsafe {
      ffctx_set_thread_count(ctx, config.thread_count as c_int);
      if config.thread_count == 1 {
        ffctx_set_thread_type(ctx, 0);
      }
      ffctx_set_flags(ctx, flags);
      ffctx_set_flags2(ctx, codec_flag2::SHOW_ALL);

      // Hardware decoders may need the size and the extradata before the first packet.
      if let Some(width) = config.width {
        ffctx_set_width(ctx, width as c_int);
      }
      if let Some(height) = config.height {
        ffctx_set_height(ctx, height as c_int);
      }
      if let Some(extradata) = &config.extradata {
        let size = data_size(extradata.len())?;
        ffi::check_error(ffctx_set_extradata(ctx, extradata.as_ptr(), size))?;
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
    let started = Arc::as_ptr(self.started_pictures.insert(Arc::default()));
    let started = started.cast_mut().cast();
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

  /// The device to encode or decode on. FFmpeg takes a reference to it.
  pub fn set_hw_device(&mut self, hw_device: &HwDeviceContext) {
    unsafe { ffctx_set_hw_device_ctx(self.ptr.as_ptr(), hw_device.as_ptr()) }
  }

  /// Makes an encoder take surfaces of the pool, to which FFmpeg takes a reference, instead of
  /// frames in memory. Call it before `open()`.
  pub fn set_hw_frames(&mut self, hw_frames: &HwFrameContext) {
    unsafe {
      // FFmpeg wants the format of the pool here too.
      ffctx_set_pix_fmt(self.ptr.as_ptr(), HwFrameContext::FORMAT.as_raw());
      ffctx_set_hw_frames_ctx(self.ptr.as_ptr(), hw_frames.as_ptr());
    }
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
      if !self.send_frame(frame)? {
        return Err(CodecError::InvalidState(
          "The encoder accepts no frame although its output was read".into(),
        ));
      }
    }

    // Receive all available packets
    while let Some(pkt) = self.receive_packet()? {
      packets.push(pkt);
    }

    Ok(packets)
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

  fn receive(&mut self, flags: c_uint) -> CodecResult<Received> {
    let mut frame = Frame::new()?;
    let ret = unsafe { avcodec_receive_frame_flags(self.ptr.as_ptr(), frame.as_mut_ptr(), flags) };
    match ret {
      AVERROR_EAGAIN => return Ok(Received::NeedMoreInput),
      AVERROR_EOF => return Ok(Received::EndOfStream),
      _ => ffi::check_error(ret)?,
    };
    ffi::check_error(unsafe { ffframe_leave_pool(frame.as_mut_ptr()) })?;
    tracing::debug!(
      "receive: got frame! pts={}, format={:?}",
      frame.pts(),
      frame.format()
    );
    Ok(Received::Frame(frame))
  }

  /// A decoded frame, `None` when the decoder needs more input first or is drained
  pub fn receive_frame(&mut self) -> CodecResult<Option<Frame>> {
    self.receive_with(0)
  }

  /// Like `receive_frame`, but does not leave a frame to a frame thread that works on it: waits for
  /// the next one. FFmpeg gives a frame out by itself only when all its threads are busy.
  pub fn wait_for_frame(&mut self) -> CodecResult<Option<Frame>> {
    self.receive_with(RECEIVE_FRAME_SYNCHRONOUS)
  }

  fn receive_with(&mut self, flags: c_uint) -> CodecResult<Option<Frame>> {
    match self.receive(flags)? {
      Received::Frame(frame) => Ok(Some(frame)),
      Received::NeedMoreInput | Received::EndOfStream => Ok(None),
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

  /// The frames that the decoder holds back, which ends the stream
  pub fn flush_decoder(&mut self) -> CodecResult<Vec<Frame>> {
    let mut frames = Vec::new();
    self.drain_into(&mut frames)?;
    Ok(frames)
  }

  /// Like `flush_decoder`, appending to `frames`, which keeps those that came out before an error.
  pub fn drain_into(&mut self, frames: &mut Vec<Frame>) -> CodecResult<()> {
    self.receive_available(frames)?;
    // Without a packet the decoder starts to drain.
    let accepted = self.send_packet(None)?;
    tracing::debug!("drain_into: sent NULL packet, accepted={accepted}");

    // Only EOF ends it. FFmpeg does not document EAGAIN here, so go on after one, but not for
    // ever with a decoder that gives nothing else.
    const MAX_CONSECUTIVE_EAGAIN: u32 = 100;
    let mut consecutive_eagain = 0;
    loop {
      match self.receive(0)? {
        Received::Frame(frame) => {
          frames.push(frame);
          consecutive_eagain = 0;
        }
        Received::NeedMoreInput if consecutive_eagain < MAX_CONSECUTIVE_EAGAIN => {
          consecutive_eagain += 1;
        }
        Received::NeedMoreInput => {
          tracing::warn!(
            "The decoder does not finish: {MAX_CONSECUTIVE_EAGAIN} times EAGAIN after {} frames",
            frames.len()
          );
          break;
        }
        Received::EndOfStream => break,
      }
    }
    tracing::debug!("drain_into: {} frames", frames.len());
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

  /// The sample rates the codec says it takes; empty when it does not say
  pub fn sample_rates(&self) -> &'static [c_int] {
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
}

impl Drop for CodecContext {
  fn drop(&mut self) {
    unsafe {
      // Closes the codec too
      let mut ptr = self.ptr.as_ptr();
      avcodec_free_context(&mut ptr);
    }
  }
}

// CodecContext is NOT Sync - FFmpeg contexts are not thread-safe
unsafe impl Send for CodecContext {}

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
