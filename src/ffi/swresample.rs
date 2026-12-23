//! libswresample function declarations
//!
//! Provides audio resampling and format conversion functionality.
//! This is the audio equivalent of libswscale for video.

use super::types::*;
use std::os::raw::c_int;

unsafe extern "C" {
  // ========================================================================
  // Context Management
  // ========================================================================

  /// Free the given SwrContext and set the pointer to NULL
  pub fn swr_free(s: *mut *mut SwrContext);

  /// Initialize context after setting user parameters
  ///
  /// # Returns
  /// 0 on success, negative AVERROR code on failure
  pub fn swr_init(s: *mut SwrContext) -> c_int;

  /// Allocate and set options in one call (FFmpeg 5.1+)
  ///
  /// # Arguments
  /// * `ps` - Pointer to SwrContext pointer (will be allocated if NULL)
  /// * `out_ch_layout` - Output channel layout
  /// * `out_sample_fmt` - Output sample format
  /// * `out_sample_rate` - Output sample rate
  /// * `in_ch_layout` - Input channel layout
  /// * `in_sample_fmt` - Input sample format
  /// * `in_sample_rate` - Input sample rate
  /// * `log_offset` - Logging offset (usually 0)
  /// * `log_ctx` - Logging context (usually NULL)
  ///
  /// # Returns
  /// 0 on success, negative AVERROR code on failure
  #[allow(clippy::too_many_arguments)]
  pub fn swr_alloc_set_opts2(
    ps: *mut *mut SwrContext,
    out_ch_layout: *const AVChannelLayout,
    out_sample_fmt: c_int,
    out_sample_rate: c_int,
    in_ch_layout: *const AVChannelLayout,
    in_sample_fmt: c_int,
    in_sample_rate: c_int,
    log_offset: c_int,
    log_ctx: *mut std::ffi::c_void,
  ) -> c_int;

  /// Initialize a channel layout with a default layout for a given number of channels
  pub fn av_channel_layout_default(ch_layout: *mut AVChannelLayout, nb_channels: c_int);

  /// Initialize a native channel layout from its bitmask of channels
  pub fn av_channel_layout_from_mask(ch_layout: *mut AVChannelLayout, mask: u64) -> c_int;

  /// Free any allocated data in the channel layout and reset it
  pub fn av_channel_layout_uninit(channel_layout: *mut AVChannelLayout);

  // ========================================================================
  // Conversion Operations
  // ========================================================================

  /// Convert audio data
  ///
  /// # Arguments
  /// * `s` - SwrContext
  /// * `out` - Output buffers (one per channel for planar, one for interleaved)
  /// * `out_count` - Amount of space available for output in samples per channel
  /// * `in_` - Input buffers (one per channel for planar, one for interleaved)
  /// * `in_count` - Number of input samples available in one channel
  ///
  /// # Returns
  /// Number of samples output per channel, or negative AVERROR code on error
  ///
  /// # Notes
  /// - If out or in_count is 0, swr_convert will do nothing
  /// - in_count of 0 can be used for flushing remaining samples
  /// - out can be NULL to read buffered samples
  pub fn swr_convert(
    s: *mut SwrContext,
    out: *mut *mut u8,
    out_count: c_int,
    r#in: *const *const u8,
    in_count: c_int,
  ) -> c_int;

  // ========================================================================
  // Delay and Buffer Management
  // ========================================================================

  /// Get the number of samples needed for the next swr_convert call
  ///
  /// For accurate calculation, this needs the actual samples to be converted.
  ///
  /// # Arguments
  /// * `s` - SwrContext
  /// * `in_samples` - Number of input samples
  ///
  /// # Returns
  /// Upper bound on the number of output samples
  pub fn swr_get_out_samples(s: *const SwrContext, in_samples: c_int) -> c_int;

  /// Injects the specified number of silence samples
  ///
  /// # Arguments
  /// * `s` - SwrContext
  /// * `count` - Number of silence samples to inject
  ///
  /// # Returns
  /// Number of samples injected, or negative AVERROR on error
  pub fn swr_inject_silence(s: *mut SwrContext, count: c_int) -> c_int;

  /// Set the mixing matrix; only possible before `swr_init`
  ///
  /// # Arguments
  /// * `s` - SwrContext
  /// * `matrix` - `matrix[i + stride * o]` is the weight of input channel `i` in
  ///   output channel `o`
  /// * `stride` - Distance between two output channels
  ///
  /// # Returns
  /// 0 on success, negative AVERROR on error
  pub fn swr_set_matrix(s: *mut SwrContext, matrix: *const f64, stride: c_int) -> c_int;
}
