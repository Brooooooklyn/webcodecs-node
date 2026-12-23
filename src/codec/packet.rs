//! Safe wrapper around FFmpeg AVPacket
//!
//! Provides RAII-based memory management for encoded video data.

use crate::ffi::{
  self, AVPacket,
  accessors::{
    ffpkt_data, ffpkt_dts, ffpkt_duration, ffpkt_flags, ffpkt_pts, ffpkt_set_dts,
    ffpkt_set_duration, ffpkt_set_flags, ffpkt_set_opaque, ffpkt_set_pts, ffpkt_set_stream_index,
    ffpkt_size, ffpkt_stream_index,
  },
  avcodec::{
    av_new_packet, av_packet_alloc, av_packet_copy_props, av_packet_free, av_packet_get_side_data,
    av_packet_new_side_data, av_packet_ref, av_packet_unref,
  },
  pkt_flag, pkt_side_data_type,
};
use std::os::raw::c_int;
use std::ptr::NonNull;

use super::CodecError;

/// Safe wrapper around AVPacket with RAII cleanup
pub struct Packet {
  ptr: NonNull<AVPacket>,
}

impl Packet {
  /// Allocate a new empty packet
  pub fn new() -> Result<Self, CodecError> {
    let ptr = unsafe { av_packet_alloc() };
    NonNull::new(ptr)
      .map(|ptr| Self { ptr })
      .ok_or(CodecError::AllocationFailed("AVPacket"))
  }

  /// Create a Packet from a raw pointer (takes ownership)
  ///
  /// # Safety
  /// The pointer must be a valid AVPacket allocated by FFmpeg
  pub unsafe fn from_raw(ptr: *mut AVPacket) -> Option<Self> {
    NonNull::new(ptr).map(|ptr| Self { ptr })
  }

  /// Get the raw pointer (for FFmpeg API calls)
  #[inline]
  pub fn as_ptr(&self) -> *const AVPacket {
    self.ptr.as_ptr()
  }

  /// Get the mutable raw pointer (for FFmpeg API calls)
  #[inline]
  pub fn as_mut_ptr(&mut self) -> *mut AVPacket {
    self.ptr.as_ptr()
  }

  /// Consume the Packet and return the raw pointer
  /// The caller is responsible for freeing the packet
  pub fn into_raw(self) -> *mut AVPacket {
    let ptr = self.ptr.as_ptr();
    std::mem::forget(self);
    ptr
  }

  // ========================================================================
  // Data Access
  // ========================================================================

  /// Get pointer to packet data
  pub fn data(&self) -> *const u8 {
    unsafe { ffpkt_data(self.as_ptr()) }
  }

  /// Get packet data as a slice
  pub fn as_slice(&self) -> &[u8] {
    let ptr = self.data();
    let size = self.size();
    if ptr.is_null() || size == 0 {
      &[]
    } else {
      unsafe { std::slice::from_raw_parts(ptr, size as usize) }
    }
  }

  /// Get packet size in bytes
  #[inline]
  pub fn size(&self) -> i32 {
    unsafe { ffpkt_size(self.as_ptr()) }
  }

  /// Get stream index
  #[inline]
  pub fn stream_index(&self) -> i32 {
    unsafe { ffpkt_stream_index(self.as_ptr()) }
  }

  /// Set stream index
  #[inline]
  pub fn set_stream_index(&mut self, index: i32) {
    unsafe { ffpkt_set_stream_index(self.as_mut_ptr(), index) }
  }

  /// Check if packet has data
  #[inline]
  pub fn is_empty(&self) -> bool {
    self.size() == 0
  }

  // ========================================================================
  // Timestamps
  // ========================================================================

  /// Get presentation timestamp
  #[inline]
  pub fn pts(&self) -> i64 {
    unsafe { ffpkt_pts(self.as_ptr()) }
  }

  /// Set presentation timestamp
  #[inline]
  pub fn set_pts(&mut self, pts: i64) {
    unsafe { ffpkt_set_pts(self.as_mut_ptr(), pts) }
  }

  /// Get decoding timestamp
  #[inline]
  pub fn dts(&self) -> i64 {
    unsafe { ffpkt_dts(self.as_ptr()) }
  }

  /// Set decoding timestamp
  #[inline]
  pub fn set_dts(&mut self, dts: i64) {
    unsafe { ffpkt_set_dts(self.as_mut_ptr(), dts) }
  }

  /// Set opaque user data, propagated to decoded frames' `opaque` when the
  /// decoder context has AV_CODEC_FLAG_COPY_OPAQUE set. Used to carry chunk
  /// identity through decoder reordering.
  #[inline]
  pub fn set_opaque(&mut self, opaque: usize) {
    unsafe { ffpkt_set_opaque(self.as_mut_ptr(), opaque as *mut std::ffi::c_void) }
  }

  /// Get duration
  #[inline]
  pub fn duration(&self) -> i64 {
    unsafe { ffpkt_duration(self.as_ptr()) }
  }

  /// Set duration
  #[inline]
  pub fn set_duration(&mut self, duration: i64) {
    unsafe { ffpkt_set_duration(self.as_mut_ptr(), duration) }
  }

  // ========================================================================
  // Flags
  // ========================================================================

  /// Get packet flags
  #[inline]
  pub fn flags(&self) -> i32 {
    unsafe { ffpkt_flags(self.as_ptr()) }
  }

  /// Set packet flags
  #[inline]
  pub fn set_flags(&mut self, flags: i32) {
    unsafe { ffpkt_set_flags(self.as_mut_ptr(), flags) }
  }

  /// Check if this is a key frame packet
  #[inline]
  pub fn is_key(&self) -> bool {
    (self.flags() & pkt_flag::KEY) != 0
  }

  /// Check if packet is corrupted
  #[inline]
  pub fn is_corrupt(&self) -> bool {
    (self.flags() & pkt_flag::CORRUPT) != 0
  }

  // ========================================================================
  // Side Data
  // ========================================================================

  /// Get Matroska BlockAdditional side data (used for VP9 alpha)
  ///
  /// Returns the alpha channel data if present, or None otherwise.
  /// This is used for VP9 alpha encoded videos where the alpha channel
  /// is stored separately in WebM BlockAdditions.
  pub fn get_matroska_blockadditional(&self) -> Option<&[u8]> {
    self.side_data(pkt_side_data_type::AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL)
  }

  /// Get NEW_EXTRADATA side data (mid-stream description change)
  ///
  /// Demuxed packets carry the new codec description here when the
  /// bitstream parameter sets change between samples; muxers act on it to
  /// update the track description.
  pub fn new_extradata(&self) -> Option<&[u8]> {
    self.side_data(pkt_side_data_type::AV_PKT_DATA_NEW_EXTRADATA)
  }

  /// How many samples at the end of an audio packet are not to be heard
  pub fn end_padding(&self) -> u32 {
    // A u32 for the samples at the start comes before it
    let data = self.side_data(pkt_side_data_type::AV_PKT_DATA_SKIP_SAMPLES);
    let samples = data.and_then(|data| data.get(4..8)?.try_into().ok());
    samples.map_or(0, u32::from_le_bytes)
  }

  /// Let the whole audio packet be heard.
  pub fn clear_padding(&mut self) -> Result<(), CodecError> {
    self.set_side_data(pkt_side_data_type::AV_PKT_DATA_SKIP_SAMPLES, &[])
  }

  /// The side data of one kind, if there is any
  fn side_data(&self, kind: c_int) -> Option<&[u8]> {
    let mut size: usize = 0;
    let data = unsafe { av_packet_get_side_data(self.as_ptr(), kind, &mut size) };
    if data.is_null() || size == 0 {
      None
    } else {
      // SAFETY: FFmpeg says that there are `size` bytes, which live as long as the packet
      Some(unsafe { std::slice::from_raw_parts(data, size) })
    }
  }

  /// A value from the string metadata an encoder attached to the packet.
  pub fn string_metadata(&self, key: &str) -> Option<&str> {
    let data = self.side_data(pkt_side_data_type::AV_PKT_DATA_STRINGS_METADATA)?;
    let mut strings = data.split(|byte| *byte == 0);
    while let (Some(name), Some(value)) = (strings.next(), strings.next()) {
      if name == key.as_bytes() {
        return std::str::from_utf8(value).ok();
      }
    }
    None
  }

  /// Add Matroska BlockAdditional side data (used for VP9 alpha)
  ///
  /// This is used to attach alpha channel data to a packet for VP9 alpha.
  pub fn add_matroska_blockadditional(&mut self, data: &[u8]) -> Result<(), CodecError> {
    self.set_side_data(
      pkt_side_data_type::AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL,
      data,
    )
  }

  /// Say that the codec description changes to `extradata` with this packet, or with an empty one
  /// that it does not change
  pub fn set_new_extradata(&mut self, extradata: &[u8]) -> Result<(), CodecError> {
    self.set_side_data(pkt_side_data_type::AV_PKT_DATA_NEW_EXTRADATA, extradata)
  }

  /// Set the side data of one kind, in place of any that is there
  fn set_side_data(&mut self, kind: c_int, data: &[u8]) -> Result<(), CodecError> {
    let side_data = unsafe { av_packet_new_side_data(self.as_mut_ptr(), kind, data.len()) };
    if side_data.is_null() {
      return Err(CodecError::AllocationFailed("packet side data"));
    }
    // SAFETY: FFmpeg allocated `data.len()` bytes
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), side_data, data.len()) };
    Ok(())
  }

  // ========================================================================
  // Lifecycle
  // ========================================================================

  /// Unreference the packet data
  pub fn unref(&mut self) {
    unsafe { av_packet_unref(self.as_mut_ptr()) }
  }

  /// Create a shallow clone that shares the data buffer via FFmpeg's AVBufferRef.
  ///
  /// This uses `av_packet_ref()` to create a new AVPacket struct that references
  /// the same underlying data buffer with atomic reference counting.
  ///
  /// The new Packet can have its metadata freely modified (pts, dts, duration,
  /// stream_index, flags) without affecting the original, while sharing the
  /// actual encoded data (zero copy).
  ///
  /// # Thread Safety
  /// FFmpeg's AVBufferRef uses atomic reference counting:
  /// - Increment: `memory_order_relaxed` (safe for concurrent creation)
  /// - Decrement: `memory_order_acq_rel` (ensures visibility before free)
  ///
  /// The buffer is freed only when all references are dropped.
  ///
  /// # Performance
  /// This copies only ~100 bytes (AVPacket struct) vs potentially megabytes
  /// for a deep copy of the packet data.
  pub fn shallow_clone(&self) -> Result<Self, CodecError> {
    let new_packet = Self::new()?;
    let ret = unsafe { av_packet_ref(new_packet.ptr.as_ptr(), self.as_ptr()) };
    ffi::check_error(ret)?;
    Ok(new_packet)
  }

  /// This packet with other data: a copy with the same times, flags and side data
  pub fn with_data(&self, data: &[u8]) -> Result<Self, CodecError> {
    let mut packet = Self::new()?;
    packet.copy_data_from(data)?;
    ffi::check_error(unsafe { av_packet_copy_props(packet.as_mut_ptr(), self.as_ptr()) })?;
    Ok(packet)
  }

  /// Replaces the data by a copy of `data`, and all other fields by their defaults.
  pub fn copy_data_from(&mut self, data: &[u8]) -> Result<(), CodecError> {
    self.copy_parts_from(&[data])
  }

  /// Like `copy_data_from`, for data in several parts (the extents of an AVIF item): one
  /// buffer of their total size, the parts copied into it one after the other
  pub fn copy_parts_from(&mut self, parts: &[&[u8]]) -> Result<(), CodecError> {
    let size = parts
      .iter()
      .fold(0usize, |size, part| size.saturating_add(part.len()));
    let size = data_size(size)?;

    self.unref();
    let ret = unsafe { av_new_packet(self.as_mut_ptr(), size) };
    ffi::check_error(ret)?;

    let mut pkt_data = unsafe { ffpkt_data(self.as_ptr()) as *mut u8 };
    if !pkt_data.is_null() {
      for part in parts {
        // SAFETY: av_new_packet allocated `size` bytes, the sum of the part lengths, and
        // each part is copied after the ones before it.
        unsafe {
          std::ptr::copy_nonoverlapping(part.as_ptr(), pkt_data, part.len());
          pkt_data = pkt_data.add(part.len());
        }
      }
    }

    Ok(())
  }
}

/// The most bytes that a packet or extradata can have: FFmpeg counts them in an `int`, together
/// with the AV_INPUT_BUFFER_PADDING_SIZE it puts behind them.
pub const MAX_DATA_SIZE: usize = i32::MAX as usize - 64 - 1;

/// `size` as FFmpeg takes it.
pub(super) fn data_size(size: usize) -> Result<i32, CodecError> {
  let size = Some(size).filter(|&size| size <= MAX_DATA_SIZE);
  let size = size.and_then(|size| i32::try_from(size).ok());
  size.ok_or_else(|| {
    CodecError::InvalidConfig(format!(
      "Encoded data can have {MAX_DATA_SIZE} bytes at most"
    ))
  })
}

impl Drop for Packet {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      av_packet_free(&mut ptr);
    }
  }
}

// SAFETY: Packet can be safely sent between threads.
//
// Packet wraps *mut AVPacket with exclusive ownership (NonNull).
// The underlying data buffer uses FFmpeg's AVBufferRef with atomic reference counting:
// - Buffer refcount increment uses memory_order_relaxed
// - Buffer refcount decrement uses memory_order_acq_rel
// - Buffer is only freed when refcount reaches zero
//
// When a Packet is moved between threads:
// 1. Ownership transfer is atomic (Rust's move semantics)
// 2. If data is ref-counted (from encoder/demuxer), the buffer stays valid
// 3. The AVPacket struct itself (~100 bytes) is copied, not the data
//
// This enables zero-copy packet sharing via shallow_clone() across threads.
unsafe impl Send for Packet {}

impl std::fmt::Debug for Packet {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Packet")
      .field("size", &self.size())
      .field("pts", &self.pts())
      .field("dts", &self.dts())
      .field("is_key", &self.is_key())
      .finish()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_packet_allocation() {
    let pkt = Packet::new().unwrap();
    assert!(pkt.is_empty());
    assert_eq!(pkt.size(), 0);
  }

  #[test]
  fn test_packet_copy_parts() {
    let mut pkt = Packet::new().unwrap();
    pkt.copy_parts_from(&[b"ab", b"", b"cde", b"ab"]).unwrap();
    assert_eq!(pkt.as_slice(), b"abcdeab");
    pkt.copy_parts_from(&[]).unwrap();
    assert_eq!(pkt.size(), 0);
  }

  #[test]
  fn sizes_that_do_not_fit_are_errors() {
    assert_eq!(data_size(MAX_DATA_SIZE).unwrap(), 0x7fff_ffbe);
    for size in [MAX_DATA_SIZE + 1, 1 << 31, usize::MAX - 16, usize::MAX] {
      assert!(data_size(size).is_err(), "{size}");
    }
    // What av_new_packet takes, whatever it finds in memory
    let mut packet = Packet::new().unwrap();
    let too_large = MAX_DATA_SIZE as c_int + 1;
    let result = unsafe { av_new_packet(packet.as_mut_ptr(), too_large) };
    assert!(ffi::check_error(result).is_err());
  }
}
