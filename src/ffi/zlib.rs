//! The part of zlib that reads the ICC profile of a PNG. FFmpeg's PNG decoder needs zlib too, so it is
//! always linked.

use std::ffi::{c_int, c_ulong};

pub const Z_OK: c_int = 0;
pub const Z_BUF_ERROR: c_int = -5;

unsafe extern "C" {
  /// Decompress a whole zlib stream into `dest`, which has room for `dest_len` bytes. `dest_len`
  /// becomes the size of the data. Returns `Z_BUF_ERROR` when that is more than the room, or when the
  /// stream ends early.
  pub fn uncompress(
    dest: *mut u8,
    dest_len: *mut c_ulong,
    source: *const u8,
    source_len: c_ulong,
  ) -> c_int;
}
