//! The times of the packets of a muxer's track.
//!
//! A WebCodecs chunk has a presentation timestamp, and chunks come in decode order. Files store a
//! decode timestamp too. Chunks of our own encoders and demuxers bring theirs. For the others
//! (`new EncodedVideoChunk(...)`) it has to be made up, which needs to know how far the encoder
//! reorders pictures. Then both have to fit in what the container can hold.

use crate::ffi::AVRational;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// H.264 and HEVC let at most 16 pictures wait for one that is shown earlier
const MAX_REORDER: usize = 16;

/// Frame duration to assume when nothing tells it, in microseconds
const DEFAULT_SPACING: i64 = 33_333;

/// So many chunks show how long a picture lasts, whatever the order of their B-frames
const CHUNKS_FOR_SPACING: usize = 8;

/// The longest time between made up decode timestamps, in microseconds. A longer duration says
/// that there is a gap in the stream, or nothing at all.
const MAX_SPACING: i64 = 1_000_000;

/// How long before the first picture of a track decoding may start, in microseconds
const MAX_LEAD: i64 = 10_000_000;

/// The times of a packet. The duration is 0 when nobody said it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
  pub pts: i64,
  pub dts: i64,
  pub duration: i64,
}

/// The times of a chunk, in microseconds. `dts` is `None` when nobody said it.
#[derive(Debug, Clone, Copy)]
pub struct ChunkTimes {
  pub pts: i64,
  pub dts: Option<i64>,
  pub duration: i64,
}

impl ChunkTimes {
  fn at(self, dts: i64) -> Times {
    let Self { pts, duration, .. } = self;
    Times { pts, dts, duration }
  }
}

#[derive(Clone, Default)]
enum Source {
  /// Nothing has come yet
  #[default]
  Unknown,
  /// The chunks bring their decode timestamps. The latest, and the duration of its chunk.
  Chunks(i64, i64),
  /// The first chunks of the track or of a new description, held until the picture that is shown
  /// first is among them. With what came before them, if anything did
  Held(Vec<ChunkTimes>, Option<Sorted>),
  Sorted(Sorted),
}

/// Presentation timestamps in order. As many wait as pictures are reordered.
#[derive(Clone, Default)]
struct Sorted {
  waiting: BinaryHeap<Reverse<i64>>,
  /// The latest presentation timestamp so far
  latest: i64,
}

impl Sorted {
  /// Let `depth` pictures overtake others from now on. Their decode times fit in after the last
  /// picture.
  fn make_room(&mut self, depth: usize) {
    let more = depth.saturating_sub(self.waiting.len());
    let latest = self.latest;
    let times = (1..=more as i64).map(|i| Reverse(latest.saturating_add(i)));
    self.waiting.extend(times);
  }

  /// The next decode timestamp: the earliest presentation timestamp that is not used yet.
  fn next(&mut self, pts: i64) -> i64 {
    self.latest = self.latest.max(pts);
    self.waiting.push(Reverse(pts));
    self.waiting.pop().map_or(pts, |Reverse(dts)| dts)
  }
}

/// Gives every chunk of a video track a decode timestamp, in microseconds.
#[derive(Clone, Default)]
struct DecodeOrder {
  /// How many pictures can come before one that is shown earlier. `None`: the stream does not say.
  depth: Option<usize>,
  /// The most that a description has said, also while chunks waited that came before it
  declared: usize,
  /// How long the first pictures last, if that is known
  spacing: Option<i64>,
  source: Source,
}

impl DecodeOrder {
  /// Tell what the stream says of its reordering, before the first chunk that it is about.
  fn declare_depth(&mut self, depth: Option<u8>) {
    let depth = depth.map(|depth| usize::from(depth).min(MAX_REORDER));
    if let Source::Sorted(sorted) = &mut self.source {
      match depth {
        Some(depth) => sorted.make_room(depth),
        // The next chunks have to show it
        None => self.source = Source::Held(Vec::new(), Some(std::mem::take(sorted))),
      }
    }
    self.depth = depth;
  }

  fn is_holding(&self) -> bool {
    matches!(self.source, Source::Held(..))
  }

  /// Take the next chunk in decode order and return the times of those that are ready.
  fn push(&mut self, chunk: ChunkTimes) -> Vec<Times> {
    if let Source::Unknown = self.source {
      self.source = match chunk.dts {
        Some(dts) => Source::Chunks(dts, 0),
        None => Source::Held(Vec::new(), None),
      };
    }
    let dts = match &mut self.source {
      Source::Held(held, _) => {
        held.push(chunk);
        // No more than that many come before the one that is shown first
        if held.len() > self.depth.unwrap_or(MAX_REORDER) {
          return self.release(false);
        }
        return Vec::new();
      }
      Source::Sorted(sorted) => sorted.next(chunk.pts),
      Source::Chunks(last, duration) => {
        let next = last.saturating_add((*duration).clamp(1, MAX_SPACING));
        let dts = chunk.dts.unwrap_or(next.min(chunk.pts));
        (*last, *duration) = (dts, chunk.duration);
        dts
      }
      Source::Unknown => chunk.pts,
    };
    vec![chunk.at(dts)]
  }

  /// Return the times of the chunks that are held back, if any. When more are to come, these may
  /// still show any reordering.
  fn release(&mut self, more: bool) -> Vec<Times> {
    let Source::Held(held, before) = &mut self.source else {
      return Vec::new();
    };
    let (held, before) = (std::mem::take(held), before.take());
    let unknown = if more { MAX_REORDER } else { self.declared };
    let depth = self.depth.unwrap_or(unknown).max(overtaking(&held));
    let mut sorted = match before {
      Some(mut sorted) => {
        sorted.make_room(depth);
        sorted
      }
      None => {
        let spacing = self.spacing.unwrap_or_else(|| likely_spacing(&held));
        lead_in(&held, depth, spacing)
      }
    };
    let times = held.iter().map(|chunk| chunk.at(sorted.next(chunk.pts)));
    let times = times.collect();
    self.source = Source::Sorted(sorted);
    times
  }
}

/// The most pictures that come before one that is shown earlier
fn overtaking(chunks: &[ChunkTimes]) -> usize {
  let overtaken = |(i, chunk): (usize, &ChunkTimes)| {
    let before = chunks[..i].iter();
    before.filter(|other| other.pts > chunk.pts).count()
  };
  chunks.iter().enumerate().map(overtaken).max().unwrap_or(0)
}

/// Timestamps from before the first picture, one for each of the `depth` pictures that overtake
/// others, so that no decode timestamp is later than its presentation.
fn lead_in(chunks: &[ChunkTimes], depth: usize, spacing: i64) -> Sorted {
  let first = chunks.iter().map(|chunk| chunk.pts).min().unwrap_or(0);
  let times = (1..=depth as i64).map(|k| Reverse(first.saturating_sub(k * spacing)));
  Sorted {
    waiting: times.collect(),
    latest: first,
  }
}

/// How long a picture lasts, as far as the first few chunks tell. Those that come in between are not
/// there yet, so the time from one to the next can be that of several pictures.
fn likely_spacing(chunks: &[ChunkTimes]) -> i64 {
  match chunks.first().map(|chunk| chunk.duration) {
    Some(duration @ 1..) => duration.min(MAX_SPACING),
    _ => usual_gap(chunks).map_or(DEFAULT_SPACING, |gap| gap.min(DEFAULT_SPACING)),
  }
}

/// The usual time from one picture to the next: the median, which a jump of the timestamps does not
/// change.
fn usual_gap(chunks: &[ChunkTimes]) -> Option<i64> {
  let mut times: Vec<i64> = chunks.iter().map(|chunk| chunk.pts).collect();
  times.sort_unstable();
  let gaps = times.windows(2).map(|w| w[1].saturating_sub(w[0]));
  let mut gaps: Vec<i64> = gaps.collect();
  gaps.sort_unstable();
  let gap = gaps.get(gaps.len() / 2)?;
  Some((*gap).clamp(1, MAX_SPACING))
}

/// What a container asks of the times of a stream, in the stream's units
#[derive(Debug, Clone, Copy)]
pub struct TimelineRules {
  /// The least distance between two decode timestamps
  pub min_step: i64,
  /// The greatest distance between two decode timestamps, the longest duration, and how long a
  /// picture can wait to be shown
  pub limit: i64,
}

/// Why the times of a chunk do not fit in the file
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeError {
  /// It is shown before one that was written already, and that should have waited
  GoesBack,
  /// It is shown before the first time that the file has room for
  BeforeStart,
  /// It comes too long after the last one
  Gap,
  /// It lasts too long
  Duration,
}

/// Keeps the timestamps of one stream as FFmpeg's muxers need them: decode
/// timestamps go up, and none is later than its presentation timestamp.
#[derive(Clone)]
struct Timeline {
  rules: TimelineRules,
  /// How far a presentation timestamp may move because of that. Timestamps closer together than
  /// the units of the stream meet, and have to move apart again.
  tolerance: i64,
  max_lead: i64,
  last_dts: Option<i64>,
  /// The earliest decode timestamp for the next packet
  earliest: i64,
  /// The earliest time that the file has room for
  start: i64,
  /// How far decode timestamps moved back, since some hardware encoders give
  /// them later than the presentation
  shift: i64,
}

impl Timeline {
  fn new(rules: TimelineRules, tolerance: i64, max_lead: i64) -> Self {
    Self {
      rules,
      tolerance,
      // Leave enough of the limit for the steps that follow
      max_lead: max_lead.min(rules.limit / 2),
      last_dts: None,
      earliest: i64::MIN,
      start: i64::MIN,
      shift: 0,
    }
  }

  /// Return the presentation and decode timestamp to write.
  fn fit(&mut self, pts: i64, dts: i64) -> Result<(i64, i64), TimeError> {
    let shifted = dts.saturating_add(self.shift);
    let mut fitted = shifted.min(pts);
    if self.last_dts.is_none() {
      fitted = fitted.max(pts.saturating_sub(self.max_lead));
    }
    fitted = fitted.max(self.earliest);
    let shown = pts.max(fitted).max(self.start);
    if shown.saturating_sub(pts) > self.tolerance {
      return Err(if self.start.saturating_sub(pts) > self.tolerance {
        TimeError::BeforeStart
      } else {
        TimeError::GoesBack
      });
    }
    let step = self.last_dts.map_or(0, |last| fitted.saturating_sub(last));
    let lead = shown.saturating_sub(fitted);
    if step.max(lead) > self.rules.limit {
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
    if self.last_dts.is_none() {
      // FFmpeg adds the lead of the first packet to all decode timestamps, and holds this sum
      // against its limit
      self.rules.limit -= lead;
    }
    self.last_dts = Some(fitted);
    self.earliest = fitted.saturating_add(self.rules.min_step);
    Ok((shown, fitted))
  }
}

/// Turns the times of the chunks of one track into those of the packets in the file.
#[derive(Clone)]
pub struct TrackTimes {
  time_base: AVRational,
  /// Time that the container adds to all timestamps, in microseconds. They are rounded after that.
  offset: i64,
  /// See `push_picture`. The first chunks, held back until they tell how long a picture lasts. `None`
  /// after that
  opening: Option<Vec<ChunkTimes>>,
  order: DecodeOrder,
  timeline: Timeline,
  /// The time between the last two chunks in units of the stream. One that does not tell its
  /// duration lasts as long.
  step: i64,
  /// The one before it. After a pause this tells better how long a chunk lasts.
  step_before: i64,
  /// The earliest start of a picture that was taken for the one on screen at zero without knowing its
  /// duration, or 0. In microseconds
  guessed_start: i64,
}

impl TrackTimes {
  /// `usual_duration`: that of most chunks in microseconds
  pub fn new(time_base: AVRational, rules: TimelineRules, usual_duration: i64) -> Self {
    let units = |time| from_microseconds(time, time_base);
    Self {
      time_base,
      offset: 0,
      opening: Some(Vec::new()),
      order: DecodeOrder::default(),
      timeline: Timeline::new(rules, units(1_000).max(1), units(MAX_LEAD)),
      step: units(usual_duration),
      step_before: units(usual_duration),
      guessed_start: 0,
    }
  }

  pub fn time_base(&self) -> AVRational {
    self.time_base
  }

  /// See `DecodeOrder::declare_depth`.
  pub fn declare_depth(&mut self, depth: Option<u8>) {
    // The chunks that wait to open the track came with the depth so far. `None` allows any
    let waits = self.opening.as_ref().is_some_and(|held| !held.is_empty());
    let least = if waits { self.order.depth } else { Some(0) };
    let declared = usize::from(depth.unwrap_or(0)).min(MAX_REORDER);
    self.order.declared = self.order.declared.max(declared);
    let depth = least
      .zip(depth)
      .map(|(least, depth)| depth.max(least as u8));
    self.order.declare_depth(depth);
  }

  /// Set the time in microseconds that the container adds to all timestamps, before the first one.
  pub fn set_offset(&mut self, offset: i64) {
    self.offset = offset;
  }

  /// The time in units of the stream that the container adds to all timestamps
  pub fn offset(&self) -> i64 {
    self.units(self.offset)
  }

  /// Set the earliest time that the file has room for, in units of the stream.
  pub fn set_start(&mut self, start: i64) {
    self.timeline.start = start;
    if self.timeline.last_dts.is_none() {
      self.timeline.earliest = start;
    }
  }

  /// The earliest time in microseconds that the file has room for
  pub fn start(&self) -> i64 {
    self.microseconds(self.timeline.start)
  }

  /// Whether times are held back.
  pub fn is_holding(&self) -> bool {
    self.opening.as_ref().is_some_and(|held| !held.is_empty()) || self.order.is_holding()
  }

  /// The decode timestamp of the last packet
  pub fn last(&self) -> Option<i64> {
    self.timeline.last_dts
  }

  /// Leave one more decode timestamp unused between the last packet and the next.
  pub fn leave_room(&mut self) {
    if let Some(last) = self.timeline.last_dts {
      self.timeline.earliest = last.saturating_add(self.timeline.rules.min_step + 1);
    }
  }

  /// Take the times of the next chunk in decode order. Returns those of the packets that are
  /// ready, from the first one that was held back, and what to go on with. A chunk is refused
  /// right away, not when the times that are held back turn out not to fit.
  pub fn push(mut self, chunk: ChunkTimes) -> Result<(Self, Vec<Times>), TimeError> {
    self.check_duration(chunk)?;
    let ready = self.order.push(chunk);
    let ready = self.fit(ready)?;
    self.check_held()?;
    Ok((self, ready))
  }

  /// The same for a picture in a file with an edit list. FFmpeg's demuxer shows such a track early
  /// that starts before zero, unless the picture that is on screen at zero starts there. The first
  /// chunks wait until others tell how long their pictures last.
  pub fn push_picture(mut self, chunk: ChunkTimes) -> Result<(Self, Vec<Times>), TimeError> {
    self.check_duration(chunk)?;
    let ready = if let Some(held) = &mut self.opening {
      held.push(chunk);
      if held.len() < chunks_to_open(held, self.order.depth) {
        Vec::new()
      } else {
        self.open(false)
      }
    } else {
      self.show(chunk, chunk.duration)
    };
    let ready = self.fit(ready)?;
    self.check_held()?;
    Ok((self, ready))
  }

  fn check_duration(&self, chunk: ChunkTimes) -> Result<(), TimeError> {
    if self.units(chunk.duration) > self.timeline.rules.limit {
      return Err(TimeError::Duration);
    }
    Ok(())
  }

  fn check_held(&self) -> Result<(), TimeError> {
    if self.is_holding() {
      self.clone().release(false)?;
    }
    Ok(())
  }

  /// Let the first chunks go. `more`: they are fewer than it takes, and others are to come.
  fn open(&mut self, more: bool) -> Vec<Times> {
    let Some(held) = self.opening.take_if(|held| !held.is_empty()) else {
      return Vec::new();
    };
    if held[0].duration == 0
      && !more
      && held.iter().any(|chunk| chunk.pts < 0)
      && let Some(gap) = usual_gap(&held)
    {
      self.order.spacing = Some(gap);
      self.step = self.units(gap);
      self.step_before = self.step;
    }
    // A picture lasts until the next one, also when that comes after a pause that its duration does
    // not tell. With B-frames, others can still come before the last one.
    let mut starts: Vec<i64> = held.iter().map(|chunk| chunk.pts).collect();
    starts.sort_unstable();
    if self.order.depth != Some(0) {
      starts.pop();
    }
    let lasts = |chunk: &ChunkTimes| {
      let next = starts.iter().find(|&&start| start > chunk.pts);
      next.map_or(chunk.duration, |next| {
        next.saturating_sub(chunk.pts).max(chunk.duration)
      })
    };
    held
      .into_iter()
      .flat_map(|chunk| self.show(chunk, lasts(&chunk)))
      .collect()
  }

  /// Give a picture that is on screen at zero its start, and then its decode time. `duration` is 0 if
  /// nobody knows it.
  fn show(&mut self, mut chunk: ChunkTimes, duration: i64) -> Vec<Times> {
    chunk.pts = self.picture_start(chunk.pts, duration);
    self.order.push(chunk)
  }

  /// Return the times that are held back, if any. See `DecodeOrder::release`.
  pub fn release(&mut self, more: bool) -> Result<Vec<Times>, TimeError> {
    let mut next = self.clone();
    let mut ready = next.open(more);
    ready.extend(next.order.release(more));
    match next.fit(ready) {
      Ok(ready) => {
        *self = next;
        Ok(ready)
      }
      // No room for pictures that may come before these
      Err(_) if more => self.release(false),
      Err(error) => Err(error),
    }
  }

  /// Convert from microseconds to units of the stream.
  pub fn units(&self, time: i64) -> i64 {
    from_microseconds(time, self.time_base)
  }

  /// Convert from units of the stream to microseconds.
  pub fn microseconds(&self, time: i64) -> i64 {
    rescale_round(time, self.time_base, AVRational::MICROSECONDS)
  }

  /// The timestamp for a picture in a file with an edit list. FFmpeg's demuxer leaves out one that
  /// starts before zero and shows the next one at zero already, so the whole track is early. When a
  /// picture is on screen at zero, it starts there. Times that are less than a millisecond apart are
  /// taken for the same. `duration` is 0 if nobody said.
  fn picture_start(&mut self, timestamp: i64, duration: i64) -> i64 {
    if timestamp >= 0 {
      return timestamp;
    }
    let is_guess = duration == 0;
    let duration = if is_guess {
      self.microseconds(self.shorter_step())
    } else {
      duration
    };
    let is_on_screen = timestamp > -1_000 || timestamp.saturating_add(duration) > 1_000;
    // After a guess that was too long, those that are shown later cannot start before it. With
    // B-frames, those that are shown earlier can still come.
    if is_on_screen || is_guess && timestamp >= self.guessed_start {
      if is_guess {
        self.guessed_start = self.guessed_start.min(timestamp);
      }
      0
    } else {
      timestamp
    }
  }

  /// The last step, unless that was a pause
  fn shorter_step(&self) -> i64 {
    self.step.min(self.step_before)
  }

  /// The longest gap between two chunks in microseconds
  pub fn limit(&self) -> i64 {
    self.microseconds(self.timeline.rules.limit)
  }

  /// Convert from microseconds to the units of the stream.
  fn fit(&mut self, ready: Vec<Times>) -> Result<Vec<Times>, TimeError> {
    ready.into_iter().map(|times| self.fit_one(times)).collect()
  }

  fn fit_one(&mut self, times: Times) -> Result<Times, TimeError> {
    let convert = |time: i64| {
      self
        .units(time.saturating_add(self.offset))
        .saturating_sub(self.offset())
    };
    let (pts, dts) = (convert(times.pts), convert(times.dts));
    let last = self.timeline.last_dts;
    let (pts, dts) = self.timeline.fit(pts, dts)?;
    if let Some(last) = last.filter(|last| *last < dts) {
      self.step_before = std::mem::replace(&mut self.step, dts.saturating_sub(last));
    }
    let duration = match times.duration {
      // After a pause, the file would last too long by the length of the pause
      0 => self.shorter_step(),
      duration => self.units(duration),
    };
    Ok(Times { pts, dts, duration })
  }
}

/// How many chunks have to be there to tell when the pictures of a track start, with these at hand.
fn chunks_to_open(held: &[ChunkTimes], depth: Option<usize>) -> usize {
  if held.iter().any(|chunk| chunk.pts < 0) {
    return CHUNKS_FOR_SPACING;
  }
  let limit = depth.unwrap_or(MAX_REORDER) + 1;
  let is_reordered = depth != Some(0) && held.iter().all(|chunk| chunk.dts.is_none());
  // With explicit dts < 0 and pts > 0 on chunk 0, a leading picture with pts < 0 may still arrive
  // while decode timestamps stay negative.
  let may_lead_before_zero = depth != Some(0)
    && held
      .first()
      .is_some_and(|first| first.pts > 0 && first.dts.is_some_and(|dts| dts < 0))
    && held
      .last()
      .is_some_and(|last| last.dts.is_none_or(|dts| dts < 0));
  if is_reordered || may_lead_before_zero {
    // Another one may come that is shown before zero
    limit
  } else {
    1
  }
}

/// Convert `value` from `from` units to `to` units, rounding halves away from zero (matching
/// FFmpeg's `AV_ROUND_NEAR_INF`) and saturating to `i64`.
fn rescale_round(value: i64, from: AVRational, to: AVRational) -> i64 {
  let mut num = i128::from(from.num) * i128::from(to.den);
  let mut den = i128::from(to.num) * i128::from(from.den);
  if den == 0 {
    return 0;
  }
  if den < 0 {
    num = -num;
    den = -den;
  }
  let product = i128::from(value) * num;
  let rounded = if product >= 0 {
    (product + den / 2) / den
  } else {
    (product - den / 2) / den
  };
  rounded.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Convert microseconds to units of `time_base`.
pub fn from_microseconds(time: i64, time_base: AVRational) -> i64 {
  rescale_round(time, AVRational::MICROSECONDS, time_base)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn chunk(pts: i64, dts: Option<i64>) -> ChunkTimes {
    let duration = 10;
    ChunkTimes { pts, dts, duration }
  }

  fn times(packets: &[Times]) -> Vec<(i64, i64)> {
    packets.iter().map(|p| (p.pts, p.dts)).collect()
  }

  fn order(depth: Option<u8>) -> DecodeOrder {
    let mut order = DecodeOrder::default();
    order.declare_depth(depth);
    order
  }

  fn run(order: &mut DecodeOrder, pts: &[i64]) -> Vec<(i64, i64)> {
    let mut packets: Vec<Times> = pts
      .iter()
      .flat_map(|&pts| order.push(chunk(pts, None)))
      .collect();
    packets.extend(order.release(false));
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

  /// The SPS of some hardware encoders does not tell.
  #[test]
  fn a_new_description_may_leave_it_to_the_chunks_how_far_they_reorder() {
    let plain: Vec<i64> = (0..20).map(|i| i * 10 - 200).collect();
    for (declared, spacing) in [(0, 10), (1, 10), (3, 10), (0, 1)] {
      // Few chunks are all held until the end, or until the next description
      for gops in [1, 2, 12] {
        for next in [None, Some(None), Some(Some(0)), Some(Some(2))] {
          let mut order = order(Some(declared));
          let mut result: Vec<_> = plain
            .iter()
            .flat_map(|&pts| order.push(chunk(pts, None)))
            .collect();
          order.declare_depth(None);
          let first: Vec<i64> = pyramid(gops).iter().map(|pts| pts * spacing / 10).collect();
          result.extend(first.iter().flat_map(|&pts| order.push(chunk(pts, None))));
          let mut pts = [&plain[..], &first].concat();
          if let Some(depth) = next {
            order.declare_depth(depth);
            let start = pts.iter().max().unwrap() + 10;
            let last: Vec<i64> = match depth {
              Some(0) => (0..30).map(|i| start + i * 10).collect(),
              _ => pyramid(6).iter().map(|pts| start + pts).collect(),
            };
            result.extend(last.iter().flat_map(|&pts| order.push(chunk(pts, None))));
            pts.extend(last);
          }
          result.extend(order.release(false));
          check(&times(&result), &pts);
        }
      }
    }
  }

  #[test]
  fn only_as_many_packets_wait_as_are_reordered() {
    for (depth, held) in [(Some(0), 0), (Some(2), 2), (None, MAX_REORDER)] {
      let mut order = order(depth);
      for i in 0..held as i64 {
        assert!(order.push(chunk(i, None)).is_empty());
      }
      assert_eq!(order.is_holding(), held > 0);
      assert_eq!(order.push(chunk(50, None)).len(), held + 1);
      assert!(!order.is_holding());
      assert_eq!(order.push(chunk(51, None)).len(), 1);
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
          packets.extend(order.push(chunk(pts, None)));
          if i < flushed {
            packets.extend(order.release(true));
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
      result.extend(order.push(chunk(pts, dts)));
    }
    assert_eq!(times(&result), [(0, -20), (40, -10), (20, 0), (10, 10)]);
  }

  const MP4: TimelineRules = TimelineRules {
    min_step: 1,
    limit: 1000,
  };

  fn timeline(rules: TimelineRules) -> Timeline {
    Timeline {
      earliest: -20,
      start: -20,
      ..Timeline::new(rules, 3, 500)
    }
  }

  #[test]
  fn timeline_moves_decode_times_before_presentation_times() {
    let mut timeline = timeline(MP4);
    assert_eq!(timeline.fit(0, 0), Ok((0, 0)));
    assert_eq!(timeline.fit(40, 10), Ok((40, 10)));
    // too late: this and all later ones move back
    assert_eq!(timeline.fit(15, 20), Ok((15, 15)));
    assert_eq!(timeline.fit(50, 30), Ok((50, 25)));
  }

  #[test]
  fn timeline_does_not_decode_before_the_start_of_the_file() {
    let mut mp4 = timeline(MP4);
    assert_eq!(mp4.fit(0, -40), Ok((0, -20)));
    assert_eq!(mp4.fit(40, -30), Ok((40, -19)));
    let early = timeline(MP4).fit(-60, -60);
    assert_eq!(early, Err(TimeError::BeforeStart));
  }

  #[test]
  fn timeline_shows_nothing_before_the_start_of_the_file() {
    let rules = TimelineRules { min_step: 0, ..MP4 };
    let mut matroska = Timeline::new(rules, 3, 500);
    // The header can be written after the first packets, with decode times before its start
    assert_eq!(matroska.fit(0, -100), Ok((0, -100)));
    matroska.start = 0;
    assert_eq!(matroska.fit(-40, -40), Err(TimeError::BeforeStart));
    assert_eq!(matroska.fit(-2, -40), Ok((0, -40)));
  }

  #[test]
  fn timeline_only_moves_presentation_times_that_meet() {
    let mut mp4 = timeline(MP4);
    assert_eq!(mp4.fit(5, 5), Ok((5, 5)));
    assert_eq!(mp4.fit(5, 5), Ok((6, 6)));
    assert_eq!(mp4.fit(1, 1), Err(TimeError::GoesBack));
    // A refused packet leaves no trace
    assert_eq!(mp4.fit(7, 7), Ok((7, 7)));
    assert_eq!(mp4.fit(1008, 1008), Err(TimeError::Gap));
    assert_eq!(mp4.fit(1007, 1007), Ok((1007, 1007)));

    let mut matroska = timeline(TimelineRules { min_step: 0, ..MP4 });
    assert_eq!(matroska.fit(5, 5), Ok((5, 5)));
    assert_eq!(matroska.fit(5, 5), Ok((5, 5)));
  }

  #[test]
  fn the_lead_of_the_first_packet_counts_towards_the_limit() {
    let mut mp4 = timeline(MP4);
    assert_eq!(mp4.fit(30, 10), Ok((30, 10)));
    assert_eq!(mp4.fit(991, 991), Err(TimeError::Gap));
    assert_eq!(mp4.fit(991, 30), Ok((991, 30)));
    // Whatever a file says of it
    let mut late = Timeline {
      earliest: i64::MIN,
      start: i64::MIN,
      ..timeline(MP4)
    };
    assert_eq!(late.fit(0, -1_000_000), Ok((0, -500)));
    assert_eq!(late.fit(1, -900_000), Ok((1, -499)));
  }

  /// A track in units of `1 / 1000` s
  fn track(depth: Option<u8>) -> TrackTimes {
    track_with(depth, MP4)
  }

  fn track_with(depth: Option<u8>, rules: TimelineRules) -> TrackTimes {
    let rules = TimelineRules {
      limit: 30_000,
      ..rules
    };
    let mut times = TrackTimes::new(AVRational::new(1, 1000), rules, 40_000);
    times.declare_depth(depth);
    times
  }

  fn at(ms: i64, duration: i64) -> ChunkTimes {
    ChunkTimes {
      pts: ms * 1000,
      dts: None,
      duration,
    }
  }

  #[test]
  fn a_chunk_without_a_duration_lasts_as_long_as_the_one_before() {
    let matroska = TimelineRules { min_step: 0, ..MP4 };
    for rules in [MP4, matroska] {
      let durations = |starts: &[i64]| {
        let mut times = track_with(Some(0), rules);
        let mut durations = Vec::new();
        for &start in starts {
          let (next, ready) = times.push(at(start, 0)).unwrap();
          times = next;
          durations.extend(ready.iter().map(|packet| packet.duration));
        }
        durations
      };
      assert_eq!(durations(&[0]), [40]);
      assert_eq!(durations(&[0, 1000, 2000])[2], 1000);
      let paused = durations(&[0, 40, 80, 5000, 5040]);
      assert_eq!(paused, [40, 40, 40, 40, 40]);
    }
  }

  #[test]
  fn a_picture_waits_until_it_is_clear_how_long_it_lasts() {
    // 100 ms each, in the order I P B b b
    let order = [0, 4, 2, 1, 3, 8, 6, 5, 7, 12];
    let start = -250_000;
    let mut times = track(Some(2));
    let mut packets = Vec::new();
    for (i, picture) in order.into_iter().enumerate() {
      let chunk = ChunkTimes {
        pts: start + picture * 100_000,
        dts: None,
        duration: 0,
      };
      let (next, ready) = times.push_picture(chunk).unwrap();
      times = next;
      packets.extend(ready);
      assert_eq!(times.is_holding(), i < 7);
      assert_eq!(packets.is_empty(), i < 7);
    }
    let pts: Vec<i64> = packets.iter().map(|packet| packet.pts).collect();
    assert_eq!(pts, [-250, 150, 0, -150, 50, 550, 350, 250, 450, 950]);
    // The decode times start as long before it as pictures last, not later: the length of the file
    // counts from there.
    assert_eq!((packets[0].dts, packets[1].dts), (-450, -350));

    // Nothing waits when it is known, or does not matter.
    for (pts, duration, dts) in [
      (250_000, 40_000, None),
      (0, 0, None),
      (0, 0, Some(-100_000)),
    ] {
      let depth = if dts.is_some() { 2 } else { 0 };
      let chunk = ChunkTimes { pts, dts, duration };
      let (times, ready) = track(Some(depth)).push_picture(chunk).unwrap();
      assert_eq!((ready.len(), times.is_holding()), (1, false));
    }
  }

  /// The start of each picture in the file, in milliseconds
  fn opened(mut times: TrackTimes, pts: &[i64], duration: i64) -> Vec<i64> {
    let mut packets = Vec::new();
    for &pts in pts {
      let (next, ready) = times.push_picture(at(pts, duration)).unwrap();
      times = next;
      packets.extend(ready);
    }
    packets.extend(times.release(false).unwrap());
    packets.iter().map(|packet| packet.pts).collect()
  }

  #[test]
  fn a_picture_lasts_through_a_pause() {
    let steady = |start: i64| (0..12).map(move |i| start + i * 20);
    // Encoders give every picture the usual duration, also before a pause
    for duration in [0, 10_000] {
      // The first one is on screen for 500 ms
      let pts: Vec<i64> = std::iter::once(-30).chain(steady(470)).collect();
      let shown = opened(track(Some(0)), &pts, duration);
      assert_eq!((shown[0], &shown[1..]), (0, &pts[1..]));
      // The third one of I P B B is. The last one that came so far does not tell.
      let pts = [-50, -10, -40, -30, 550, 510, 530, 610, 570, 590];
      let shown = opened(track(Some(2)), &pts, duration);
      assert_eq!(shown[..5], [-50, 0, -40, -30, 550]);
      // The first one is shown after two others
      let pts = [500, -30, 480, 560, 520, 540, 620, 580, 600];
      let shown = opened(track(Some(2)), &pts, duration);
      assert_eq!(shown[..4], [500, 0, 480, 560]);
    }
  }

  #[test]
  fn chunks_that_wait_keep_their_reordering_when_the_next_ones_have_none() {
    let mut times = track(Some(2));
    let mut packets = Vec::new();
    for (i, pts) in [-30, 90, 10, 50, 130, 170, 210, 250, 290, 330]
      .into_iter()
      .enumerate()
    {
      if i == 4 {
        times.declare_depth(Some(0));
      }
      let (next, ready) = times.push_picture(at(pts, 0)).unwrap();
      times = next;
      packets.extend(ready);
    }
    assert_eq!(packets.len(), 10);
    assert!(packets.windows(2).all(|pair| pair[0].dts < pair[1].dts));
    assert!(packets.iter().all(|packet| packet.dts <= packet.pts));
  }

  #[test]
  fn reordering_that_is_declared_while_chunks_wait_counts() {
    for waiting in 1..=20 {
      let mut times = track(None);
      let mut count = 0;
      let mut push = |times: TrackTimes, picture: i64| {
        let (next, ready) = times.push_picture(at(picture * 40, 0)).unwrap();
        count += ready.len();
        next
      };
      for picture in 0..waiting {
        times = push(times, picture);
      }
      times.declare_depth(Some(1));
      for picture in [0, 2, 1, 4, 3, 6, 5, 8, 7] {
        times = push(times, waiting + picture);
      }
      count += times.release(false).unwrap().len();
      assert_eq!(count as i64, waiting + 9);
    }
  }

  #[test]
  fn the_picture_on_screen_at_zero_starts_there() {
    let mut times = track(Some(0));
    assert_eq!(times.picture_start(-30_000, 20_000), -30_000);
    assert_eq!(times.picture_start(-10_000, 20_000), 0);
    assert_eq!(times.picture_start(-10_000, 5_000), -10_000);
    assert_eq!(times.picture_start(5_000, 0), 5_000);
    // Without a duration it is a guess of 40 ms. When that is too long, no picture starts before
    // the one that was moved.
    assert_eq!(times.picture_start(-50_000, 0), -50_000);
    assert_eq!(times.picture_start(-30_000, 0), 0);
    times.step = 10;
    assert_eq!(times.picture_start(-20_000, 0), 0);
    // B-frames that are shown before that one stay there.
    assert_eq!(times.picture_start(-40_000, 0), -40_000);

    // The last picture did not last as long as the pause before it.
    let mut times = track(Some(0));
    for start in [-9_000, -8_960, -4_000] {
      times = times.push(at(start, 0)).unwrap().0;
    }
    assert_eq!(times.picture_start(-3_960_000, 0), -3_960_000);
  }

  #[test]
  fn decode_times_without_durations_are_not_further_apart_than_pictures() {
    // I P B b b at 30 fps
    let pts = [0, 133_333, 66_667, 33_333, 100_000];
    let mut order = order(Some(2));
    let mut result = Vec::new();
    for pts in pts {
      let duration = 0;
      result.extend(order.push(ChunkTimes {
        duration,
        ..chunk(pts, None)
      }));
    }
    let dts: Vec<i64> = result.iter().map(|packet| packet.dts).collect();
    assert_eq!(dts, [-66_666, -33_333, 0, 33_333, 66_667]);
  }

  #[test]
  fn a_chunk_that_does_not_fit_is_refused_at_once() {
    for depth in [Some(2), None] {
      for duration in [0, 40_000, 29_000_000] {
        for (jump, error) in [
          (-100_000, TimeError::GoesBack),
          (i64::MIN >> 11, TimeError::GoesBack),
          (50_000, TimeError::Gap),
          (i64::MAX >> 11, TimeError::Gap),
        ] {
          // Where the first ones are held back, and where they are written
          for before in [1, 2, 3, 20] {
            let mut times = track(depth);
            let mut packets = Vec::new();
            for i in 0..before {
              let duration = if i == 0 { duration } else { 0 };
              let (next, ready) = times.push(at(i * 40, duration)).unwrap();
              times = next;
              packets.extend(ready);
            }
            let refused = times.clone().push(at(jump, 0));
            assert_eq!(refused.err(), Some(error), "{depth:?} {jump} {before}");
            packets.extend(times.release(true).unwrap());
            let pts: Vec<i64> = packets.iter().map(|packet| packet.pts).collect();
            assert_eq!(pts, (0..before).map(|i| i * 40).collect::<Vec<_>>());
            assert!(packets.windows(2).all(|w| w[1].dts - w[0].dts <= 30_000));
          }
        }
      }
    }
    let error = track(None).push(at(0, 30_001_000)).err();
    assert_eq!(error, Some(TimeError::Duration));
  }

  #[test]
  fn a_chunk_that_does_not_fit_after_a_new_description_is_refused_at_once() {
    for push in [TrackTimes::push, TrackTimes::push_picture] {
      for held in [0, 1, 5] {
        let mut times = track(Some(0));
        let mut packets = Vec::new();
        for i in 0..20 + held {
          if i == 20 {
            times.declare_depth(None);
          }
          let (next, ready) = push(times, at(i * 40, 0)).unwrap();
          times = next;
          packets.extend(ready);
        }
        assert_eq!(packets.len(), 20);
        if held == 0 {
          times.declare_depth(None);
        }
        let refused = push(times.clone(), at(400, 0)).err();
        assert_eq!(refused, Some(TimeError::GoesBack), "{held}");
        let refused = push(times.clone(), at(60_000, 0)).err();
        assert_eq!(refused, Some(TimeError::Gap), "{held}");
        let (mut times, ready) = push(times, at((20 + held) * 40, 0)).unwrap();
        packets.extend(ready);
        packets.extend(times.release(true).unwrap());
        let pts: Vec<i64> = packets.iter().map(|packet| packet.pts).collect();
        assert_eq!(pts, (0..=20 + held).map(|i| i * 40).collect::<Vec<_>>());
      }
    }
  }

  #[test]
  fn times_after_a_flush_leave_room_once() {
    let mut times = track(Some(0));
    let push = |times: &mut TrackTimes, ms| {
      let (next, ready) = times.clone().push(at(ms, 0)).unwrap();
      *times = next;
      ready[0].dts
    };
    times.leave_room();
    assert_eq!(push(&mut times, 5), 5);
    times.leave_room();
    times.leave_room();
    assert_eq!(push(&mut times, 6), 7);
    assert_eq!(push(&mut times, 8), 8);
  }

  #[test]
  fn an_offset_of_the_container_counts_before_rounding() {
    let mut times = track(Some(0));
    times.set_offset(6_500);
    assert_eq!(times.offset(), 7);
    // 6.5 ms before 20 ms, which is 20 ms again when the container adds its 7
    let (_, ready) = times
      .push(ChunkTimes {
        pts: 13_500,
        dts: Some(13_500),
        duration: 0,
      })
      .unwrap();
    assert_eq!(ready[0].pts, 13);
  }

  #[test]
  fn rescale_rounds_half_away_from_zero_and_saturates() {
    let ms = AVRational::new(1, 1_000);
    let fine = AVRational::new(1, 10_000_000);
    assert_eq!(from_microseconds(6_500, ms), 7);
    assert_eq!(from_microseconds(-6_500, ms), -7);
    assert_eq!(from_microseconds(500, ms), 1);
    assert_eq!(from_microseconds(-500, ms), -1);
    assert_eq!(from_microseconds(499, ms), 0);
    assert_eq!(from_microseconds(-499, ms), 0);
    // Overflow saturates instead of wrapping to i64::MIN
    assert_eq!(from_microseconds(i64::MAX, fine), i64::MAX);
    assert_eq!(from_microseconds(i64::MIN, fine), i64::MIN);
    // Zero denominator never panics
    assert_eq!(from_microseconds(1_000, AVRational::new(1, 0)), 0);
    assert_eq!(from_microseconds(1_000, AVRational::new(0, 1)), 0);
    // Matroska limit (i64::MAX / 2 ms) saturates cleanly to i64::MAX us
    let matroska = TrackTimes::new(
      ms,
      TimelineRules {
        min_step: 0,
        limit: i64::MAX / 2,
      },
      40_000,
    );
    assert_eq!(matroska.limit(), i64::MAX);
    assert_eq!(matroska.microseconds(i64::MAX), i64::MAX);
    assert_eq!(matroska.microseconds(i64::MIN), i64::MIN);
    // fit_one does not underflow when subtracting a positive offset from i64::MIN units
    let mut extreme = TrackTimes::new(
      fine,
      TimelineRules {
        min_step: 0,
        limit: i64::MAX / 2,
      },
      40_000,
    );
    extreme.set_offset(1_000);
    let _ = extreme.push(ChunkTimes {
      pts: i64::MIN,
      dts: Some(i64::MIN),
      duration: 0,
    });
  }

  #[test]
  fn explicit_negative_dts_with_positive_pts_waits_for_leading_pictures() {
    // Open GOP with explicit dts < 0, pts > 0 on chunk 0 followed by a leading B-frame with pts < 0
    let mut times = track(Some(2));
    let (next, ready) = times
      .push_picture(ChunkTimes {
        pts: 80_000,
        dts: Some(-80_000),
        duration: 40_000,
      })
      .unwrap();
    times = next;
    assert!(ready.is_empty());
    assert!(times.is_holding());

    let (next, ready) = times
      .push_picture(ChunkTimes {
        pts: -40_000,
        dts: Some(-40_000),
        duration: 20_000,
      })
      .unwrap();
    times = next;
    // Now a pts < 0 chunk is present: opening waits for CHUNKS_FOR_SPACING and preserves pts < 0
    assert!(ready.is_empty());
    assert!(times.is_holding());
    let released = times.release(false).unwrap();
    assert!(released.iter().any(|packet| packet.pts < 0), "{released:?}");

    // Opens immediately once dts reaches 0 with no pts < 0
    let mut times = track(Some(2));
    let (next, ready) = times
      .push_picture(ChunkTimes {
        pts: 80_000,
        dts: Some(-80_000),
        duration: 40_000,
      })
      .unwrap();
    times = next;
    assert!(ready.is_empty());
    let (next, ready) = times
      .push_picture(ChunkTimes {
        pts: 40_000,
        dts: Some(-40_000),
        duration: 40_000,
      })
      .unwrap();
    times = next;
    assert!(ready.is_empty());
    let (times, ready) = times
      .push_picture(ChunkTimes {
        pts: 0,
        dts: Some(0),
        duration: 40_000,
      })
      .unwrap();
    assert_eq!(ready.len(), 3);
    assert!(!times.is_holding());

    // Bounded by depth + 1 even if dts stays negative
    let mut times = track(Some(2));
    for (i, dts) in [-120_000, -80_000, -40_000].into_iter().enumerate() {
      let (next, ready) = times
        .push_picture(ChunkTimes {
          pts: 40_000 + i as i64 * 40_000,
          dts: Some(dts),
          duration: 40_000,
        })
        .unwrap();
      times = next;
      assert_eq!(ready.len(), if i < 2 { 0 } else { 3 });
      assert_eq!(times.is_holding(), i < 2);
    }
  }
}
