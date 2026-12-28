//! Maps packets back to the frames they were made from, and tells encoders how time passes.
//!
//! Encoders do not see the timestamps of the application. Those may repeat, run backwards or
//! leave gaps, which is an error in some libraries. Each frame gets an artificial position
//! instead: the sum of the durations before it, in microseconds. Rate control takes the time
//! that each frame may fill from there, so these durations have to add up to the real time.

use std::collections::VecDeque;

use crate::ffi::{AV_NOPTS_VALUE, AVRational};

use super::settings::{DEFAULT_FRAME_RATE, LONGEST_FRAME_SECONDS};

/// Timestamps closer together than this repeat, or do not count in microseconds.
const SHORTEST_FRAME: i64 = 1_000;
const LONGEST_FRAME: i64 = LONGEST_FRAME_SECONDS as i64 * 1_000_000;
/// Until anything is known about the frames, there are 30 a second.
const DEFAULT_FRAME: i64 = 33_333;
/// A pause is made up for by the frames after it, as far as a rate buffer of a second would.
const LONGEST_DEBT: i64 = 1_000_000;

/// The first measurements come soon, the later ones last long enough to include pauses.
const SHORTEST_STRETCH: i64 = 250_000;
const LONGEST_STRETCH: i64 = 1_000_000;

/// Whether two frame times are the same frame rate, given or take a quarter.
pub fn is_close(a: i64, b: i64) -> bool {
  4 * a.max(b) <= 5 * a.min(b)
}

fn plausible(duration: i64) -> Option<i64> {
  (duration >= SHORTEST_FRAME).then_some(duration.min(LONGEST_FRAME))
}

pub fn frame_time(rate: AVRational) -> i64 {
  ((1e6 / rate.as_f64()).round() as i64).clamp(1, LONGEST_FRAME)
}

/// Measures how long frames last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pace {
  /// What a frame usually lasts: first what the application says, then what was measured.
  usual: Option<i64>,
  measured: bool,
  /// The stretch being measured, which ends after `stretch` microseconds and four frames.
  time: i64,
  frames: i64,
  stretch: i64,
  /// The mean of the stretch before.
  before: Option<i64>,
}

impl Default for Pace {
  fn default() -> Self {
    Self {
      usual: None,
      measured: false,
      time: 0,
      frames: 0,
      stretch: SHORTEST_STRETCH,
      before: None,
    }
  }
}

impl Pace {
  /// A mean counts when two stretches in a row agree on it. Neither one pause nor the moment
  /// of a change makes such a pair.
  fn add(&mut self, gap: i64) {
    self.time += gap;
    self.frames += 1;
    if self.frames < 4 || self.time < self.stretch {
      return;
    }
    let mean = self.time / self.frames;
    let before = self.before.replace(mean);
    if before.is_some_and(|before| is_close(before, mean)) {
      self.usual = Some(mean);
      self.measured = true;
    }
    self.stretch = (self.stretch * 2).min(LONGEST_STRETCH);
    (self.time, self.frames) = (0, 0);
  }
}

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
  /// The time since the frame before it, which is all that is known when a frame comes in.
  pub duration: i64,
  /// What frames usually last at the moment.
  pub usual_duration: i64,
}

/// The times of a packet in the application's timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketTimes {
  pub timestamp: i64,
  pub duration: Option<i64>,
  /// Decode time, never above the timestamp.
  pub decode_timestamp: i64,
}

/// Snapshot of the timeline's cross-encoder state so a failed hardware trial can be replayed
/// without double-counting timestamps, pace or pause debt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineCheckpoint {
  previous_timestamp: Option<i64>,
  pace: Pace,
  debt: i64,
}

impl TimelineCheckpoint {
  pub fn forget_pace(&mut self) {
    self.pace = Pace::default();
  }
}

#[derive(Debug, Default)]
pub struct Timeline {
  /// Sorted by position. Finished entries stay while decode times can still refer to them.
  entries: VecDeque<Entry>,
  pending: usize,
  next_position: i64,
  previous_timestamp: Option<i64>,
  pace: Pace,
  /// Time that has passed but is not in the positions yet.
  debt: i64,
  last_decode_timestamp: Option<i64>,
}

impl Timeline {
  /// Forget the frames of a closed encoder. The next one starts at position 0.
  pub fn restart(&mut self) {
    self.entries.clear();
    self.pending = 0;
    self.next_position = 0;
  }

  /// Snapshot `(previous_timestamp, pace, debt)` before starting a hardware trial.
  pub fn checkpoint(&self) -> TimelineCheckpoint {
    TimelineCheckpoint {
      previous_timestamp: self.previous_timestamp,
      pace: self.pace.clone(),
      debt: self.debt,
    }
  }

  /// Restore `(previous_timestamp, pace, debt)` before replaying a failed hardware trial.
  pub fn restore(&mut self, checkpoint: TimelineCheckpoint) {
    self.previous_timestamp = checkpoint.previous_timestamp;
    self.pace = checkpoint.pace;
    self.debt = checkpoint.debt;
  }

  /// Whether every frame has come out as a packet.
  pub fn is_drained(&self) -> bool {
    self.pending == 0
  }

  /// The application expects another frame rate from now on.
  pub fn forget_pace(&mut self) {
    self.pace = Pace::default();
  }

  /// What frames were measured to last, once that is clear.
  pub fn measured_duration(&self) -> Option<i64> {
    self.pace.usual.filter(|_| self.pace.measured)
  }

  /// The frame rate for opening an encoder with a frame of this duration. The configured one,
  /// unless the frames say something else.
  pub fn frame_rate(&self, duration: Option<i64>, configured: Option<AVRational>) -> AVRational {
    let seen = self.pace.usual.or(duration.and_then(plausible));
    match (configured, seen) {
      (Some(rate), None) => rate,
      (Some(rate), Some(seen)) if is_close(frame_time(rate), seen) => rate,
      (_, Some(seen)) => AVRational::new(1_000_000, seen as i32),
      (None, None) => DEFAULT_FRAME_RATE,
    }
  }

  pub fn push(
    &mut self,
    timestamp: i64,
    duration: Option<i64>,
    frame_rate: Option<AVRational>,
  ) -> Slot {
    let told = duration
      .and_then(plausible)
      .or_else(|| frame_rate.map(frame_time));
    let gap = self
      .previous_timestamp
      .replace(timestamp)
      .and_then(|previous| plausible(timestamp.saturating_sub(previous)));
    self.pace.usual = self.pace.usual.or(told).or(gap);
    if let Some(gap) = gap {
      self.pace.add(gap);
    }
    let usual = self.pace.usual.unwrap_or(DEFAULT_FRAME);
    // No frame gets the time of a long pause to itself: that would be one huge packet, or, where
    // the encoder does not allow that, time lost.
    let passed = gap.or(told).unwrap_or(usual) + self.debt;
    let step = passed.min(2 * usual).min(LONGEST_FRAME);
    self.debt = (passed - step).min(LONGEST_DEBT);
    let slot = Slot {
      position: self.next_position,
      duration: step,
      usual_duration: usual,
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

    // x265 starts its decode times below zero by the time of the frames it reorders. With fewer
    // frames than that, which cannot be out of order, it returns uninitialized memory instead.
    let in_order =
      dts == AV_NOPTS_VALUE || pts == AV_NOPTS_VALUE || dts >= pts || dts < -self.next_position;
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
    // An encoder that reorders starts to decode before its first frame, by as many frames. They
    // last as long as those after it usually do, but never longer than the first ones really last.
    // It had seen them all before the first packet: the position of the second one is a guess.
    if let Some(first) = self.entries.front()
      && first.position == 0
      && position < 0
    {
      let is_before = |entry: &&Entry| entry.position < position.saturating_neg();
      let frames = self.entries.iter().take_while(is_before).count() as i64;
      let ahead = self.timestamp_at(position.saturating_neg());
      let ahead = ahead.saturating_sub(first.timestamp);
      let lead = self.usual_gap().saturating_mul(frames).min(ahead).max(1);
      return first.timestamp.saturating_sub(lead);
    }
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

  /// The usual time from one of the first frames to the next: the median, which a pause does not
  /// change.
  fn usual_gap(&self) -> i64 {
    let times = self.entries.iter().map(|entry| entry.timestamp);
    let next = times.clone().skip(1);
    let mut gaps: Vec<i64> = times
      .zip(next)
      .take(8)
      .map(|(a, b)| b.saturating_sub(a))
      .collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied().unwrap_or(DEFAULT_FRAME)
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

  /// The durations of frames with these gaps between their timestamps.
  fn steps(timeline: &mut Timeline, rate: Option<AVRational>, gaps: &[i64]) -> Vec<i64> {
    let mut timestamp = timeline.previous_timestamp.unwrap_or(0);
    let mut push = |gap| {
      timestamp += gap;
      timeline.push(timestamp, None, rate).duration
    };
    gaps.iter().map(|gap| push(*gap)).collect()
  }

  #[test]
  fn time_passes_as_the_timestamps_say() {
    let mut timeline = Timeline::default();
    assert_eq!(timeline.push(500, None, None).duration, 33_333);
    assert_eq!(timeline.push(20_500, None, None).duration, 20_000);
    // Whatever the frame and the configuration say.
    let slot = timeline.push(50_500, Some(20_000), FPS_30);
    assert_eq!((slot.position, slot.duration), (53_333, 30_000));
  }

  #[test]
  fn useless_timestamps_leave_it_to_the_duration_then_the_rate() {
    let mut timeline = Timeline::default();
    assert_eq!(timeline.push(500, Some(20_000), FPS_30).duration, 20_000);
    assert_eq!(timeline.push(500, Some(25_000), FPS_30).duration, 25_000);
    assert_eq!(timeline.push(533, Some(0), FPS_30).duration, 33_333);
    assert_eq!(timeline.push(-9_000, None, FPS_30).duration, 33_333);
    assert_eq!(timeline.push(-9_000, None, None).duration, 20_000);
    timeline = Timeline::default();
    assert_eq!(
      timeline.push(0, Some(i64::MAX), None).duration,
      LONGEST_FRAME
    );
    assert_eq!(timeline.push(i64::MAX, None, None).duration, LONGEST_FRAME);
    assert_eq!(
      timeline.push(i64::MIN, Some(i64::MIN), None).duration,
      LONGEST_FRAME
    );
  }

  #[test]
  fn a_pause_is_spread_over_the_frames_after_it() {
    let mut timeline = Timeline::default();
    steps(&mut timeline, FPS_30, &[0, 33_333, 33_333]);
    assert_eq!(
      steps(
        &mut timeline,
        FPS_30,
        &[133_333, 33_333, 33_333, 33_333, 33_333, 33_333]
      ),
      [66_666, 66_666, 66_666, 33_334, 33_333, 33_333]
    );
    // A second of it at most.
    let after = steps(&mut timeline, FPS_30, &[5_000_000]);
    let rest = steps(&mut timeline, FPS_30, &[33_333; 60]);
    let extra: i64 = after
      .iter()
      .chain(&rest)
      .map(|step| (step - 33_333).max(0))
      .sum();
    assert!((1_000_000..1_050_000).contains(&extra), "{extra}");
  }

  #[test]
  fn the_pace_follows_the_frames_but_not_their_jitter() {
    let mut timeline = Timeline::default();
    steps(&mut timeline, FPS_30, &[100_000; 5]);
    assert_eq!(timeline.measured_duration(), None);
    assert_eq!(steps(&mut timeline, FPS_30, &[100_000; 5])[4], 200_000);
    assert_eq!(timeline.measured_duration(), Some(100_000));
    let rate = timeline.frame_rate(None, FPS_30);
    assert_eq!((rate.num, rate.den), (1_000_000, 100_000));

    let mut timeline = Timeline::default();
    for index in 0..300_i64 {
      let gap = 33_333 + (index * 7919 % 31 - 15) * 1_000;
      steps(&mut timeline, FPS_30, &[gap]);
      let measured = timeline.measured_duration();
      assert!(measured.is_none_or(|time| is_close(time, 33_333)));
    }
    assert_eq!(timeline.frame_rate(None, FPS_30), FPS_30.unwrap());
    timeline.forget_pace();
    assert_eq!(timeline.measured_duration(), None);
  }

  #[test]
  fn an_encoder_opens_at_the_rate_of_its_first_frame() {
    let timeline = Timeline::default();
    let rate = |duration, configured| timeline.frame_rate(duration, configured);
    assert_eq!(rate(None, None), AVRational::new(30, 1));
    assert_eq!(rate(Some(40_000), None), AVRational::new(1_000_000, 40_000));
    assert_eq!(rate(Some(33_000), FPS_30), FPS_30.unwrap());
    assert_eq!(
      rate(Some(100_000), FPS_30),
      AVRational::new(1_000_000, 100_000)
    );
    assert_eq!(rate(Some(1), FPS_30), FPS_30.unwrap());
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
  fn decoding_starts_no_earlier_because_of_a_pause() {
    let step = 33_333;
    for pause_after in 0..4 {
      let mut timeline = Timeline::default();
      let mut timestamp = 0;
      let mut positions = Vec::new();
      for index in 0..10 {
        positions.push(timeline.push(timestamp, None, FPS_30).position);
        timestamp += if index == pause_after {
          8_000_000
        } else {
          step
        };
      }
      let first = timeline.take(0, -positions[2]).unwrap();
      assert_eq!(first.decode_timestamp, -2 * step, "{pause_after}");
      let second = timeline.take(positions[3], -positions[1]).unwrap();
      assert_eq!(second.decode_timestamp, -step);
    }
    // Two frames, of which only the first one is short
    let mut timeline = Timeline::default();
    let positions = [0, step, 8_000_000].map(|time| timeline.push(time, None, FPS_30).position);
    let first = timeline.take(0, -positions[1]).unwrap();
    assert_eq!(first.decode_timestamp, -step);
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

  #[test]
  fn decode_times_that_no_encoder_can_mean_are_ignored() {
    let mut timeline = Timeline::default();
    for (index, garbage) in [0, i64::MIN + 1, -6_755_502_521_843_736, i64::MAX]
      .into_iter()
      .enumerate()
    {
      let timestamp = index as i64 * 40_000;
      timeline.restart();
      timeline.push(timestamp, None, None);
      let times = timeline.take(0, garbage).unwrap();
      assert_eq!(times.decode_timestamp, timestamp);
    }
  }

  #[test]
  fn checkpoint_restores_timestamp_pace_and_debt() {
    let mut timeline = Timeline::default();
    let checkpoint = timeline.checkpoint();
    let first_run: Vec<Slot> = [0, 40_000, 300_000, 340_000, 380_000]
      .map(|ts| timeline.push(ts, None, FPS_30))
      .into_iter()
      .collect();
    let after_first = timeline.checkpoint();
    assert_ne!(after_first, checkpoint);

    timeline.restart();
    timeline.restore(checkpoint);
    let replayed: Vec<Slot> = [0, 40_000, 300_000, 340_000, 380_000]
      .map(|ts| timeline.push(ts, None, FPS_30))
      .into_iter()
      .collect();
    assert_eq!(replayed, first_run);
    assert_eq!(timeline.checkpoint(), after_first);
  }
}
