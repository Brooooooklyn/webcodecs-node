//! Hardware acceleration function declarations
//!
//! Provides hardware device context management for VideoToolbox, CUDA, VAAPI, etc.

use super::types::*;
use std::os::raw::{c_char, c_int};

unsafe extern "C" {
  // ========================================================================
  // Hardware Device Context
  // ========================================================================

  /// Create a hardware device context for the specified type
  ///
  /// # Arguments
  /// * `device_ctx` - On success, pointer to the created context
  /// * `type_` - Hardware device type
  /// * `device` - Device name (e.g., "/dev/dri/renderD128" for VAAPI, NULL for default)
  /// * `opts` - Options dictionary (can be NULL)
  /// * `flags` - Currently unused, should be 0
  ///
  /// # Returns
  /// 0 on success, negative AVERROR on failure
  pub fn av_hwdevice_ctx_create(
    device_ctx: *mut *mut AVBufferRef,
    type_: c_int,
    device: *const c_char,
    opts: *mut AVDictionary,
    flags: c_int,
  ) -> c_int;

  /// Iterate over supported device types
  ///
  /// # Arguments
  /// * `prev` - Previous type (AV_HWDEVICE_TYPE_NONE to start)
  ///
  /// # Returns
  /// Next type, or AV_HWDEVICE_TYPE_NONE when done
  #[cfg(test)]
  pub fn av_hwdevice_iterate_types(prev: c_int) -> c_int;

  /// Get the string name of a hardware device type
  pub fn av_hwdevice_get_type_name(type_: c_int) -> *const c_char;

  // ========================================================================
  // Hardware Frames Context
  // ========================================================================

  /// Allocate a hardware frames context for a given device
  ///
  /// # Arguments
  /// * `device_ctx` - Reference to the device context
  ///
  /// # Returns
  /// Newly created hardware frames context, or NULL on failure
  pub fn av_hwframe_ctx_alloc(device_ctx: *mut AVBufferRef) -> *mut AVBufferRef;

  /// Finalize the hardware frames context before use
  pub fn av_hwframe_ctx_init(ref_: *mut AVBufferRef) -> c_int;

  /// Allocate a new frame from the hardware frames pool
  ///
  /// # Arguments
  /// * `hwframe_ctx` - Reference to the frames context
  /// * `frame` - Empty frame to fill with hardware reference
  /// * `flags` - Currently unused, should be 0
  pub fn av_hwframe_get_buffer(
    hwframe_ctx: *mut AVBufferRef,
    frame: *mut AVFrame,
    flags: c_int,
  ) -> c_int;

  /// Copy data between hardware and software frames
  ///
  /// # Arguments
  /// * `dst` - Destination frame
  /// * `src` - Source frame
  /// * `flags` - Currently unused, should be 0
  ///
  /// If src is HW frame and dst is SW frame: download
  /// If src is SW frame and dst is HW frame: upload
  pub fn av_hwframe_transfer_data(dst: *mut AVFrame, src: *const AVFrame, flags: c_int) -> c_int;
}
