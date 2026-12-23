//! The part of libjxl's decoder API (jxl/decode.h, v0.11) that reads the structure of a JPEG XL
//! file. FFmpeg's libjxl decoder, linked from the same library, decodes the pixels.

use std::ffi::{c_int, c_void};

/// JxlDecoder, opaque
#[repr(C)]
pub struct JxlDecoder {
  _private: [u8; 0],
}

/// JxlDecoderStatus values, also the events to subscribe to
pub const JXL_DEC_SUCCESS: c_int = 0;
pub const JXL_DEC_NEED_MORE_INPUT: c_int = 2;
pub const JXL_DEC_BASIC_INFO: c_int = 0x40;
pub const JXL_DEC_FRAME: c_int = 0x400;

/// JxlBasicInfo (codestream_header.h)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JxlBasicInfo {
  pub have_container: c_int,
  pub xsize: u32,
  pub ysize: u32,
  /// bits_per_sample to have_preview
  _depth_and_light: [u32; 8],
  pub have_animation: c_int,
  /// orientation to preview
  _channels: [u32; 8],
  pub tps_numerator: u32,
  pub tps_denominator: u32,
  pub num_loops: u32,
  /// have_timecodes, intrinsic size, padding
  _rest: [u32; 28],
}

/// JxlFrameHeader (codestream_header.h)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JxlFrameHeader {
  pub duration: u32,
  _timecode: u32,
  _name_length: u32,
  pub is_last: c_int,
  _layer_info: [u32; 10],
}

const _: () = {
  assert!(size_of::<JxlBasicInfo>() == 204);
  assert!(size_of::<JxlFrameHeader>() == 56);
};

unsafe extern "C" {
  pub fn JxlDecoderCreate(memory_manager: *const c_void) -> *mut JxlDecoder;
  pub fn JxlDecoderDestroy(dec: *mut JxlDecoder);
  pub fn JxlDecoderSubscribeEvents(dec: *mut JxlDecoder, events: c_int) -> c_int;
  /// The decoder reads `data` until JxlDecoderReleaseInput
  pub fn JxlDecoderSetInput(dec: *mut JxlDecoder, data: *const u8, size: usize) -> c_int;
  /// Returns how many bytes of the input the decoder has not read
  pub fn JxlDecoderReleaseInput(dec: *mut JxlDecoder) -> usize;
  pub fn JxlDecoderProcessInput(dec: *mut JxlDecoder) -> c_int;
  pub fn JxlDecoderGetBasicInfo(dec: *const JxlDecoder, info: *mut JxlBasicInfo) -> c_int;
  pub fn JxlDecoderGetFrameHeader(dec: *const JxlDecoder, header: *mut JxlFrameHeader) -> c_int;
}
