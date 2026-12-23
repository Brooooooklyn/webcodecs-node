//! Decode timestamps for the video chunks of a muxer.
//!
//! A WebCodecs chunk has a presentation timestamp, and chunks come in decode
//! order. Files store a decode timestamp too. Chunks of our own encoders and
//! demuxers bring theirs. For the others (`new EncodedVideoChunk(...)`) it has
//! to be made up, which needs to know how far the encoder reorders pictures.

use super::Packet;
use crate::ffi::AV_NOPTS_VALUE;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// H.264 and HEVC let at most 16 pictures wait for one that is shown earlier
const MAX_REORDER: usize = 16;

/// Frame duration to assume when nothing tells it, in microseconds
const DEFAULT_SPACING: i64 = 33_333;

#[derive(Default)]
enum Source {
  /// Nothing has come yet
  #[default]
  Unknown,
  /// The chunks bring their decode timestamps
  Chunks,
  /// The first packets, held until the picture that is shown first is among them
  Held(Vec<Packet>),
  /// Presentation timestamps in order. As many wait as pictures are reordered.
  Sorted {
    waiting: BinaryHeap<Reverse<i64>>,
    /// The latest presentation timestamp so far
    latest: i64,
  },
}

/// Gives every packet of a video track a decode timestamp, in microseconds.
#[derive(Default)]
pub struct DecodeOrder {
  /// How many pictures can come before one that is shown earlier. `None`: the stream does not say.
  depth: Option<usize>,
  source: Source,
  /// Decode timestamp and duration of the last packet
  last: Option<(i64, i64)>,
}

impl DecodeOrder {
  /// Tell what the stream says of its reordering, before the first packet that it is about.
  pub fn declare_depth(&mut self, depth: Option<u8>) {
    let depth = depth.map(|depth| usize::from(depth).min(MAX_REORDER));
    if let Source::Sorted { waiting, latest } = &mut self.source {
      // More pictures overtake than so far. Their decode times fit in after the last picture.
      let more = depth.unwrap_or(0).saturating_sub(waiting.len());
      waiting.extend((1..=more as i64).map(|i| Reverse(latest.saturating_add(i))));
    }
    self.depth = depth;
  }

  /// Whether packets are held back.
  pub fn is_holding(&self) -> bool {
    matches!(self.source, Source::Held(_))
  }

  /// Take the next packet in decode order and return the packets that are ready.
  pub fn push(&mut self, mut packet: Packet) -> Vec<Packet> {
    if let Source::Unknown = self.source {
      self.source = if packet.dts() == AV_NOPTS_VALUE {
        Source::Held(Vec::new())
      } else {
        Source::Chunks
      };
    }
    match &mut self.source {
      Source::Held(held) => {
        held.push(packet);
        // No more than that many come before the one that is shown first
        if held.len() > self.depth.unwrap_or(MAX_REORDER) {
          return self.finish();
        }
        return Vec::new();
      }
      Source::Sorted { waiting, latest } => {
        *latest = packet.pts().max(*latest);
        packet.set_dts(next_dts(waiting, packet.pts()));
      }
      Source::Chunks | Source::Unknown => {
        if packet.dts() == AV_NOPTS_VALUE {
          let next = self.last.map_or(packet.pts(), |(dts, duration)| {
            dts.saturating_add(duration.max(1))
          });
          packet.set_dts(next.min(packet.pts()));
        }
        self.last = Some((packet.dts(), packet.duration()));
      }
    }
    vec![packet]
  }

  /// Return the packets held back, if any, though more are to come.
  pub fn flush(&mut self) -> Vec<Packet> {
    // They may still show any reordering
    self.release(self.depth.unwrap_or(MAX_REORDER))
  }

  /// Return the packets held back, if any. They show how far pictures are reordered.
  pub fn finish(&mut self) -> Vec<Packet> {
    self.release(self.depth.unwrap_or(0))
  }

  fn release(&mut self, least_depth: usize) -> Vec<Packet> {
    let Source::Held(held) = &mut self.source else {
      return Vec::new();
    };
    let mut held = std::mem::take(held);
    let times: Vec<i64> = held.iter().map(Packet::pts).collect();
    let duration = held.first().map_or(0, Packet::duration);
    let mut waiting = lead_in(&times, duration, least_depth);
    for packet in &mut held {
      packet.set_dts(next_dts(&mut waiting, packet.pts()));
    }
    self.source = Source::Sorted {
      waiting,
      latest: times.into_iter().max().unwrap_or(0),
    };
    held
  }
}

/// The next decode timestamp: the earliest presentation timestamp that is not
/// used yet.
fn next_dts(waiting: &mut BinaryHeap<Reverse<i64>>, pts: i64) -> i64 {
  waiting.push(Reverse(pts));
  waiting.pop().map_or(pts, |Reverse(dts)| dts)
}

/// Timestamps from before the first picture, one for each picture that others
/// overtake, so that no decode timestamp is later than its presentation. At least
/// `least_depth` pictures overtake. `duration` is that of the first picture, or 0.
fn lead_in(times: &[i64], duration: i64, least_depth: usize) -> BinaryHeap<Reverse<i64>> {
  let depth = times
    .iter()
    .enumerate()
    .map(|(i, time)| times[..i].iter().filter(|&earlier| earlier > time).count())
    .max()
    .unwrap_or(0)
    .max(least_depth) as i64;
  let first = times.iter().copied().min().unwrap_or(0);
  let last = times.iter().copied().max().unwrap_or(0);
  let spacing = match (duration, times.len() as i64 - 1) {
    (duration @ 1.., _) => duration,
    (_, gaps @ 1..) => (last.saturating_sub(first) / gaps).max(1),
    _ => DEFAULT_SPACING,
  };
  (1..=depth)
    .map(|k| Reverse(first.saturating_sub(k * spacing)))
    .collect()
}

/// What a container asks of the decode timestamps of a stream, in the stream's units
#[derive(Debug, Clone, Copy)]
pub struct TimelineRules {
  /// The least distance between two of them
  pub min_step: i64,
  /// The greatest distance between two of them
  pub max_step: i64,
  /// The earliest one
  pub earliest: i64,
  /// How far a presentation timestamp may move because of them. Timestamps closer together than
  /// the units of the stream meet, and have to move apart again.
  pub tolerance: i64,
}

/// Why the times of a packet do not fit in the file
#[derive(Debug, PartialEq, Eq)]
pub enum TimeError {
  /// It is shown before a packet that was written already, and that should have waited
  GoesBack,
  /// It comes too long after the last packet
  Gap,
}

/// Keeps the timestamps of one stream as FFmpeg's muxers need them: decode
/// timestamps go up, and none is later than its presentation timestamp.
pub struct Timeline {
  rules: TimelineRules,
  last_dts: Option<i64>,
  /// The earliest decode timestamp for the next packet
  earliest: i64,
  /// How far decode timestamps moved back, since some hardware encoders give
  /// them later than the presentation
  shift: i64,
}

impl Timeline {
  pub fn new(rules: TimelineRules) -> Self {
    Self {
      rules,
      last_dts: None,
      earliest: rules.earliest,
      shift: 0,
    }
  }

  /// The last decode timestamp
  pub fn last(&self) -> Option<i64> {
    self.last_dts
  }

  /// Leave one more decode timestamp unused between the last packet and the next.
  pub fn leave_room(&mut self) {
    if let Some(last) = self.last_dts {
      self.earliest = last.saturating_add(self.rules.min_step + 1);
    }
  }

  /// Return the presentation and decode timestamp to write.
  pub fn fit(&mut self, pts: i64, dts: i64) -> Result<(i64, i64), TimeError> {
    let shifted = dts.saturating_add(self.shift);
    let fitted = shifted.min(pts).max(self.earliest);
    let shown = pts.max(fitted);
    if shown.saturating_sub(pts) > self.rules.tolerance {
      return Err(TimeError::GoesBack);
    }
    if let Some(last) = self.last_dts
      && fitted.saturating_sub(last) > self.rules.max_step
    {
      return Err(TimeError::Gap);
    }
    if shown != pts {
      tracing::warn!(
        target: "webcodecs",
        "A chunk is shown no later than the one before: moved it from {pts} to {shown} (in units of the stream)"
      );
    }
    if shifted > pts {
      self.shift = self.shift.saturating_sub(shifted.saturating_sub(pts));
    }
    self.last_dts = Some(fitted);
    self.earliest = fitted.saturating_add(self.rules.min_step);
    Ok((shown, fitted))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn packet(pts: i64, dts: Option<i64>) -> Packet {
    let mut packet = Packet::new().unwrap();
    packet.set_pts(pts);
    packet.set_dts(dts.unwrap_or(AV_NOPTS_VALUE));
    packet.set_duration(10);
    packet
  }

  fn times(packets: &[Packet]) -> Vec<(i64, i64)> {
    packets.iter().map(|p| (p.pts(), p.dts())).collect()
  }

  fn order(depth: Option<u8>) -> DecodeOrder {
    let mut order = DecodeOrder::default();
    order.declare_depth(depth);
    order
  }

  fn run(order: &mut DecodeOrder, pts: &[i64]) -> Vec<(i64, i64)> {
    let mut packets: Vec<Packet> = pts
      .iter()
      .flat_map(|&pts| order.push(packet(pts, None)))
      .collect();
    packets.extend(order.finish());
    times(&packets)
  }

  /// The timestamps are kept, and no picture is decoded after it is shown
  fn check(result: &[(i64, i64)], pts: &[i64]) {
    assert_eq!(result.iter().map(|t| t.0).collect::<Vec<_>>(), pts);
    assert!(result.windows(2).all(|w| w[0].1 < w[1].1), "{result:?}");
    assert!(result.iter().all(|(pts, dts)| dts <= pts), "{result:?}");
  }

  /// Decode order of `gops` times I P B B B with a pyramid, 10 units a picture
  fn pyramid(gops: i64) -> Vec<i64> {
    let mut pts = vec![0];
    for gop in 0..gops {
      pts.extend([4, 2, 1, 3].map(|k| (gop * 4 + k) * 10));
    }
    pts
  }

  #[test]
  fn a_stream_without_reordering_decodes_when_it_shows() {
    let pts: Vec<i64> = (0..40).map(|i| i * i).collect();
    let expected: Vec<_> = pts.iter().map(|&t| (t, t)).collect();
    for depth in [Some(0), None] {
      assert_eq!(run(&mut order(depth), &pts), expected, "{depth:?}");
    }
  }

  #[test]
  fn reordered_pictures_get_increasing_decode_times() {
    for gops in [1, 3, 12] {
      for depth in [Some(2), None] {
        let pts = pyramid(gops);
        let result = run(&mut order(depth), &pts);
        check(&result, &pts);
        assert_eq!(result[0].1, -20, "two pictures overtake");
      }
    }
  }

  #[test]
  fn pictures_shown_before_the_first_one_get_their_decode_times() {
    // A CRA picture with its leading pictures, then the pictures after it
    let pts: Vec<i64> = [40, 20, 10, 30]
      .into_iter()
      .chain((5..30).map(|i| i * 10))
      .collect();
    let result = run(&mut order(Some(2)), &pts);
    check(&result, &pts);
  }

  #[test]
  fn reordering_may_start_late_when_its_depth_is_declared() {
    let pts: Vec<i64> = (0..20).map(|i| i * 10 - 200).chain(pyramid(5)).collect();
    check(&run(&mut order(Some(2)), &pts), &pts);
    // Without it, the decode times go back, which the timeline refuses.
    let result = run(&mut order(None), &pts);
    assert!(result.windows(2).any(|w| w[0].1 > w[1].1), "{result:?}");
  }

  #[test]
  fn a_new_description_may_declare_more_reordering() {
    let mut order = order(Some(0));
    let plain: Vec<i64> = (0..20).map(|i| i * 10 - 200).collect();
    let mut result = run(&mut order, &plain);
    order.declare_depth(Some(2));
    let pts = pyramid(5);
    result.extend(run(&mut order, &pts));
    check(&result, &[plain, pts].concat());
  }

  #[test]
  fn only_as_many_packets_wait_as_are_reordered() {
    for (depth, held) in [(Some(0), 0), (Some(2), 2), (None, MAX_REORDER)] {
      let mut order = order(depth);
      for i in 0..held as i64 {
        assert!(order.push(packet(i, None)).is_empty());
      }
      assert_eq!(order.is_holding(), held > 0);
      assert_eq!(order.push(packet(50, None)).len(), held + 1);
      assert!(!order.is_holding());
      assert_eq!(order.push(packet(51, None)).len(), 1);
    }
  }

  #[test]
  fn reordering_may_show_after_a_flush() {
    for depth in [Some(2), None] {
      for flushed in [1, 2, 7] {
        let pts = pyramid(12);
        let mut order = order(depth);
        let mut packets = Vec::new();
        for (i, &pts) in pts.iter().enumerate() {
          packets.extend(order.push(packet(pts, None)));
          if i < flushed {
            packets.extend(order.flush());
          }
          assert!(i >= flushed || packets.len() == i + 1);
        }
        check(&times(&packets), &pts);
      }
    }
  }

  #[test]
  fn decode_times_of_the_chunks_are_kept() {
    let mut order = order(Some(2));
    let mut result = Vec::new();
    for (pts, dts) in [(0, Some(-20)), (40, Some(-10)), (20, None), (10, Some(10))] {
      result.extend(order.push(packet(pts, dts)));
    }
    assert_eq!(times(&result), [(0, -20), (40, -10), (20, 0), (10, 10)]);
  }

  const MP4: TimelineRules = TimelineRules {
    min_step: 1,
    max_step: 1000,
    earliest: -20,
    tolerance: 3,
  };

  #[test]
  fn timeline_moves_decode_times_before_presentation_times() {
    let mut timeline = Timeline::new(MP4);
    assert_eq!(timeline.fit(0, 0), Ok((0, 0)));
    assert_eq!(timeline.fit(40, 10), Ok((40, 10)));
    // too late: this and all later ones move back
    assert_eq!(timeline.fit(15, 20), Ok((15, 15)));
    assert_eq!(timeline.fit(50, 30), Ok((50, 25)));
  }

  #[test]
  fn timeline_does_not_decode_before_the_start_of_the_file() {
    let mut timeline = Timeline::new(MP4);
    assert_eq!(timeline.fit(0, -40), Ok((0, -20)));
    assert_eq!(timeline.fit(40, -30), Ok((40, -19)));
    assert_eq!(Timeline::new(MP4).fit(-60, -60), Err(TimeError::GoesBack));
  }

  #[test]
  fn timeline_leaves_room_once() {
    let mut timeline = Timeline::new(MP4);
    timeline.leave_room();
    assert_eq!(timeline.fit(5, 5), Ok((5, 5)));
    timeline.leave_room();
    timeline.leave_room();
    assert_eq!(timeline.fit(6, 6), Ok((7, 7)));
    assert_eq!(timeline.fit(8, 8), Ok((8, 8)));
  }

  #[test]
  fn timeline_only_moves_presentation_times_that_meet() {
    let mut mp4 = Timeline::new(MP4);
    assert_eq!(mp4.fit(5, 5), Ok((5, 5)));
    assert_eq!(mp4.fit(5, 5), Ok((6, 6)));
    assert_eq!(mp4.fit(1, 1), Err(TimeError::GoesBack));
    // A refused packet leaves no trace
    assert_eq!(mp4.fit(7, 7), Ok((7, 7)));
    assert_eq!(mp4.fit(1008, 1008), Err(TimeError::Gap));
    assert_eq!(mp4.fit(1007, 1007), Ok((1007, 1007)));

    let mut matroska = Timeline::new(TimelineRules { min_step: 0, ..MP4 });
    assert_eq!(matroska.fit(5, 5), Ok((5, 5)));
    assert_eq!(matroska.fit(5, 5), Ok((5, 5)));
  }
}
