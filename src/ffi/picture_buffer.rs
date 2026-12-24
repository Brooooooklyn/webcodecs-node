//! The memory of pictures (src/ffi/picture_buffer.c)

use std::os::raw::{c_int, c_void};

use super::types::{AVCodecContext, AVFrame};

pub type TakeBlock = unsafe extern "C" fn(size: usize) -> *mut u8;
/// `size` is a number, not a pointer.
pub type ReleaseBlock = unsafe extern "C" fn(size: *mut c_void, data: *mut u8);

unsafe extern "C" {
  /// `av_frame_get_buffer()` for a picture without line sizes, with memory from `take`, aligned as by
  /// `av_malloc()`. `release` gets it back with its size, on any thread. A picture that needs less than
  /// `least` bytes is left to `av_frame_get_buffer()`.
  pub fn ffframe_get_picture_buffer(
    frame: *mut AVFrame,
    align: c_int,
    least: usize,
    take: TakeBlock,
    release: ReleaseBlock,
  ) -> c_int;

  /// `avcodec_default_get_buffer2()`: allocates the memory of a decoded picture. FFmpeg uses that of
  /// earlier pictures again, but not with AddressSanitizer, which would not notice then that somebody
  /// still reads the earlier one.
  pub fn ffpicture_get_decoder_buffer(
    context: *mut AVCodecContext,
    frame: *mut AVFrame,
    flags: c_int,
  ) -> c_int;

  /// With AddressSanitizer, makes a decoder allocate its pictures with that function.
  pub fn ffpicture_avoid_pools(context: *mut AVCodecContext);

  /// A block for a picture, aligned as by `av_malloc()`, or null
  pub fn ffpicture_map(size: usize) -> *mut u8;

  /// Gives back a block from `ffpicture_map()`.
  pub fn ffpicture_unmap(data: *mut u8, size: usize);
}
