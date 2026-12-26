//! libavutil function declarations
//!
//! Provides utility functions for memory, frames, and general helpers.

use super::types::*;
use std::os::raw::{c_char, c_int, c_uint, c_void};

unsafe extern "C" {
  // ========================================================================
  // Frame Management
  // ========================================================================

  /// Allocate an AVFrame and set its fields to default values
  pub fn av_frame_alloc() -> *mut AVFrame;

  /// Free the frame and any dynamically allocated objects in it
  pub fn av_frame_free(frame: *mut *mut AVFrame);

  /// Set up a new reference to the data described by the frame
  pub fn av_frame_ref(dst: *mut AVFrame, src: *const AVFrame) -> c_int;

  /// Allocate new buffers for video data based on frame format/dimensions
  ///
  /// # Arguments
  /// * `frame` - Frame with format, width, height set
  /// * `align` - Buffer size alignment (0 for default, 32 recommended for SIMD)
  pub fn av_frame_get_buffer(frame: *mut AVFrame, align: c_int) -> c_int;

  /// Ensure the frame is writable, copying data if needed
  pub fn av_frame_make_writable(frame: *mut AVFrame) -> c_int;

  /// Whether nobody else refers to the buffers of the frame
  pub fn av_frame_is_writable(frame: *mut AVFrame) -> c_int;

  /// Copy frame data from src to dst
  pub fn av_frame_copy(dst: *mut AVFrame, src: *const AVFrame) -> c_int;

  /// Copy only "metadata" fields from src to dst (pts, duration, etc)
  pub fn av_frame_copy_props(dst: *mut AVFrame, src: *const AVFrame) -> c_int;

  /// Crop the frame according to its crop fields, and clear them
  pub fn av_frame_apply_cropping(frame: *mut AVFrame, flags: c_int) -> c_int;

  // ========================================================================
  // Memory Allocation
  // ========================================================================

  /// Allocate a memory block with alignment suitable for all memory accesses
  pub fn av_malloc(size: usize) -> *mut c_void;

  /// Free a memory block which has been allocated with av_malloc
  pub fn av_free(ptr: *mut c_void);

  // ========================================================================
  // Buffer Reference Management
  // ========================================================================

  /// Free a given reference and automatically free the buffer if no more refs
  pub fn av_buffer_unref(buf: *mut *mut AVBufferRef);

  // ========================================================================
  // Image Utilities
  // ========================================================================

  /// Get the required buffer size for an image with given dimensions and format
  ///
  /// # Arguments
  /// * `pix_fmt` - Pixel format
  /// * `width` - Image width
  /// * `height` - Image height
  /// * `align` - Line size alignment (typically 1)
  #[cfg(test)]
  pub fn av_image_get_buffer_size(
    pix_fmt: c_int,
    width: c_int,
    height: c_int,
    align: c_int,
  ) -> c_int;

  /// The bytes that a row of `plane` takes, without padding: 0 when the format has no such plane,
  /// negative when it has no planes at all (a hardware surface)
  pub fn av_image_get_linesize(pix_fmt: c_int, width: c_int, plane: c_int) -> c_int;

  /// Copy image data to a buffer
  #[cfg(test)]
  pub fn av_image_copy_to_buffer(
    dst: *mut u8,
    dst_size: c_int,
    src_data: *const *const u8,
    src_linesizes: *const c_int,
    pix_fmt: c_int,
    width: c_int,
    height: c_int,
    align: c_int,
  ) -> c_int;

  /// Check if the given dimension of an image is valid: 0 if so, a negative AVERROR if not.
  /// av_frame_get_buffer fails a video frame that this check rejects.
  pub fn av_image_check_size(
    w: c_uint,
    h: c_uint,
    log_offset: c_int,
    log_ctx: *mut c_void,
  ) -> c_int;

  // ========================================================================
  // Error Handling
  // ========================================================================

  /// Put a description of the AVERROR code errnum in errbuf
  ///
  /// # Arguments
  /// * `errnum` - Error code to describe
  /// * `errbuf` - Buffer to put description in
  /// * `errbuf_size` - Size of errbuf
  ///
  /// # Returns
  /// 0 on success, negative if truncated
  pub fn av_strerror(errnum: c_int, errbuf: *mut c_char, errbuf_size: usize) -> c_int;

  /// The version, with a suffix that the build chose
  pub fn av_version_info() -> *const c_char;

  // ========================================================================
  // Time/Timestamp Utilities
  // ========================================================================

  /// Rescale a 64-bit integer by 2 rational numbers
  pub fn av_rescale_q(a: i64, bq: AVRational, cq: AVRational) -> i64;

  /// Reduce a fraction to one whose parts are `max` at most. Returns whether that was exact.
  pub fn av_reduce(dst_num: *mut c_int, dst_den: *mut c_int, num: i64, den: i64, max: i64)
  -> c_int;

  // ========================================================================
  // Pixel Formats
  // ========================================================================

  /// Look up a pixel format by name (e.g. "gbrp"); AV_PIX_FMT_NONE (-1) when unknown
  #[cfg(test)]
  pub fn av_get_pix_fmt(name: *const c_char) -> c_int;

  // ========================================================================
  // Logging
  // ========================================================================

  /// Set the logging level
  pub fn av_log_set_level(level: c_int);

  /// Get the current logging level
  pub fn av_log_get_level() -> c_int;

  /// Set custom log callback
  ///
  /// The callback receives:
  /// - ptr: the AVClass context (can be null)
  /// - level: log level (AV_LOG_* constants)
  /// - fmt: printf-style format string
  /// - vl: va_list arguments
  ///
  /// Set to null to restore the default FFmpeg log handler
  pub fn av_log_set_callback(
    callback: Option<
      unsafe extern "C" fn(ptr: *mut c_void, level: c_int, fmt: *const c_char, vl: *mut c_void),
    >,
  );

  /// Format a log message using FFmpeg's internal formatter
  /// This is the safe way to handle va_list from the log callback
  ///
  /// Returns the number of characters written (excluding null terminator)
  /// or a negative error code
  pub fn av_log_format_line2(
    ptr: *mut c_void,
    level: c_int,
    fmt: *const c_char,
    vl: *mut c_void,
    line: *mut c_char,
    line_size: c_int,
    print_prefix: *mut c_int,
  ) -> c_int;

  // ========================================================================
  // Option Setting (av_opt_set family)
  // ========================================================================

  /// Set an option by string value
  ///
  /// # Safety
  /// - `obj` must be a valid pointer to an AVClass-based object (e.g., AVCodecContext)
  /// - `name` must be a valid null-terminated C string
  /// - `val` must be a valid null-terminated C string
  pub fn av_opt_set(
    obj: *mut c_void,
    name: *const c_char,
    val: *const c_char,
    search_flags: c_int,
  ) -> c_int;

  /// Set an option by integer value
  ///
  /// # Safety
  /// - `obj` must be a valid pointer to an AVClass-based object
  /// - `name` must be a valid null-terminated C string
  pub fn av_opt_set_int(
    obj: *mut c_void,
    name: *const c_char,
    val: i64,
    search_flags: c_int,
  ) -> c_int;

  /// Set an option by double value
  ///
  /// # Safety
  /// - `obj` must be a valid pointer to an AVClass-based object
  /// - `name` must be a valid null-terminated C string
  pub fn av_opt_set_double(
    obj: *mut c_void,
    name: *const c_char,
    val: f64,
    search_flags: c_int,
  ) -> c_int;

  /// Look up an option by name; NULL when `obj` (or a child, with
  /// SEARCH_CHILDREN) has none
  ///
  /// # Safety
  /// - `obj` must be a valid pointer to an AVClass-based object
  /// - `name` must be a valid null-terminated C string, `unit` one or NULL
  pub fn av_opt_find(
    obj: *mut c_void,
    name: *const c_char,
    unit: *const c_char,
    opt_flags: c_int,
    search_flags: c_int,
  ) -> *const c_void;
}

// ============================================================================
// Logging Levels
// ============================================================================

pub mod log_level {
  use std::os::raw::c_int;

  pub const FATAL: c_int = 8;
  pub const ERROR: c_int = 16;
  pub const WARNING: c_int = 24;
  pub const INFO: c_int = 32;
  pub const VERBOSE: c_int = 40;
  pub const TRACE: c_int = 56;
}

/// Whether FFmpeg was built with the patches of `tools/build-ffmpeg`, for what they change in the
/// decoders. The encoders have options that tell more.
pub fn is_patched_ffmpeg() -> bool {
  let version = unsafe { std::ffi::CStr::from_ptr(av_version_info()) };
  version.to_bytes().ends_with(b"-webcodecs-node")
}

/// The value of the pixel format that FFmpeg calls `name`, also of one that `AVPixelFormat` does not
/// list
#[cfg(test)]
pub fn pix_fmt_named(name: &str) -> c_int {
  let name = std::ffi::CString::new(name).unwrap();
  unsafe { av_get_pix_fmt(name.as_ptr()) }
}

// ============================================================================
// Option Search Flags (for av_opt_set family)
// ============================================================================

pub mod opt_flag {
  use std::os::raw::c_int;

  /// Search in possible children of the object first
  pub const SEARCH_CHILDREN: c_int = 1;
}
