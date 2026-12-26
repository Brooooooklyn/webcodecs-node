//! Makes x264 follow the clock and new bit rates.
//!
//! x264 divides the bit rate by the frame rate it was opened with, and never looks at the times
//! of the frames. But an encoder that was opened with a peak equal to its bit rate takes new
//! rates between any two frames, without a key frame. So every frame gets the bits of the time
//! it really covers, written as the rate that leads to them.
//!
//! A rate that changes would still take long to arrive. x264 finds its quantizer from the bits
//! it wanted to spend, faded out over four times its buffer. When the target changes, that sum
//! is lifted to what it would be if the new target had always been there, and the buffer starts
//! over partly filled. One frame cannot always lift it all the way: see `most_of_buffer()`.

use super::timeline::{Slot, is_close};

/// x264 clips rates and buffers to this.
pub const MOST_BITS: f64 = 2e9;

/// How full the buffer is after a change. Below half, x264 saves bits until it is there. This is
/// where that saving and the bits in the buffer cancel out over the next second.
const FILL_AFTER_CHANGE: f64 = 0.3;

/// How long the first picture after a change may take to send, in seconds, if that does not spoil it.
const FIRST_PICTURE: f64 = 0.125;

/// The bit rate and the buffer size to set for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRate {
  pub bit_rate: i64,
  pub buffer_size: i32,
}

/// A copy of the state that decides how x264 reacts to a change.
#[derive(Debug)]
pub struct X264Rate {
  /// Frames per second that x264 counts with.
  frames_per_second: f64,
  /// The target the state belongs to.
  bit_rate: f64,
  usual_duration: i64,
  /// x264's `wanted_bits_window`, and the frames and seconds in it.
  wanted_bits: f64,
  frames: f64,
  seconds: f64,
  changing: bool,
  /// The most that can be in the buffer. How much of it the packets took is not known here.
  buffered: f64,
}

impl X264Rate {
  pub fn new(frames_per_second: f64, bit_rate: u32) -> Self {
    Self {
      frames_per_second,
      bit_rate: f64::from(bit_rate),
      usual_duration: 0,
      wanted_bits: 0.0,
      frames: 0.0,
      seconds: 0.0,
      changing: false,
      buffered: f64::INFINITY,
    }
  }

  /// What to set for the frame in `slot`. `buffer` is in seconds.
  pub fn next(&mut self, bit_rate: u32, buffer: f64, slot: Slot) -> FrameRate {
    let bit_rate = f64::from(bit_rate);
    if bit_rate != self.bit_rate {
      self.bit_rate = bit_rate;
      self.changing = true;
    }
    if !is_close(self.usual_duration, slot.usual_duration) {
      self.changing |= self.usual_duration != 0;
      self.usual_duration = slot.usual_duration;
      // As if these frames had come at the new pace.
      self.seconds = self.frames * slot.usual_duration as f64 / 1e6;
    }

    let seconds = slot.duration as f64 / 1e6;
    let mut bits = bit_rate * seconds;
    let mut buffer_size = bit_rate * buffer;
    if self.changing {
      let missing = bit_rate * self.seconds - self.wanted_bits;
      if missing > bits / 10.0 {
        // What does not fit is still missing at the next frame.
        bits = (bits + missing).min(self.most_of_buffer(bit_rate) * self.buffered);
      } else {
        buffer_size *= FILL_AFTER_CHANGE;
        self.changing = false;
      }
    }
    // A buffer that a single frame fills switches x264 to another algorithm.
    bits = bits.min(MOST_BITS / self.frames_per_second.max(1.25));
    buffer_size = buffer_size.max(1.25 * bits).min(MOST_BITS);

    self.buffered = (self.buffered + bits).min(buffer_size);
    let kept = 1.0 - 0.25 * bits / buffer_size;
    self.wanted_bits = (self.wanted_bits + bits) * kept;
    self.seconds = (self.seconds + seconds) * kept;
    self.frames = (self.frames + 1.0) * kept;
    let kbps = (bits * self.frames_per_second / 1e3).round().max(1.0);
    FrameRate {
      bit_rate: kbps as i64 * 1000,
      buffer_size: buffer_size.max(1000.0) as i32,
    }
  }

  /// The most bits for a frame during a change, relative to what is in the buffer. x264 keeps the
  /// frame below that, less up to a quarter of the frame's own bits. With four times as many or more
  /// nothing is left, and the picture gets the coarsest quantizer.
  ///
  /// With three times as many this can still happen to single slices, because the threads that code
  /// them do not know in time how much the others take. After a small rise that is all the new rate
  /// has time for. After a large one, twice as many are soon sent as well.
  fn most_of_buffer(&self, bit_rate: f64) -> f64 {
    let left = FIRST_PICTURE * bit_rate / self.buffered;
    (4.0 * (1.0 - left)).clamp(2.0, 3.0)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const FRAME: i64 = 33_333;

  fn slot(duration: i64, usual_duration: i64) -> Slot {
    Slot {
      position: 0,
      duration,
      usual_duration,
    }
  }

  /// The rate and the buffer for each of `frames` frames.
  fn run(rate: &mut X264Rate, bit_rate: u32, duration: i64, frames: usize) -> Vec<FrameRate> {
    let next = |_| rate.next(bit_rate, 1.0, slot(duration, duration));
    (0..frames).map(next).collect()
  }

  #[test]
  fn frames_get_the_bits_of_their_time() {
    let mut rate = X264Rate::new(30.0, 1_000_000);
    let steady = run(&mut rate, 1_000_000, FRAME, 100);
    assert!(
      steady
        .iter()
        .all(|frame| (frame.bit_rate, frame.buffer_size) == (1_000_000, 1_000_000))
    );
    // Three times the time, given as three times the rate.
    let slow = rate.next(1_000_000, 1.0, slot(100_000, FRAME));
    assert_eq!(slow.bit_rate, 3_000_000);
  }

  #[test]
  fn x264_wants_the_new_rate_at_once() {
    for (old, new) in [(1_000_000, 4_000_000), (4_000_000, 1_000_000)] {
      let mut rate = X264Rate::new(30.0, old);
      run(&mut rate, old, FRAME, 200);
      let frames = run(&mut rate, new, FRAME, 30);
      let kept: Vec<_> = frames
        .iter()
        .filter(|f| f.buffer_size < new as i32)
        .collect();
      assert_eq!(kept.len(), 1, "the buffer starts over once");
      assert_eq!(frames[29].bit_rate, i64::from(new));
      if new > old {
        assert!(frames[0].bit_rate > 10 * i64::from(new));
        let wanted = rate.wanted_bits / rate.seconds;
        assert!((wanted / f64::from(new) - 1.0).abs() < 0.05, "{wanted}");
      }
    }
  }

  #[test]
  fn another_pace_counts_as_another_rate() {
    let mut rate = X264Rate::new(30.0, 1_000_000);
    run(&mut rate, 1_000_000, FRAME, 200);
    let slower = run(&mut rate, 1_000_000, 100_000, 30);
    assert!(slower[0].bit_rate > 10_000_000);
    assert_eq!(slower[29].bit_rate, 3_000_000);
    let wanted = rate.wanted_bits / rate.seconds;
    assert!((wanted / 1e6 - 1.0).abs() < 0.05, "{wanted}");
  }

  #[test]
  fn a_change_takes_no_more_than_three_buffers_at_once() {
    let slide = 1_000_000;
    for (new, duration) in [(3_000_000, FRAME), (300_000, slide), (3_000_000, slide)] {
      let mut rate = X264Rate::new(30.0, 300_000);
      let before = run(&mut rate, 300_000, FRAME, 200);
      let after = run(&mut rate, new, duration, 60);
      let frames = [&before[199..], &after].concat();
      for pair in frames.windows(2) {
        let bits = pair[1].bit_rate as f64 / 30.0;
        assert!(bits <= 3.01 * f64::from(pair[0].buffer_size), "{pair:?}");
      }
      let wanted = rate.wanted_bits / rate.seconds;
      assert!((wanted / f64::from(new) - 1.0).abs() < 0.05, "{wanted}");
    }
  }

  #[test]
  fn a_larger_rise_leaves_more_of_the_buffer_to_its_first_picture() {
    for (new, most) in [(600_000, 3.0), (3_000_000, 2.0), (9_000_000, 2.0)] {
      let mut rate = X264Rate::new(30.0, 300_000);
      let before = run(&mut rate, 300_000, FRAME, 200)[199];
      let first = run(&mut rate, new, FRAME, 1)[0];
      let bits = first.bit_rate as f64 / 30.0 / f64::from(before.buffer_size);
      assert!((bits - most).abs() < 0.01, "{new}: {bits}");
    }
  }

  #[test]
  fn no_rate_leaves_the_range_of_x264() {
    for (frames_per_second, duration) in [(0.1, 10_000_000), (1e9, 1_000), (30.0, 10_000_000)] {
      for bit_rate in [1_000, i32::MAX as u32 / 2] {
        let mut rate = X264Rate::new(frames_per_second, 1_000);
        for frame in run(&mut rate, bit_rate, duration, 5) {
          assert!((1_000..=2_000_000_000).contains(&frame.bit_rate));
          assert!((1_000..=2_000_000_000).contains(&frame.buffer_size));
        }
      }
    }
  }
}
