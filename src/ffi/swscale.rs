//! libswscale function declarations
//!
//! Provides pixel format conversion and image scaling functionality.

use super::types::*;
use std::os::raw::c_int;

unsafe extern "C" {
  // ========================================================================
  // Context Management
  // ========================================================================

  /// Allocate and return an SwsContext
  ///
  /// # Arguments
  /// * `srcW` - Source width
  /// * `srcH` - Source height
  /// * `srcFormat` - Source pixel format
  /// * `dstW` - Destination width
  /// * `dstH` - Destination height
  /// * `dstFormat` - Destination pixel format
  /// * `flags` - Scaling algorithm flags (SWS_*)
  /// * `srcFilter` - Source filter (NULL for none)
  /// * `dstFilter` - Destination filter (NULL for none)
  /// * `param` - Extra parameters for scaling algorithm (NULL for defaults)
  pub fn sws_getContext(
    srcW: c_int,
    srcH: c_int,
    srcFormat: c_int,
    dstW: c_int,
    dstH: c_int,
    dstFormat: c_int,
    flags: c_int,
    srcFilter: *mut SwsFilter,
    dstFilter: *mut SwsFilter,
    param: *const f64,
  ) -> *mut SwsContext;

  /// Free the swscaler context
  pub fn sws_freeContext(swsContext: *mut SwsContext);

  // ========================================================================
  // Scaling Operations
  // ========================================================================

  /// Scale the image slice in srcSlice and put the resulting scaled
  /// slice in the image in dst
  ///
  /// # Arguments
  /// * `c` - The scaling context previously created with sws_getContext
  /// * `srcSlice` - Array of pointers to source plane data
  /// * `srcStride` - Array of source plane strides
  /// * `srcSliceY` - Position in source image of the slice to process
  /// * `srcSliceH` - Height of the source slice
  /// * `dst` - Array of pointers to destination plane data
  /// * `dstStride` - Array of destination plane strides
  ///
  /// # Returns
  /// Height of the output slice
  pub fn sws_scale(
    c: *mut SwsContext,
    srcSlice: *const *const u8,
    srcStride: *const c_int,
    srcSliceY: c_int,
    srcSliceH: c_int,
    dst: *const *mut u8,
    dstStride: *const c_int,
  ) -> c_int;

  // ========================================================================
  // Color
  // ========================================================================

  /// Set the YUV coefficients and sample ranges (0 limited, 1 full) of both sides
  pub fn sws_setColorspaceDetails(
    c: *mut SwsContext,
    inv_table: *const c_int,
    srcRange: c_int,
    table: *const c_int,
    dstRange: c_int,
    brightness: c_int,
    contrast: c_int,
    saturation: c_int,
  ) -> c_int;

  /// The coefficients for a SWS_CS_* color space
  pub fn sws_getCoefficients(colorspace: c_int) -> *const c_int;
}

// ============================================================================
// Opaque Filter Type
// ============================================================================

/// Opaque SwsFilter structure
#[repr(C)]
pub struct SwsFilter {
  _opaque: [u8; 0],
}

// ============================================================================
// Scaling Algorithm Flags
// ============================================================================

/// Bilinear scaling
pub const SWS_BILINEAR: c_int = 2;

// ============================================================================
// Color Space Coefficients
// ============================================================================

pub const SWS_CS_ITU709: c_int = 1;
pub const SWS_CS_FCC: c_int = 4;
pub const SWS_CS_SMPTE170M: c_int = 5;
pub const SWS_CS_SMPTE240M: c_int = 7;
pub const SWS_CS_BT2020: c_int = 9;
