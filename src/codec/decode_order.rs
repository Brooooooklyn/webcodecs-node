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

enum Source {
  /// Nothing has come yet
  Unknown,
  /// The chunks bring their decode timestamps
  Chunks,
  /// The first packets, held until they show how far pictures are reordered
  Measuring(Vec<Packet>),
  /// Presentation timestamps in order. As many wait as pictures are reordered.
  Sorted(BinaryHeap<Reverse<i64>>),
}

/// Gives every packet of a video track a decode timestamp.
pub struct DecodeOrder {
  /// Whether the codec can code pictures in another order than it shows them
  reorders: bool,
  /// How many pictures the stream says can come before one that is shown earlier
  declared_depth: usize,
  source: Source,
  /// Decode timestamp and duration of the last packet
  last: Option<(i64, i64)>,
}

impl DecodeOrder {
  pub fn new(reorders: bool) -> Self {
    Self {
      reorders,
      declared_depth: 0,
      source: Source::Unknown,
      last: None,
    }
  }

  /// Tell what the stream says of its reordering, before the first packet. The first packets alone
  /// do not show it when reordering starts later.
  pub fn declare_depth(&mut self, depth: u8) {
    self.declared_depth = usize::from(depth).min(MAX_REORDER);
  }

  /// Whether packets are held back.
  pub fn is_holding(&self) -> bool {
    matches!(self.source, Source::Measuring(_))
  }

  /// Take the next packet in decode order and return the packets that are ready.
  ///
  /// All timestamps are in one unit, and the presentation timestamp is set.
  pub fn push(&mut self, mut packet: Packet) -> Vec<Packet> {
    if !self.reorders {
      packet.set_dts(packet.pts());
      return vec![packet];
    }
    if let Source::Unknown = self.source {
      self.source = if packet.dts() == AV_NOPTS_VALUE {
        Source::Measuring(Vec::new())
      } else {
        Source::Chunks
      };
    }
    match &mut self.source {
      Source::Measuring(held) => {
        held.push(packet);
        if held.len() > MAX_REORDER {
          return self.drain();
        }
        return Vec::new();
      }
      Source::Sorted(waiting) => packet.set_dts(next_dts(waiting, packet.pts())),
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

  /// Return the packets held back, if any.
  pub fn drain(&mut self) -> Vec<Packet> {
    if !self.is_holding() {
      return Vec::new();
    }
    let Source::Measuring(mut held) = std::mem::replace(&mut self.source, Source::Unknown) else {
      return Vec::new();
    };

    let times: Vec<i64> = held.iter().map(Packet::pts).collect();
    let duration = held.first().map_or(0, Packet::duration);
    let mut waiting = lead_in(&times, duration, self.declared_depth);
    for packet in &mut held {
      packet.set_dts(next_dts(&mut waiting, packet.pts()));
    }
    self.source = Source::Sorted(waiting);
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
/// `declared_depth` pictures overtake. `duration` is that of the first picture.
fn lead_in(times: &[i64], duration: i64, declared_depth: usize) -> BinaryHeap<Reverse<i64>> {
  let depth = times
    .iter()
    .enumerate()
    .map(|(i, time)| times[..i].iter().filter(|&earlier| earlier > time).count())
    .max()
    .unwrap_or(0)
    .max(declared_depth) as i64;
  let first = times.iter().copied().min().unwrap_or(0);
  let last = times.iter().copied().max().unwrap_or(0);
  let spacing = match times.len() as i64 - 1 {
    gaps @ 1.. => last.saturating_sub(first) / gaps,
    _ => duration,
  }
  .max(1);
  (1..=depth)
    .map(|k| Reverse(first.saturating_sub(k * spacing)))
    .collect()
}

/// Keeps the timestamps of one stream as FFmpeg's muxers need them: decode
/// timestamps go up, and none is later than its presentation timestamp.
pub struct Timeline {
  /// The least distance between two decode timestamps
  step: i64,
  last_dts: Option<i64>,
  /// How far decode timestamps moved back, since some hardware encoders give
  /// them later than the presentation
  shift: i64,
}

impl Timeline {
  /// `allows_equal`: whether two packets may have the same decode timestamp.
  pub fn new(allows_equal: bool) -> Self {
    Self {
      step: i64::from(!allows_equal),
      last_dts: None,
      shift: 0,
    }
  }

  /// Return the presentation and decode timestamp to write. The presentation
  /// timestamp only changes when there is no other way, and never silently.
  pub fn fit(&mut self, pts: i64, dts: i64) -> (i64, i64) {
    let earliest = self
      .last_dts
      .map_or(i64::MIN + 1, |last| last.saturating_add(self.step));
    let shifted = dts.saturating_add(self.shift);
    if shifted > pts {
      self.shift = self.shift.saturating_sub(shifted.saturating_sub(pts));
    }
    let fitted = shifted.min(pts).max(earliest);
    self.last_dts = Some(fitted);
    let shown = pts.max(fitted);
    if shown != pts {
      tracing::warn!(
        target: "webcodecs",
        "Chunk timestamps go back: moved one from {pts} to {shown} (in units of the stream)"
      );
    }
    (shown, fitted)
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

  fn run(order: &mut DecodeOrder, pts: &[i64]) -> Vec<(i64, i64)> {
    let mut packets: Vec<Packet> = pts
      .iter()
      .flat_map(|&pts| order.push(packet(pts, None)))
      .collect();
    packets.extend(order.drain());
    times(&packets)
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
  fn codecs_that_never_reorder_use_the_presentation_time() {
    let mut order = DecodeOrder::new(false);
    assert_eq!(times(&order.push(packet(70, None))), [(70, 70)]);
    assert_eq!(times(&order.push(packet(10, Some(3)))), [(10, 10)]);
    assert!(!order.is_holding());
  }

  #[test]
  fn a_stream_without_reordering_decodes_when_it_shows() {
    let pts: Vec<i64> = (0..40).map(|i| i * i).collect();
    let expected: Vec<_> = pts.iter().map(|&t| (t, t)).collect();
    assert_eq!(run(&mut DecodeOrder::new(true), &pts), expected);
  }

  #[test]
  fn reordered_pictures_get_increasing_decode_times() {
    for gops in [1, 3, 12] {
      let pts = pyramid(gops);
      let result = run(&mut DecodeOrder::new(true), &pts);
      assert_eq!(result.iter().map(|t| t.0).collect::<Vec<_>>(), pts);
      assert!(result.windows(2).all(|w| w[0].1 < w[1].1), "{result:?}");
      assert!(result.iter().all(|(pts, dts)| dts <= pts), "{result:?}");
      assert_eq!(result[0].1, -20, "two pictures overtake");
    }
  }

  #[test]
  fn reordering_that_starts_late_needs_the_declared_depth() {
    let pts: Vec<i64> = (0..20).map(|i| i * 10 - 200).chain(pyramid(5)).collect();
    let mut order = DecodeOrder::new(true);
    order.declare_depth(2);
    let result = run(&mut order, &pts);
    assert_eq!(result.iter().map(|t| t.0).collect::<Vec<_>>(), pts);
    assert!(result.windows(2).all(|w| w[0].1 < w[1].1), "{result:?}");
    assert!(result.iter().all(|(pts, dts)| dts <= pts), "{result:?}");
    // Without it, the decode times go back.
    let result = run(&mut DecodeOrder::new(true), &pts);
    assert!(result.windows(2).any(|w| w[0].1 > w[1].1), "{result:?}");
  }

  #[test]
  fn only_the_first_packets_wait() {
    let mut order = DecodeOrder::new(true);
    for i in 0..MAX_REORDER as i64 {
      assert!(order.push(packet(i, None)).is_empty());
    }
    assert!(order.is_holding());
    assert_eq!(order.push(packet(16, None)).len(), MAX_REORDER + 1);
    assert_eq!(order.push(packet(17, None)).len(), 1);
    assert!(!order.is_holding());
  }

  #[test]
  fn decode_times_of_the_chunks_are_kept() {
    let mut order = DecodeOrder::new(true);
    let mut result = Vec::new();
    for (pts, dts) in [(0, Some(-20)), (40, Some(-10)), (20, None), (10, Some(10))] {
      result.extend(order.push(packet(pts, dts)));
    }
    assert_eq!(times(&result), [(0, -20), (40, -10), (20, 0), (10, 10)]);
  }

  #[test]
  fn timeline_moves_decode_times_before_presentation_times() {
    let mut timeline = Timeline::new(false);
    assert_eq!(timeline.fit(0, 0), (0, 0));
    assert_eq!(timeline.fit(40, 10), (40, 10));
    // too late: this and all later ones move back
    assert_eq!(timeline.fit(15, 20), (15, 15));
    assert_eq!(timeline.fit(50, 30), (50, 25));
  }

  #[test]
  fn timeline_moves_a_presentation_time_only_as_the_last_resort() {
    let mut mp4 = Timeline::new(false);
    assert_eq!(mp4.fit(5, 5), (5, 5));
    assert_eq!(mp4.fit(5, 5), (6, 6));
    assert_eq!(mp4.fit(1, 1), (7, 7));
    assert_eq!(mp4.fit(100, 100), (100, 100));

    let mut matroska = Timeline::new(true);
    assert_eq!(matroska.fit(5, 5), (5, 5));
    assert_eq!(matroska.fit(5, 5), (5, 5));
  }
}
