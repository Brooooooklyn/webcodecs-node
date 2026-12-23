//! The memory of pictures: buffers of some megabytes that come and go with each frame, and are often
//! freed on another thread than the one that made them.
//!
//! glibc puts such buffers into its heaps, of which every few threads have one. Small blocks between
//! them soon keep them from being used again and from going back to the system: a program with five
//! pictures in 720p at a time grew to 2 GB. So the last buffers are kept here for the next pictures,
//! and the others go back to the system at once. The settings of the allocator belong to the
//! application and stay as they are.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::raw::c_int;
use std::ptr::NonNull;

use parking_lot::Mutex;

use crate::ffi::AVFrame;
use crate::ffi::picture_buffer::{ffframe_get_picture_buffer, ffpicture_map, ffpicture_unmap};

/// At most so many bytes wait for the next pictures: 20 in 1080p, 5 in 4K.
const MAX_KEPT_BYTES: usize = 64 << 20;

/// A picture that needs less is an ordinary block for the allocator.
const MIN_BYTES: usize = 256 << 10;

/// For all envs and threads of the process
static KEPT: Mutex<Kept> = Mutex::new(Kept::new());

struct Block {
  data: NonNull<u8>,
  size: usize,
}

// SAFETY: The block is plain memory with one owner.
unsafe impl Send for Block {}

impl Block {
  fn new(size: usize) -> Option<Self> {
    let data = NonNull::new(unsafe { ffpicture_map(size) })?;
    Some(Self { data, size })
  }

  fn into_raw(self) -> *mut u8 {
    std::mem::ManuallyDrop::new(self).data.as_ptr()
  }
}

impl Drop for Block {
  fn drop(&mut self) {
    unsafe { ffpicture_unmap(self.data.as_ptr(), self.size) }
  }
}

struct Kept {
  bytes: usize,
  /// The one that was used last at the end
  blocks: VecDeque<Block>,
}

impl Kept {
  const fn new() -> Self {
    Self {
      bytes: 0,
      blocks: VecDeque::new(),
    }
  }

  fn take(&mut self, size: usize) -> Option<Block> {
    let index = self.blocks.iter().rposition(|block| block.size == size)?;
    self.bytes -= size;
    self.blocks.remove(index)
  }

  /// Gives out what is too much, for the caller to free without the lock.
  fn put(&mut self, block: Block) -> Vec<Block> {
    if block.size > MAX_KEPT_BYTES {
      return vec![block];
    }
    self.bytes += block.size;
    self.blocks.push_back(block);
    let mut too_many = Vec::new();
    while self.bytes > MAX_KEPT_BYTES
      && let Some(oldest) = self.blocks.pop_front()
    {
      self.bytes -= oldest.size;
      too_many.push(oldest);
    }
    too_many
  }
}

unsafe extern "C" fn take(size: usize) -> *mut u8 {
  let kept = KEPT.lock().take(size);
  let block = kept.or_else(|| Block::new(size));
  block.map_or(std::ptr::null_mut(), Block::into_raw)
}

unsafe extern "C" fn release(size: *mut c_void, data: *mut u8) {
  if let Some(data) = NonNull::new(data) {
    let size = size as usize;
    let too_many = KEPT.lock().put(Block { data, size });
    drop(too_many);
  }
}

/// `av_frame_get_buffer()` for a picture. It holds what an earlier picture left in the memory.
///
/// # Safety
/// The frame is valid, has the size and format of a picture, and no buffer and line sizes.
pub(super) unsafe fn get_picture_buffer(frame: *mut AVFrame, align: c_int) -> c_int {
  unsafe { ffframe_get_picture_buffer(frame, align, MIN_BYTES, take, release) }
}

#[cfg(test)]
mod tests {
  use std::cell::Cell;

  use super::*;
  use crate::codec::Frame;
  use crate::ffi::accessors::{ffframe_set_format, ffframe_set_height, ffframe_set_width};
  use crate::ffi::avutil::av_frame_get_buffer;

  const ALIGN: usize = 32;

  thread_local! {
    static TAKEN: Cell<usize> = const { Cell::new(0) };
  }

  unsafe extern "C" fn counted(size: usize) -> *mut u8 {
    TAKEN.set(size);
    unsafe { take(size) }
  }

  fn empty_frame(width: i32, height: i32, format: i32) -> Frame {
    let mut frame = Frame::new().unwrap();
    unsafe {
      ffframe_set_width(frame.as_mut_ptr(), width);
      ffframe_set_height(frame.as_mut_ptr(), height);
      ffframe_set_format(frame.as_mut_ptr(), format);
    }
    frame
  }

  fn offsets(frame: &Frame) -> [Option<usize>; 4] {
    [0, 1, 2, 3].map(|plane| {
      let data = frame.data(plane);
      (!data.is_null()).then(|| data as usize - frame.data(0) as usize)
    })
  }

  #[test]
  fn pictures_of_every_format_are_laid_out_as_by_ffmpeg() {
    let mut formats = 0;
    for format in -1..400 {
      for (width, height) in [
        (1, 1),
        (33, 17),
        (640, 360),
        (1919, 1079),
        (0, 8),
        (1 << 30, 64),
      ] {
        let mut theirs = empty_frame(width, height, format);
        let mut ours = empty_frame(width, height, format);
        let (expected, result) = unsafe {
          (
            av_frame_get_buffer(theirs.as_mut_ptr(), ALIGN as i32),
            ffframe_get_picture_buffer(ours.as_mut_ptr(), ALIGN as i32, 0, counted, release),
          )
        };
        let name = format!("{width}x{height} in format {format}");
        assert_eq!(result, expected, "{name}");
        if result < 0 {
          continue;
        }
        formats += 1;
        let (offsets, least) = (offsets(&ours), offsets(&theirs));
        for plane in 0..4 {
          assert_eq!(ours.linesize(plane), theirs.linesize(plane), "{name}");
          // libavutil can be built with less room between the planes.
          assert_eq!(offsets[plane].is_some(), least[plane].is_some(), "{name}");
          assert!(offsets[plane] >= least[plane], "{name}");
          let Some(offset) = offsets[plane] else {
            continue;
          };
          assert!(
            plane == 0 || (ours.data(plane) as usize).is_multiple_of(ALIGN),
            "{name}"
          );
          let end = offset + ours.plane_len(plane).unwrap_or(0);
          assert!(
            end + 64 <= TAKEN.get(),
            "{name}: no room after plane {plane}"
          );
        }
      }
    }
    assert!(formats > 4 * 100, "{formats}");
  }

  #[test]
  fn the_last_block_of_a_size_is_taken_first() {
    let mut kept = Kept::new();
    let blocks = [1000, 1000, 2000].map(|size| Block::new(size).unwrap());
    let [_, second, third] = blocks.each_ref().map(|block| block.data);
    for block in blocks {
      assert!(kept.put(block).is_empty());
    }
    assert!(kept.take(1500).is_none());
    let taken = [1000, 2000].map(|size| kept.take(size).unwrap());
    assert_eq!(taken.each_ref().map(|block| block.data), [second, third]);
    assert_eq!((kept.bytes, kept.blocks.len()), (1000, 1));
  }

  #[test]
  fn the_oldest_blocks_go_when_there_are_too_many() {
    const MB: usize = 1 << 20;
    const NONE: [usize; 0] = [];
    let mut kept = Kept::new();
    let mut put = |size| -> Vec<usize> {
      let too_many = kept.put(Block::new(size).unwrap());
      too_many.iter().map(|block| block.size).collect()
    };
    assert_eq!(put(10 * MB), NONE);
    assert_eq!(put(20 * MB), NONE);
    assert_eq!(put(34 * MB), NONE);
    assert_eq!(put(65 * MB), [65 * MB], "never kept");
    assert_eq!(put(11 * MB), [10 * MB, 20 * MB]);
    assert_eq!(put(64 * MB), [34 * MB, 11 * MB]);
    assert_eq!((kept.bytes, kept.blocks.len()), (64 * MB, 1));
  }

  #[test]
  fn a_block_has_one_owner_at_a_time() {
    const SIZE: usize = 300_007;
    std::thread::scope(|scope| {
      for id in 0..8 {
        scope.spawn(move || {
          for _ in 0..500 {
            let data = unsafe { take(SIZE) };
            for at in [0, SIZE - 1] {
              unsafe { data.add(at).write_volatile(id) };
            }
            std::thread::yield_now();
            for at in [0, SIZE - 1] {
              assert_eq!(unsafe { data.add(at).read_volatile() }, id);
            }
            unsafe { release(SIZE as *mut c_void, data) };
          }
        });
      }
    });
  }
}
