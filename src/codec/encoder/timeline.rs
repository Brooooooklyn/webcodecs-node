//! Maps packets back to the frames they were made from.
//!
//! Encoders do not see the timestamps of the application. Those may repeat, run backwards or
//! leave gaps, which confuses rate control and is an error in some libraries. Like Chromium,
//! each frame gets an artificial position instead: the sum of the durations before it, in
//! microseconds.

use std::collections::VecDeque;

use crate::ffi::{AV_NOPTS_VALUE, AVRational};

use super::settings::LONGEST_FRAME_SECONDS;

/// Without a duration and a frame rate, the gap to the previous timestamp is the best guess,
/// within 24 and 60 frames per second.
const GUESSED_DURATION: std::ops::RangeInclusive<i64> = 16_667..=41_667;

#[derive(Debug, Clone, Copy)]
struct Entry {
  position: i64,
  timestamp: i64,
  duration: Option<i64>,
  /// Its packet has come out.
  done: bool,
}

/// Where a frame sits in the encoder's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
  pub position: i64,
  pub duration: i64,
}

/// The times of a packet in the application's timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketTimes {
  pub timestamp: i64,
  pub duration: Option<i64>,
  /// Decode time, never above the timestamp.
  pub decode_timestamp: i64,
}

#[derive(Debug, Default)]
pub struct Timeline {
  /// Sorted by position. Finished entries stay while decode times can still refer to them.
  entries: VecDeque<Entry>,
  pending: usize,
  next_position: i64,
  previous_timestamp: Option<i64>,
  last_decode_timestamp: Option<i64>,
}

impl Timeline {
  /// Forget the frames of a closed encoder. The next one starts at position 0.
  pub fn restart(&mut self) {
    self.entries.clear();
    self.pending = 0;
    self.next_position = 0;
  }

  /// Whether every frame has come out as a packet.
  pub fn is_drained(&self) -> bool {
    self.pending == 0
  }

  pub fn push(
    &mut self,
    timestamp: i64,
    duration: Option<i64>,
    frame_rate: Option<AVRational>,
  ) -> Slot {
    let step = match (duration, frame_rate) {
      (Some(duration), _) if duration > 0 => duration,
      (_, Some(rate)) => (1e6 / rate.as_f64()).round() as i64,
      (_, None) => {
        let gap = match self.previous_timestamp {
          Some(previous) => timestamp.saturating_sub(previous),
          None => *GUESSED_DURATION.start(),
        };
        gap.clamp(*GUESSED_DURATION.start(), *GUESSED_DURATION.end())
      }
    }
    .clamp(1, i64::from(LONGEST_FRAME_SECONDS) * 1_000_000);
    self.previous_timestamp = Some(timestamp);
    let slot = Slot {
      position: self.next_position,
      duration: step,
    };
    self.next_position = self.next_position.saturating_add(step);
    self.entries.push_back(Entry {
      position: slot.position,
      timestamp,
      duration,
      done: false,
    });
    self.pending += 1;
    slot
  }

  /// The times of the packet with these encoder times. `None` if no frame is outstanding.
  ///
  /// The nearest position wins, because some device APIs round to clocks of their own.
  pub fn take(&mut self, pts: i64, dts: i64) -> Option<PacketTimes> {
    let waiting = self.entries.iter_mut().filter(|entry| !entry.done);
    let entry = if pts == AV_NOPTS_VALUE {
      waiting.min_by_key(|entry| entry.position)
    } else {
      waiting.min_by_key(|entry| entry.position.abs_diff(pts))
    }?;
    entry.done = true;
    let entry = *entry;
    self.pending -= 1;

    let in_order = dts == AV_NOPTS_VALUE || pts == AV_NOPTS_VALUE || dts >= pts;
    let mut decode_timestamp = if in_order {
      entry.timestamp
    } else {
      self.timestamp_at(dts).min(entry.timestamp)
    };
    // A new encoder starts its decode times below its first frame, where the last packets of
    // the one before it may already be.
    if let Some(last) = self.last_decode_timestamp
      && decode_timestamp <= last
    {
      decode_timestamp = last.saturating_add(1).min(entry.timestamp);
    }
    self.last_decode_timestamp = Some(decode_timestamp);
    self.forget_below(if in_order { entry.position } else { dts });

    Some(PacketTimes {
      timestamp: entry.timestamp,
      duration: entry.duration,
      decode_timestamp,
    })
  }

  /// The application's time at an encoder position, relative to the frame at or before it.
  fn timestamp_at(&self, position: i64) -> i64 {
    let base = self
      .entries
      .iter()
      .take_while(|entry| entry.position <= position)
      .last()
      .or(self.entries.front());
    base.map_or(position, |entry| {
      entry
        .timestamp
        .saturating_add(position.saturating_sub(entry.position))
    })
  }

  /// Drop finished entries that no later decode time can refer to.
  fn forget_below(&mut self, position: i64) {
    while self.entries.len() > 1 && self.entries[0].done && self.entries[1].position <= position {
      self.entries.pop_front();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const FPS_30: Option<AVRational> = Some(AVRational::new(30, 1));

  #[test]
  fn positions_come_from_durations_then_rate_then_gaps() {
    let mut timeline = Timeline::default();
    assert_eq!(timeline.push(500, Some(20_000), FPS_30).duration, 20_000);
    assert_eq!(timeline.push(500, Some(0), FPS_30).position, 20_000);
    assert_eq!(timeline.push(500, None, FPS_30).position, 53_333);
    assert_eq!(timeline.push(30_500, None, None).duration, 30_000);
    assert_eq!(timeline.push(9_000_000, None, None).duration, 41_667);
    assert_eq!(timeline.push(-5, None, None).duration, 16_667);
    assert_eq!(timeline.push(0, Some(i64::MAX), None).duration, 10_000_000);
  }

  #[test]
  fn repeated_and_falling_timestamps_survive() {
    let mut timeline = Timeline::default();
    let input = [(0, None), (0, Some(0)), (100, Some(111)), (50, None)];
    let slots: Vec<Slot> = input
      .iter()
      .map(|(timestamp, duration)| timeline.push(*timestamp, *duration, FPS_30))
      .collect();
    for (slot, (timestamp, duration)) in slots.iter().zip(input) {
      let times = timeline.take(slot.position, slot.position).unwrap();
      assert_eq!((times.timestamp, times.duration), (timestamp, duration));
      assert!(times.decode_timestamp <= timestamp);
    }
    assert!(timeline.is_drained());
    assert_eq!(timeline.take(0, 0), None);
  }

  #[test]
  fn reordered_packets_keep_rising_decode_times() {
    let mut timeline = Timeline::default();
    let step = 33_333;
    for index in 0..4 {
      timeline.push(1_000_000 + index * 40_000, None, FPS_30);
    }
    // I P B B with a decode delay of two frames.
    let packets = [
      (0, -2 * step),
      (3 * step, -step),
      (step, 0),
      (2 * step, step),
    ];
    let times: Vec<PacketTimes> = packets
      .iter()
      .map(|(pts, dts)| timeline.take(*pts, *dts).unwrap())
      .collect();
    let timestamps: Vec<i64> = times.iter().map(|t| t.timestamp).collect();
    assert_eq!(timestamps, [1_000_000, 1_120_000, 1_040_000, 1_080_000]);
    assert!(
      times
        .windows(2)
        .all(|pair| pair[0].decode_timestamp < pair[1].decode_timestamp)
    );
    assert!(times.iter().all(|t| t.decode_timestamp <= t.timestamp));
  }

  #[test]
  fn decode_times_rise_across_a_restart() {
    let mut timeline = Timeline::default();
    timeline.push(0, None, FPS_30);
    timeline.push(33_333, None, FPS_30);
    timeline.take(0, 0);
    let last = timeline.take(33_333, 33_333).unwrap();
    timeline.restart();
    timeline.push(66_666, None, FPS_30);
    let next = timeline.take(0, -66_666).unwrap();
    assert_eq!(next.timestamp, 66_666);
    assert!(next.decode_timestamp > last.decode_timestamp);
  }

  #[test]
  fn rounded_and_missing_times_still_match() {
    let mut timeline = Timeline::default();
    for index in 0..3 {
      timeline.push(index, None, FPS_30);
    }
    assert_eq!(timeline.take(33_300, 33_300).unwrap().timestamp, 1);
    let first = timeline.take(AV_NOPTS_VALUE, AV_NOPTS_VALUE).unwrap();
    assert_eq!(first.timestamp, 0);
    assert_eq!(timeline.take(66_700, AV_NOPTS_VALUE).unwrap().timestamp, 2);
  }

  #[test]
  fn history_stays_small() {
    let mut timeline = Timeline::default();
    for index in 0..1000 {
      let slot = timeline.push(index, None, FPS_30);
      timeline.take(slot.position, slot.position);
    }
    assert!(timeline.entries.len() <= 2);
  }
}
