//! The decoded frames that an ImageDecoder keeps

use crate::codec::Frame;
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::orientation::Orientation;
use std::collections::BTreeMap;
use std::sync::Arc;

/// How many bytes of frames a decoder keeps, unless a single frame takes more. A frame that was
/// dropped is decoded again.
const BUDGET: usize = 64 << 20;

/// What a frame takes at least, however few pixels it has
const LEAST_BYTES: usize = 4096;

/// A decoded frame, shared with the VideoFrames made from it, with the WebCodecs format that
/// describes it, its duration and how it is to be displayed
#[derive(Clone)]
pub(super) struct DecodedFrame {
  pub(super) frame: Arc<Frame>,
  pub(super) format: VideoPixelFormat,
  pub(super) duration: Option<i64>,
  pub(super) orientation: Orientation,
}

impl DecodedFrame {
  pub(super) fn new(frame: Frame, format: VideoPixelFormat, duration: Option<i64>) -> Self {
    Self {
      frame: Arc::new(frame),
      format,
      duration,
      orientation: Orientation::default(),
    }
  }

  pub(super) fn oriented(self, orientation: Orientation) -> Self {
    Self {
      orientation,
      ..self
    }
  }
}

struct Entry {
  frame: DecodedFrame,
  bytes: usize,
  used: u64,
}

/// Frames by index. Without room for a new one, those used longest ago go first.
pub(super) struct FrameCache {
  pub(super) budget: usize,
  entries: BTreeMap<usize, Entry>,
  /// The index of each entry by its `used`
  by_use: BTreeMap<u64, usize>,
  uses: u64,
  bytes: usize,
}

impl Default for FrameCache {
  fn default() -> Self {
    Self {
      budget: BUDGET,
      entries: BTreeMap::new(),
      by_use: BTreeMap::new(),
      uses: 0,
      bytes: 0,
    }
  }
}

impl FrameCache {
  pub(super) fn get(&mut self, index: usize) -> Option<DecodedFrame> {
    let entry = self.entries.get_mut(&index)?;
    self.by_use.remove(&entry.used);
    self.uses += 1;
    entry.used = self.uses;
    self.by_use.insert(entry.used, index);
    Some(entry.frame.clone())
  }

  /// Store a frame. `keep`: a frame that stays, however large it is.
  pub(super) fn insert(&mut self, index: usize, frame: DecodedFrame, keep: Option<usize>) {
    let bytes = frame.frame.byte_size().max(LEAST_BYTES);
    self.remove(index);
    self.uses += 1;
    self.by_use.insert(self.uses, index);
    self.bytes += bytes;
    let used = self.uses;
    self.entries.insert(index, Entry { frame, bytes, used });
    self.make_room(0, keep);
  }

  /// Drop frames until `bytes` more fit the budget, but not `keep`
  pub(super) fn make_room(&mut self, bytes: usize, keep: Option<usize>) {
    while self.bytes.saturating_add(bytes) > self.budget {
      let mut oldest = self.by_use.values().take(2).copied();
      let Some(index) = oldest.find(|&index| Some(index) != keep) else {
        break;
      };
      self.remove(index);
    }
  }

  /// How many bytes the frames take
  pub(super) fn bytes(&self) -> usize {
    self.bytes
  }

  fn remove(&mut self, index: usize) {
    if let Some(entry) = self.entries.remove(&index) {
      self.by_use.remove(&entry.used);
      self.bytes -= entry.bytes;
    }
  }

  #[cfg(test)]
  pub(super) fn indexes(&self) -> Vec<usize> {
    self.entries.keys().copied().collect()
  }
}

#[cfg(test)]
mod tests {
  use super::{BUDGET, DecodedFrame, FrameCache, LEAST_BYTES};
  use crate::codec::Frame;
  use crate::ffi::AVPixelFormat;
  use crate::webcodecs::VideoPixelFormat;

  /// A frame of `rows` rows of 1 KiB
  fn frame(rows: u32) -> DecodedFrame {
    let frame = Frame::new_video(256, rows, AVPixelFormat::Bgra).unwrap();
    DecodedFrame::new(frame, VideoPixelFormat::BGRA, None)
  }

  /// A cache with room for `frames` frames of 16 rows, and not for one more
  fn cache(frames: usize) -> FrameCache {
    let bytes = frame(16).frame.byte_size();
    FrameCache {
      budget: frames * bytes + bytes / 2,
      ..FrameCache::default()
    }
  }

  #[test]
  fn the_frames_used_longest_ago_go_first() {
    let mut cache = cache(4);
    for i in 0..4 {
      cache.insert(i, frame(16), None);
    }
    assert_eq!(cache.indexes(), [0, 1, 2, 3]);
    assert!(cache.get(0).is_some());
    cache.insert(4, frame(16), None);
    assert_eq!(cache.indexes(), [0, 2, 3, 4]);
    // the same frame again takes no more room
    cache.insert(4, frame(16), None);
    assert_eq!(cache.indexes(), [0, 2, 3, 4]);
    // frame 2 is the oldest one
    cache.insert(5, frame(16), Some(2));
    assert_eq!(cache.indexes(), [0, 2, 4, 5]);
    cache.make_room(cache.budget, Some(2));
    assert_eq!(cache.indexes(), [2]);
    cache.make_room(cache.budget, None);
    assert!(cache.indexes().is_empty());
    assert_eq!(cache.bytes, 0);
    assert!(cache.by_use.is_empty());
  }

  #[test]
  fn a_frame_larger_than_the_budget_stays_only_when_it_is_asked_to() {
    let mut cache = cache(1);
    cache.insert(0, frame(100), Some(0));
    assert_eq!(cache.indexes(), [0]);
    cache.insert(1, frame(100), Some(0));
    assert_eq!(cache.indexes(), [0]);
    cache.insert(1, frame(100), Some(1));
    assert_eq!(cache.indexes(), [1]);
    cache.insert(2, frame(16), None);
    assert_eq!(cache.indexes(), [2]);
  }

  #[test]
  fn small_frames_are_counted_with_what_they_cost() {
    let mut cache = cache(100);
    let count = cache.budget / LEAST_BYTES;
    let small = Frame::new_video(1, 1, AVPixelFormat::Bgra).unwrap();
    let small = DecodedFrame::new(small, VideoPixelFormat::BGRA, None);
    for i in 0..count + 10 {
      cache.insert(i, small.clone(), None);
    }
    assert_eq!(cache.entries.len(), count);
    assert_eq!(FrameCache::default().budget, BUDGET);
  }
}
