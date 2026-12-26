//! The memory of pictures (src/ffi/picture_buffer.c)

use std::os::raw::{c_int, c_void};

use super::types::AVFrame;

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

  /// With AddressSanitizer, copies a decoded frame out of the memory that the decoder uses again and
  /// again. ASan would not notice there that somebody still reads an earlier frame.
  pub fn ffframe_leave_pool(frame: *mut AVFrame) -> c_int;

  /// A block for a picture, aligned as by `av_malloc()`, or null
  pub fn ffpicture_map(size: usize) -> *mut u8;

  /// Gives back a block from `ffpicture_map()`.
  pub fn ffpicture_unmap(data: *mut u8, size: usize);
}
