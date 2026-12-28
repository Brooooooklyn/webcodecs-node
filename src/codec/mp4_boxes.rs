//! What the boxes of an MP4 file say that FFmpeg's demuxer does not tell

use super::io_buffer::InputStream;
use crate::ffi::AVRational;
use crate::ffi::avutil::av_rescale_q;
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Seek};
use std::iter::{repeat, repeat_n};
use std::ops::Range;

/// How many boxes are looked at in another one, and at the top of a file before the `moov` box. Each
/// one can cost a read of its own.
const MAX_BOXES: usize = 10_000;

/// How many are looked at after the `moov` box. Every picture can have two.
const MAX_FRAGMENT_BOXES: usize = 1 << 20;

/// How many tracks can have fragments that are looked at. FFmpeg refuses files with more tracks.
const MAX_TRACKS: usize = 1000;

/// What is read at once, a page of most operating systems
const READ_SIZE: usize = 4096;

/// The most that is read of a list. A single fragment of some hours has a few megabytes.
const MAX_LIST_SIZE: u64 = 16 << 20;

/// The most that is read of the start of a table of samples, and of its end
const MAX_TABLE_SIZE: u64 = 64 << 10;

/// The most pictures that are decoded after one that is shown later
const MOST_REORDERED: usize = 16;

/// What a file of ISO base media boxes holds
pub enum Contents {
  /// An AVIF or HEIF image: it has a `meta` box, but no movie
  Image,
  Movie(Movie),
}

/// Fragments behind an index that ends where the file does. FFmpeg does not read on there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LateFragments {
  /// The position of the index
  pub index: u64,
  /// The position of the last fragment, if it is the only one behind the index
  pub single: Option<u64>,
}

/// What a movie says of its timing
#[derive(Debug, Default)]
pub struct Movie {
  /// Whether samples can come in fragments after the header
  pub is_fragmented: bool,
  /// The fragments that FFmpeg reads only when it gets there, and not when it opens the file
  pub late_fragments: Option<LateFragments>,
  /// Units of a second for the durations of edits. 0 when it is not known.
  time_scale: i32,
  tracks: Vec<Track>,
}

#[derive(Debug, Default)]
struct Track {
  id: u32,
  /// Whether `stsd` declares a VP8 (`vp08`) or VP9 (`vp09`) sample entry
  is_vpx: bool,
  edits: Vec<Edit>,
  /// How many samples the header has
  samples: u32,
  /// How long it takes to decode each of them, and how much later it is shown
  durations: Table,
  offsets: Table,
  /// The duration of samples in fragments that do not name one
  default_duration: u32,
  /// When the samples in the last fragments end, in the time of the media
  fragments_end: Option<i64>,
  /// How many samples were looked at for that
  fragment_samples: u64,
  /// For VP8/VP9 fragmented tracks: `(last_sample_media_dts, last_sample_duration, end)` of the
  /// previous fragment seen in forward order
  last_fragment: Option<(i64, i64, i64)>,
  /// For VP8/VP9 fragmented tracks: `(last_sample_media_dts, last_sample_duration)` at fragment
  /// boundaries where the next fragment's `tfdt` jumps ahead of where the previous one ended
  gap_durations: Vec<(i64, i64)>,
  /// Whether any VP8/VP9 fragment overlapped a previous fragment (`tfdt < prev_end`) or omitted
  /// `tfdt`, making DTS keys ambiguous across fragments
  vpx_dts_ambiguous: bool,
}

/// An entry of an edit list. These say what is shown of the media of a track, one after the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edit {
  duration: i64,
  /// From where on, in units of the track. -1 is a time in which nothing is shown.
  media_time: i64,
}

impl Edit {
  /// Whether it is a time in which nothing is shown
  fn is_empty(&self) -> bool {
    self.media_time == -1
  }
}

/// How many samples in a row have which value
type Run = (u32, u32);

/// The start and the end of a table with a value for each sample
#[derive(Debug, Default)]
struct Table {
  first: Vec<Run>,
  last: Vec<Run>,
  is_whole: bool,
}

impl Movie {
  /// When a track ends, in units of the track from zero: with its last sample, or with its last edit if
  /// that is earlier. `None` when the boxes do not tell.
  ///
  /// `duration` is what FFmpeg has from the header: how long it takes to decode the samples, or how long
  /// the edits are if that is less. The result fits to the timestamps that FFmpeg gives the packets.
  pub fn end_of_track(
    &self,
    id: u32,
    time_base: AVRational,
    is_video: bool,
    duration: i64,
  ) -> Option<i64> {
    let mut found = self.tracks.iter().filter(|track| track.id == id);
    let (Some(track), None) = (found.next(), found.next()) else {
      return None;
    };
    if track.is_empty() {
      // FFmpeg gives it the end of the index
      return self.late_fragments.map(|_| 0);
    }
    if self.time_scale == 0 && !track.edits.is_empty() {
      return None;
    }
    let movie_units = AVRational::new(1, self.time_scale.max(1));
    // SAFETY: only computes
    let units = |edit: &Edit| unsafe { av_rescale_q(edit.duration, movie_units, time_base) };
    let edited = track.edits.iter().map(units).fold(0, i64::saturating_add);
    // FFmpeg's duration can be that of an index in other units, or of a shorter track. But hours for
    // seconds are damage.
    let is_plausible = |end: &i64| duration == 0 || end / 100 <= duration;
    let known = track.fragments_end.filter(is_plausible);
    let media_end = match known.or_else(|| track.end_in_header(duration)) {
      Some(end) => end,
      // The media are longer than all edits
      None if track.fragment_samples == 0 && (1..=duration).contains(&edited) => {
        return Some(duration);
      }
      None => duration.saturating_add(track.extra_time()),
    };
    let is_in_header = track.fragment_samples == 0;
    let edits = match &track.edits[..] {
      all if is_in_header => all,
      // FFmpeg only uses these for fragments
      [empty, next, ..] if empty.is_empty() && !next.is_empty() => &track.edits[..2],
      all => &all[..all.len().min(1)],
    };
    let count = edits.iter().filter(|edit| !edit.is_empty()).count();
    let mut end = 0_i64;
    let mut shown = 0_i64;
    let mut is_first = true;
    for edit in edits {
      if edit.is_empty() {
        end = end.saturating_add(units(edit));
        continue;
      }
      let mut start = edit.media_time.max(0);
      if is_video && is_first && is_in_header {
        start = track.first_shown(start);
      }
      is_first = false;
      // Some edits claim more than there is
      let mut length = media_end.saturating_sub(start).max(0);
      // One without a duration is for all that follows, but not one of several
      if is_in_header && (edit.duration > 0 || count > 1) {
        length = length.min(units(edit));
      }
      shown = shown.saturating_add(length);
      end = end.saturating_add(length);
    }
    if count == 0 {
      shown = media_end;
      end = end.saturating_add(media_end);
    }
    (shown > 0).then_some(end)
  }

  /// For a VP8 or VP9 fragmented track, the exact `(dts, duration)` (in FFmpeg's stream time base,
  /// including any edit-list shift) of fragment-end samples followed by a timestamp discontinuity.
  pub fn fragment_gap_durations(&self, id: u32, time_base: AVRational) -> HashMap<i64, i64> {
    let mut found = self.tracks.iter().filter(|track| track.id == id);
    let (Some(track), None) = (found.next(), found.next()) else {
      return HashMap::new();
    };
    if track.vpx_dts_ambiguous
      || track.gap_durations.is_empty()
      || time_base.num <= 0
      || time_base.den <= 0
    {
      return HashMap::new();
    }
    if self.time_scale == 0 && !track.edits.is_empty() {
      return HashMap::new();
    }
    let units = |edit: &Edit| {
      let num = i128::from(edit.duration) * i128::from(time_base.den);
      let den = i128::from(self.time_scale.max(1)) * i128::from(time_base.num);
      let rounded = if num >= 0 {
        (num + den / 2) / den
      } else {
        (num - den / 2) / den
      };
      rounded.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    };
    let shift = match &track.edits[..] {
      [empty, next, ..] if empty.is_empty() && !next.is_empty() => {
        units(empty).saturating_sub(next.media_time.max(0))
      }
      [empty, ..] if empty.is_empty() => units(empty),
      [first, ..] => first.media_time.max(0).saturating_neg(),
      [] => 0,
    };
    let mut by_dts: HashMap<i64, Option<i64>> = HashMap::new();
    for &(dts, duration) in &track.gap_durations {
      let key = dts.saturating_add(shift);
      by_dts
        .entry(key)
        .and_modify(|existing| {
          if *existing != Some(duration) {
            *existing = None;
          }
        })
        .or_insert(Some(duration));
    }
    by_dts
      .into_iter()
      .filter_map(|(dts, duration)| duration.map(|d| (dts, d)))
      .collect()
  }

  /// Read a fragment of a VP8/VP9 track in forward order, tracking both where the track ends and
  /// any discontinuity between consecutive fragments.
  fn read_vpx_track_fragment(
    &mut self,
    input: &mut BufReader<impl Read + Seek>,
    range: Range<u64>,
  ) -> io::Result<()> {
    let mut track = None;
    let mut duration = 0;
    let mut start = None;
    let (mut durations, mut offsets) = (Vec::new(), Vec::new());
    for (kind, content) in boxes(input, range)? {
      match &kind {
        b"tfhd" => {
          let content = read_content(input, content, 24)?;
          let id = u32_at(&content, 4);
          let found = self
            .tracks
            .iter_mut()
            .find(|track| Some(track.id) == id && track.is_vpx);
          let Some(found) = found else {
            return Ok(());
          };
          duration = found.default_duration;
          track = Some(found);
          let flags = u32_at(&content, 0).unwrap_or(0);
          // What can come before the duration
          let at = 8 + optional(flags, 0x1) * 2 + optional(flags, 0x2);
          if flags & 0x8 != 0 {
            duration = u32_at(&content, at).unwrap_or(duration);
          }
        }
        b"tfdt" => start = time_at(&read_content(input, content, 12)?, 4),
        b"trun" => {
          let content = read_content(input, content, MAX_LIST_SIZE)?;
          parse_samples(&content, duration, &mut durations, &mut offsets);
        }
        _ => {}
      }
    }
    let Some(track) = track else {
      return Ok(());
    };
    let Some(&(_, last_dur)) = durations.iter().rev().find(|&&(count, _)| count > 0) else {
      return Ok(());
    };
    let samples = durations.iter().map(|&(count, _)| u64::from(count)).sum();
    let total_dur = total(durations.iter().copied());
    let last_dur = i64::from(last_dur);
    if let Some(start) = start {
      if let Some((prev_last_dts, prev_last_dur, prev_end)) = track.last_fragment {
        if start < prev_end {
          track.vpx_dts_ambiguous = true;
        } else if start > prev_end
          && prev_last_dur > 0
          && track.gap_durations.len() < MAX_FRAGMENT_BOXES
        {
          track.gap_durations.push((prev_last_dts, prev_last_dur));
        }
      }
      let end = start.saturating_add(total_dur);
      track.last_fragment = Some((end.saturating_sub(last_dur), last_dur, end));
      let end_with_extra = end.saturating_add(extra_time(&durations, &offsets));
      track.fragments_end = track.fragments_end.max(Some(end_with_extra));
      track.fragment_samples = track.fragment_samples.saturating_add(samples);
    } else {
      // Without `tfdt`, FFmpeg can derive the fragment's decode time from `sidx` (potentially
      // reusing an earlier DTS); disable DTS-only gap overrides for this track.
      track.vpx_dts_ambiguous = true;
      track.last_fragment = None;
      track.fragments_end = None;
      track.fragment_samples = u64::MAX;
      track.durations.last = durations;
      track.offsets.last = offsets;
    }
    Ok(())
  }

  /// Read what a fragment has of one track. The fragments have to come from the last one on.
  fn read_track_fragment(
    &mut self,
    input: &mut BufReader<impl Read + Seek>,
    range: Range<u64>,
  ) -> io::Result<()> {
    let mut track = None;
    let mut duration = 0;
    let mut start = None;
    let (mut durations, mut offsets) = (Vec::new(), Vec::new());
    for (kind, content) in boxes(input, range)? {
      match &kind {
        b"tfhd" => {
          let content = read_content(input, content, 24)?;
          let id = u32_at(&content, 4);
          let found = self.tracks.iter_mut().find(|track| Some(track.id) == id);
          let Some(found) = found.filter(|track| !track.is_vpx && !track.is_end_sure()) else {
            return Ok(());
          };
          duration = found.default_duration;
          track = Some(found);
          let flags = u32_at(&content, 0).unwrap_or(0);
          // What can come before the duration
          let at = 8 + optional(flags, 0x1) * 2 + optional(flags, 0x2);
          if flags & 0x8 != 0 {
            duration = u32_at(&content, at).unwrap_or(duration);
          }
        }
        b"tfdt" => start = time_at(&read_content(input, content, 12)?, 4),
        b"trun" => {
          let content = read_content(input, content, MAX_LIST_SIZE)?;
          parse_samples(&content, duration, &mut durations, &mut offsets);
        }
        _ => {}
      }
    }
    let Some(track) = track.filter(|_| !durations.is_empty()) else {
      return Ok(());
    };
    let samples = durations.iter().map(|&(count, _)| u64::from(count)).sum();
    if let Some(start) = start {
      let end = start.saturating_add(total(durations.iter().copied()));
      let end = end.saturating_add(extra_time(&durations, &offsets));
      track.fragments_end = track.fragments_end.max(Some(end));
      track.fragment_samples = track.fragment_samples.saturating_add(samples);
    } else {
      // Old files do not say it. The ones before end earlier.
      track.fragment_samples = u64::MAX;
      track.durations.last = durations;
      track.offsets.last = offsets;
    }
    Ok(())
  }
}

impl Track {
  /// Whether there are no samples at all
  fn is_empty(&self) -> bool {
    self.samples == 0 && self.fragment_samples == 0
  }

  /// When the samples in the header end, in the time of the media. `None` when there are more, their table
  /// is too long to read all of it, or damaged: FFmpeg's `duration` is a bit shorter at most.
  fn end_in_header(&self, duration: i64) -> Option<i64> {
    let mut left = self.samples;
    let decoded = total(self.durations.first.iter().map(|&(count, value)| {
      let count = count.min(left);
      left -= count;
      (count, value)
    }));
    let is_plausible = duration == 0 || (duration..=duration.saturating_mul(2)).contains(&decoded);
    let is_known = self.durations.is_whole && self.fragment_samples == 0 && is_plausible;
    is_known.then(|| decoded.saturating_add(self.extra_time()))
  }

  /// See `extra_time()`
  fn extra_time(&self) -> i64 {
    extra_time(&self.durations.last, &self.offsets.last)
  }

  /// When the first picture is shown that does not come before `time`, both in the time of the media.
  /// FFmpeg lets the video start with it.
  fn first_shown(&self, time: i64) -> i64 {
    let mut decoded = 0_i64;
    let samples = samples(self.durations.first.iter(), self.offsets.first.iter());
    let shown = samples
      .take(MAX_TABLE_SIZE as usize)
      .map(|(duration, offset)| {
        let shown = decoded.saturating_add(offset);
        decoded = decoded.saturating_add(duration);
        shown
      });
    shown.filter(|shown| *shown >= time).min().unwrap_or(time)
  }

  /// Whether no earlier fragment can have a sample that ends later than those that were looked at
  fn is_end_sure(&self) -> bool {
    self.fragment_samples > MOST_REORDERED as u64
  }
}

/// The duration of each sample, and how much later than it is decoded it is shown
fn samples<'a>(
  durations: impl Iterator<Item = &'a Run>,
  offsets: impl Iterator<Item = &'a Run>,
) -> impl Iterator<Item = (i64, i64)> {
  let each = |&(count, value): &Run| repeat_n(value, count as usize);
  // Many tracks have no offsets
  let offsets = offsets.flat_map(each).chain(repeat(0));
  // These have a sign, also where the box says something else
  let sample = |(duration, offset): (u32, u32)| (duration.into(), (offset as i32).into());
  durations.flat_map(each).zip(offsets).map(sample)
}

/// How long all samples take
fn total(durations: impl Iterator<Item = Run>) -> i64 {
  let each = durations.map(|(count, duration)| i64::from(count).saturating_mul(duration.into()));
  each.fold(0, i64::saturating_add)
}

/// How much later the last picture ends than the time that it takes to decode all samples. These are the
/// last ones.
fn extra_time(durations: &[Run], offsets: &[Run]) -> i64 {
  let last: Vec<_> = samples(durations.iter().rev(), offsets.iter().rev())
    .take(MOST_REORDERED + 1)
    .collect();
  // More than that is damage
  let longest = last.iter().map(|(duration, _)| *duration).max();
  let most = longest.unwrap_or(0) * MOST_REORDERED as i64;
  let mut later = 0;
  let mut extra = None;
  for (duration, offset) in last {
    let offset = if offset.abs() <= most { offset } else { 0 };
    extra = extra.max(Some(offset - later));
    later += duration;
  }
  extra.unwrap_or(0)
}

/// Read what `input` holds. An error when there are too many boxes to tell.
///
/// FFmpeg without our patches makes a track of each picture and tile in an image. Some broken ones
/// keep it busy for ever, and others take gigabytes.
pub fn read(input: &mut impl InputStream) -> io::Result<Contents> {
  let size = input.size()?;
  let is_seekable = input.is_seekable();
  let mut input = BufReader::with_capacity(READ_SIZE, input);
  let mut position = 0;
  let mut has_meta = false;
  for _ in 0..MAX_BOXES {
    let Some((kind, content)) = box_at(&mut input, position, size)? else {
      return Ok(if has_meta {
        Contents::Image
      } else {
        Contents::Movie(Movie::default())
      });
    };
    if &kind == b"moov" {
      let after = content.end;
      // From here on FFmpeg may read what this cannot
      let mut movie = read_movie(&mut input, content).unwrap_or_default();
      if movie.is_fragmented
        && is_seekable
        && movie.tracks.len() <= MAX_TRACKS
        && read_fragments(&mut input, after..size, &mut movie).is_err()
      {
        movie.tracks.clear();
      }
      return Ok(Contents::Movie(movie));
    }
    has_meta |= &kind == b"meta";
    position = content.end;
  }
  if has_meta {
    return Ok(Contents::Image);
  }
  let message = format!("The input has more than {MAX_BOXES} boxes before its moov box");
  Err(io::Error::new(io::ErrorKind::InvalidData, message))
}

fn read_movie(input: &mut BufReader<impl Read + Seek>, moov: Range<u64>) -> io::Result<Movie> {
  let mut movie = Movie::default();
  let mut defaults = Vec::new();
  for (kind, content) in boxes(input, moov)? {
    match &kind {
      b"mvhd" => {
        let time_scale = after_times(&read_content(input, content, 24)?);
        movie.time_scale = time_scale.and_then(|v| v.try_into().ok()).unwrap_or(0);
      }
      b"trak" => movie.tracks.push(read_track(input, content)?),
      b"mvex" => {
        movie.is_fragmented = true;
        defaults = boxes(input, content)?;
      }
      _ => {}
    }
  }
  for (kind, content) in defaults {
    let content = read_content(input, content, 16)?;
    let id = u32_at(&content, 4).filter(|_| &kind == b"trex");
    let track = movie.tracks.iter_mut().find(|track| Some(track.id) == id);
    if let (Some(track), Some(duration)) = (track, u32_at(&content, 12)) {
      track.default_duration = duration;
    }
  }
  Ok(movie)
}

fn read_track(input: &mut BufReader<impl Read + Seek>, trak: Range<u64>) -> io::Result<Track> {
  let mut track = Track::default();
  let mut inside = boxes(input, trak)?;
  while let Some((kind, content)) = inside.pop() {
    match &kind {
      b"edts" | b"mdia" | b"minf" | b"stbl" => inside.extend(boxes(input, content)?),
      b"tkhd" => {
        track.id = after_times(&read_content(input, content, 24)?).unwrap_or(0);
      }
      b"elst" => track.edits = parse_edits(&read_content(input, content, MAX_LIST_SIZE)?),
      b"stsd" => track.is_vpx = has_vpx_sample_entry(input, content)?,
      b"stsz" | b"stz2" => {
        track.samples = u32_at(&read_content(input, content, 12)?, 8).unwrap_or(0);
      }
      b"stts" => track.durations = read_table(input, content)?,
      b"ctts" => track.offsets = read_table(input, content)?,
      _ => {}
    }
  }
  Ok(track)
}

/// Whether a `stsd` box declares a VP8 (`vp08`) or VP9 (`vp09`) sample entry.
fn has_vpx_sample_entry(
  input: &mut BufReader<impl Read + Seek>,
  stsd: Range<u64>,
) -> io::Result<bool> {
  let Some(entries) = stsd.start.checked_add(8).filter(|&start| start <= stsd.end) else {
    return Ok(false);
  };
  let count = u32_at(&read_content(input, stsd.start..stsd.end, 8)?, 4).unwrap_or(0) as usize;
  let entries = boxes(input, entries..stsd.end)?;
  Ok(
    entries
      .iter()
      .take(count)
      .any(|(kind, _)| matches!(kind, b"vp08" | b"vp09")),
  )
}

/// Find out when the samples in the fragments of each track end
fn read_fragments(
  input: &mut BufReader<impl Read + Seek>,
  range: Range<u64>,
  movie: &mut Movie,
) -> io::Result<()> {
  let has_vpx = movie.tracks.iter().any(|track| track.is_vpx);
  let has_skipped = read_last_fragments(input, range.clone(), movie, !has_vpx)?;
  if has_skipped && movie.tracks.iter().any(Track::is_empty) {
    // It can have ended long before the others
    read_last_fragments(input, range, movie, false)?;
  }
  Ok(())
}

/// Read the fragments from the last one on, until the end of each track is sure. To get there, only read
/// the headers of all boxes before, or skip them when `uses_index`. Returns whether it did.
fn read_last_fragments(
  input: &mut BufReader<impl Read + Seek>,
  range: Range<u64>,
  movie: &mut Movie,
  uses_index: bool,
) -> io::Result<bool> {
  let mut position = range.start;
  let mut has_skipped = false;
  let mut fragments: Vec<Range<u64>> = Vec::new();
  // Each track can have an index of all fragments before the first one, and each fragment one of its own.
  // Where those are with which FFmpeg may stop to read, and where the fragments in them end.
  let mut indexes = Vec::new();
  let mut last_parts = None;
  for _ in 0..MAX_FRAGMENT_BOXES {
    let Some((kind, content)) = box_at(input, position, range.end)? else {
      movie.late_fragments = find_whole_index(input, &indexes, range.end)?.map(|index| {
        let mut late = fragments.iter().rev().take_while(|late| late.start > index);
        let single = late
          .next()
          .filter(|_| late.next().is_none() && !has_skipped);
        LateFragments {
          index,
          single: single.map(|last| last.start),
        }
      });
      if movie.tracks.iter().any(|track| track.is_vpx) {
        for track in &mut movie.tracks {
          if track.is_vpx && track.samples > 0 && track.durations.is_whole {
            let mut left = track.samples;
            let mut decoded = 0_i64;
            let mut last_dur = 0_i64;
            for &(count, value) in &track.durations.first {
              let count = count.min(left);
              if count > 0 {
                left -= count;
                decoded = decoded.saturating_add(i64::from(count).saturating_mul(value.into()));
                last_dur = i64::from(value);
              }
            }
            if last_dur > 0 {
              track.last_fragment = Some((decoded.saturating_sub(last_dur), last_dur, decoded));
            }
          }
        }
        for fragment in &fragments {
          for (kind, content) in boxes(input, fragment.clone())? {
            if &kind == b"traf" {
              movie.read_vpx_track_fragment(input, content)?;
            }
          }
        }
      }
      while let Some(fragment) = fragments.pop()
        && !movie
          .tracks
          .iter()
          .all(|track| track.is_vpx || track.is_end_sure())
      {
        for (kind, content) in boxes(input, fragment)?.into_iter().rev() {
          if &kind == b"traf" {
            movie.read_track_fragment(input, content)?;
          }
        }
      }
      return Ok(has_skipped);
    };
    position = content.end;
    match &kind {
      b"sidx" => {
        let start = content.start;
        let index = read_content(input, content, MAX_LIST_SIZE)?;
        if let Some(index) = parse_index(&index, position) {
          if index.is_next && movie.tracks.iter().any(|track| track.id == index.track) {
            indexes.push((start, index.end));
          }
          if fragments.is_empty() {
            let start = index.last_parts;
            last_parts = Some(last_parts.map_or(start, |other: u64| other.min(start)));
          }
        }
      }
      b"moof" => match last_parts.take().filter(|_| uses_index) {
        Some(start) if (position..range.end).contains(&start) => {
          position = start;
          has_skipped = true;
        }
        _ => fragments.push(content),
      },
      _ => {}
    }
  }
  Err(io::ErrorKind::InvalidData.into())
}

/// The first of these indexes (its position, and where its fragments end) with which FFmpeg stops to read:
/// one that ends where the file does, or where the box starts whose size the last bytes of the file say.
fn find_whole_index(
  input: &mut BufReader<impl Read + Seek>,
  indexes: &[(u64, u64)],
  size: u64,
) -> io::Result<Option<u64>> {
  if indexes.is_empty() {
    return Ok(None);
  }
  let last = read_content(input, size.saturating_sub(4)..size, 4)?;
  let before_mfra = u32_at(&last, 0).and_then(|length| size.checked_sub(length.into()));
  let is_whole = |(_, end): &&(u64, u64)| *end == size || Some(*end) == before_mfra;
  Ok(indexes.iter().find(is_whole).map(|(start, _)| *start))
}

/// What a `sidx` box says of the fragments behind it
struct Index {
  track: u32,
  /// Whether they start right behind the box
  is_next: bool,
  /// Where the last ones start
  last_parts: u64,
  end: u64,
}

/// `None` if the box is damaged. It ends at `position`.
fn parse_index(content: &[u8], position: u64) -> Option<Index> {
  let is_long = match content.first()? {
    0 => false,
    1 => true,
    _ => return None,
  };
  let distance = time_at(content, if is_long { 20 } else { 16 })?;
  let list = if is_long { 32 } else { 24 };
  let count = usize::from(u16::from_be_bytes(*content.get(list - 2..)?.first_chunk()?));
  let mut last_parts = position.checked_add(distance.try_into().ok()?)?;
  let mut end = last_parts;
  for (i, entry) in content
    .get(list..)?
    .as_chunks::<12>()
    .0
    .get(..count)?
    .iter()
    .enumerate()
  {
    // Each can have as little as one picture
    if i + MOST_REORDERED < count {
      last_parts = end;
    }
    // The highest bit says what the entry is about
    end = end.checked_add((u32_at(entry, 0)? & 0x7FFF_FFFF).into())?;
  }
  Some(Index {
    track: u32_at(content, 4)?,
    is_next: distance == 0,
    last_parts,
    end,
  })
}

/// The boxes in `range`, without those after damage and more than there can be in a real file
fn boxes(
  input: &mut BufReader<impl Read + Seek>,
  range: Range<u64>,
) -> io::Result<Vec<([u8; 4], Range<u64>)>> {
  let mut found = Vec::new();
  let mut position = range.start;
  while found.len() < MAX_BOXES
    && let Some((kind, content)) = box_at(input, position, range.end)?
  {
    position = content.end;
    found.push((kind, content));
  }
  Ok(found)
}

/// The type of the box at `position`, and where its content is. `None` when there is none before
/// `end`. One that claims to be longer ends there.
fn box_at(
  input: &mut BufReader<impl Read + Seek>,
  position: u64,
  end: u64,
) -> io::Result<Option<([u8; 4], Range<u64>)>> {
  let header = read_content(input, position..end, 16)?;
  let Some((length, rest)) = header.split_first_chunk() else {
    return Ok(None);
  };
  let Some((kind, rest)) = rest.split_first_chunk() else {
    return Ok(None);
  };
  let (header_size, length) = match (u32::from_be_bytes(*length), rest.first_chunk()) {
    // The rest of what it is in
    (0, _) => (8, u64::MAX),
    (1, Some(long)) => (16, u64::from_be_bytes(*long)),
    (short, _) => (8, short.into()),
  };
  let start = position + header_size;
  let end = position.saturating_add(length).min(end);
  Ok((start <= end).then_some((*kind, start..end)))
}

/// Read up to `limit` bytes of `range`, fewer when the input ends before
fn read_content(
  input: &mut BufReader<impl Read + Seek>,
  range: Range<u64>,
  limit: u64,
) -> io::Result<Vec<u8>> {
  let mut bytes = Vec::new();
  let size = limit.min(range.end.saturating_sub(range.start));
  if size > 0 {
    // Keeps what is in the buffer, unlike seek()
    let distance = range.start.wrapping_sub(input.stream_position()?);
    input.seek_relative(distance as i64)?;
    input.by_ref().take(size).read_to_end(&mut bytes)?;
  }
  Ok(bytes)
}

/// Read a box that has a value for runs of samples
fn read_table(input: &mut BufReader<impl Read + Seek>, range: Range<u64>) -> io::Result<Table> {
  const RUN: u64 = 8;
  let count = u32_at(&read_content(input, range.start..range.end, 8)?, 4).unwrap_or(0);
  let start = range.start + 8;
  let count = u64::from(count).min(range.end.saturating_sub(start) / RUN);
  let end = start + count * RUN;
  let mut runs = |start| {
    let content = read_content(input, start..end, MAX_TABLE_SIZE)?;
    let runs = content.as_chunks::<8>().0.iter();
    let run = |run| Some((u32_at(run, 0)?, u32_at(run, 4)?));
    io::Result::Ok(runs.filter_map(|bytes| run(bytes)).collect())
  };
  Ok(Table {
    first: runs(start)?,
    last: runs(start.max(end.saturating_sub(MAX_TABLE_SIZE)))?,
    is_whole: count * RUN <= MAX_TABLE_SIZE,
  })
}

/// Parse the content of a `trun` box. Nothing is added when it is damaged.
fn parse_samples(
  content: &[u8],
  default_duration: u32,
  durations: &mut Vec<Run>,
  offsets: &mut Vec<Run>,
) {
  let (Some(flags), Some(count)) = (u32_at(content, 0), u32_at(content, 4)) else {
    return;
  };
  let start = 8 + optional(flags, 0x1) + optional(flags, 0x4);
  let offset_at = [0x100, 0x200, 0x400].map(|flag| optional(flags, flag));
  let offset_at = offset_at.iter().sum::<usize>();
  let size = offset_at + optional(flags, 0x800);
  if size == 0 {
    durations.push((count, default_duration));
    offsets.push((count, 0));
    return;
  }
  let samples = content.get(start..).unwrap_or(&[]).chunks_exact(size);
  if samples.len() < count as usize {
    return;
  }
  for sample in samples.take(count as usize) {
    let duration = u32_at(sample, 0).filter(|_| flags & 0x100 != 0);
    durations.push((1, duration.unwrap_or(default_duration)));
    offsets.push((1, u32_at(sample, offset_at).unwrap_or(0)));
  }
}

/// The size of a field that is only there if the box has this flag
fn optional(flags: u32, flag: u32) -> usize {
  if flags & flag == 0 { 0 } else { 4 }
}

/// The field after the times of creation and change, with which `mvhd` and `tkhd` start
fn after_times(content: &[u8]) -> Option<u32> {
  u32_at(content, if *content.first()? == 1 { 20 } else { 12 })
}

/// A time, which has 64 bits in version 1 of a box
fn time_at(content: &[u8], start: usize) -> Option<i64> {
  if *content.first()? == 1 {
    i64_at(content, start)
  } else {
    u32_at(content, start).map(i64::from)
  }
}

fn u32_at(content: &[u8], start: usize) -> Option<u32> {
  let field = content.get(start..)?.first_chunk()?;
  Some(u32::from_be_bytes(*field))
}

fn i64_at(content: &[u8], start: usize) -> Option<i64> {
  let field = content.get(start..)?.first_chunk()?;
  Some(i64::from_be_bytes(*field))
}

/// The entries of an `elst` box, as many as it declares and has room for
fn parse_edits(content: &[u8]) -> Vec<Edit> {
  let Some((version_and_count, entries)) = content.split_at_checked(8) else {
    return Vec::new();
  };
  let is_long = version_and_count[0] == 1;
  let count = u32_at(version_and_count, 4).unwrap_or(0) as usize;
  let edit = |entry: &[u8]| {
    Some(if is_long {
      Edit {
        duration: i64_at(entry, 0)?,
        media_time: i64_at(entry, 8)?,
      }
    } else {
      Edit {
        duration: u32_at(entry, 0)?.into(),
        // The conversion keeps the sign
        media_time: (u32_at(entry, 4)? as i32).into(),
      }
    })
  };
  let size = if is_long { 20 } else { 12 };
  entries
    .chunks_exact(size)
    .take(count)
    .filter_map(edit)
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::io_buffer::BufferInput;

  #[test]
  fn an_image_has_a_meta_box_and_no_movie() {
    fn file(boxes: &[(&[u8], u32, usize)]) -> BufferInput {
      let mut data = Vec::new();
      for &(kind, size, payload) in boxes {
        data.extend(size.to_be_bytes());
        data.extend(kind);
        data.extend(vec![0; payload]);
      }
      BufferInput::new(data)
    }
    let ftyp: (&[u8], u32, usize) = (b"ftyp", 16, 8);
    let meta: (&[u8], u32, usize) = (b"meta", 12, 4);
    let moov: (&[u8], u32, usize) = (b"moov", 12, 4);
    let free: (&[u8], u32, usize) = (b"free", 8, 0);
    // Whose size is in 64 bits
    let mut long = file(&[ftyp, (b"mdat", 1, 12), meta, moov]);
    let mut data = Vec::new();
    long.read_to_end(&mut data).unwrap();
    data[31] = 20;

    for (mut input, expected) in [
      (file(&[ftyp, meta, (b"mdat", 0, 9)]), true),
      (file(&[ftyp, (b"mdat", 9, 1), meta]), true),
      // Longer than the file
      (file(&[ftyp, (b"meta", 1000, 4)]), true),
      (file(&[ftyp, meta, moov]), false),
      (file(&[ftyp, moov, meta]), false),
      (BufferInput::new(data[..36].to_vec()), false),
      (BufferInput::new(data[..48].to_vec()), true),
      (BufferInput::new(data), false),
      (file(&[ftyp, (b"mdat", 7, 9), meta]), false),
      (file(&[ftyp, (b"mdat", 0, 0), meta]), false),
      (file(&[]), false),
      (BufferInput::new(b"text".to_vec()), false),
      (BufferInput::new(b"\0\0\0\x08me".to_vec()), false),
      (file(&vec![meta; 10_001]), true),
      (
        file(&[&[ftyp][..], &[free; 9_990], &[moov]].concat()),
        false,
      ),
    ] {
      let contents = read(&mut input).unwrap();
      assert_eq!(matches!(contents, Contents::Image), expected);
    }
    for last in [meta, moov] {
      let boxes = [&[ftyp][..], &[free; 10_000], &[last]].concat();
      assert!(read(&mut file(&boxes)).is_err());
    }
  }

  fn mp4_box(kind: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    let size = 8 + content.len() as u32;
    [&size.to_be_bytes()[..], kind, &content].concat()
  }

  /// The fields of a box in the order of the file, with the version and flags
  fn fields(version: u8, fields: &[u32]) -> Vec<u8> {
    let start = u32::from(version) << 24;
    let fields = std::iter::once(&start).chain(fields);
    fields.flat_map(|field| field.to_be_bytes()).collect()
  }

  /// The size of the `ftyp` box
  const BEFORE_MOOV: usize = 12;

  fn read_file(boxes: &[&[u8]]) -> Movie {
    let file = [&mp4_box(b"ftyp", &[b"isom"]), &boxes.concat()[..]].concat();
    match read(&mut BufferInput::new(file)).unwrap() {
      Contents::Movie(movie) => movie,
      Contents::Image => panic!("no movie"),
    }
  }

  /// With a time scale of 1000
  fn moov(boxes: &[&[u8]]) -> Vec<u8> {
    let header = mp4_box(b"mvhd", &[&fields(0, &[0, 0, 1000, 0, 0])]);
    mp4_box(b"moov", &[&header, &boxes.concat()])
  }

  /// A track with pairs of a duration and a media time as edits, and with runs of samples
  fn track(id: u32, edits: &[[i32; 2]], durations: &[Run], offsets: &[(u32, i32)]) -> Vec<u8> {
    let table = |kind, runs: &[Run]| {
      let runs = runs.iter().flat_map(|&(count, value)| [count, value]);
      let content: Vec<u32> = std::iter::once(runs.clone().count() as u32 / 2)
        .chain(runs)
        .collect();
      mp4_box(kind, &[&fields(0, &content)])
    };
    let samples = durations.iter().map(|(count, _)| count).sum();
    let offsets: Vec<Run> = offsets
      .iter()
      .map(|&(count, offset)| (count, offset as u32))
      .collect();
    let samples = [
      table(b"stts", durations),
      table(b"ctts", &offsets),
      mp4_box(b"stsz", &[&fields(0, &[0, samples])]),
    ];
    let mut list = vec![edits.len() as u32];
    list.extend(
      edits
        .iter()
        .flat_map(|edit| [edit[0] as u32, edit[1] as u32, 0x1_0000]),
    );
    let content = [
      mp4_box(b"tkhd", &[&fields(0, &[0, 0, id, 0, 0])]),
      mp4_box(b"edts", &[&mp4_box(b"elst", &[&fields(0, &list)])]),
      mp4_box(
        b"mdia",
        &[&mp4_box(
          b"minf",
          &[&mp4_box(b"stbl", &[&samples.concat()])],
        )],
      ),
    ];
    mp4_box(b"trak", &[&content.concat()])
  }

  #[test]
  fn a_track_ends_with_its_last_sample_or_edit() {
    const EMPTY: i32 = -1;
    // 100 pictures of 40 ms, of which each second one is shown after the next one
    let time_base = AVRational::new(1, 10_000);
    let even = [(100, 400)];
    let mut reordered = [(1, 800), (1, 0)].repeat(50);
    let long: Vec<Run> = (0..20_000).map(|i| (1, 399 + i % 3)).collect();
    let end = |edits: &[[i32; 2]], durations: &[Run], offsets: &[(u32, i32)], duration| {
      let movie = read_file(&[&moov(&[&track(1, edits, durations, offsets)])]);
      movie.end_of_track(1, time_base, true, duration)
    };
    for (edits, durations, offsets, duration, expected) in [
      (&[][..], &even[..], &[][..], 40_000, 40_000),
      (&[], &even, &reordered, 40_000, 40_400),
      (&[[4000, 0]], &even, &reordered, 40_000, 40_000),
      (&[[4000, 400]], &even, &reordered, 40_000, 40_000),
      // It starts with the first picture that is shown after this time
      (&[[4000, 10]], &even, &reordered, 40_000, 40_000),
      (
        &[[2000, EMPTY], [1000, 400]],
        &even,
        &reordered,
        30_000,
        30_000,
      ),
      (
        &[[2000, EMPTY], [9000, 400]],
        &even,
        &reordered,
        40_000,
        60_000,
      ),
      (&[[1000, 0], [1000, 0]], &even, &[], 20_000, 20_000),
      // The second one is only padding
      (&[[1000, 0], [0, 0]], &even, &[], 10_000, 10_000),
      (&[[2000, EMPTY]], &even, &[], 20_000, 60_000),
      // An edit that somebody wrote before the end was known
      (&[[0, 400]], &even, &reordered, 40_000, 40_000),
      // Some writers leave out the last pictures in the duration, or all of it
      (&[], &even, &reordered, 39_600, 40_400),
      (&[], &even, &reordered, 0, 40_400),
      // Damage
      (&[], &[(100, 400_000)], &[], 40_000, 40_000),
      (&[], &even, &[(99, 0), (1, 0x7000_0000)], 40_000, 40_000),
      // Too long to read all of it
      (&[], &long, &[(20_000, 800)], 7_999_998, 8_000_798),
      (&[[1000, 10]], &long, &[], 10_000, 10_000),
      (&[[900_000, 0]], &long, &[], 7_999_998, 7_999_998),
    ] {
      let message = format!("{edits:?}, {} runs, {duration}", durations.len());
      assert_eq!(
        end(edits, durations, offsets, duration),
        Some(expected),
        "{message}"
      );
    }
    // Nothing of it is shown, or nothing is there
    assert_eq!(end(&[[4000, 50_000]], &even, &[], 40_000), None);
    let started = std::time::Instant::now();
    let many = vec![[1, 1 << 30]; 100_000];
    assert_eq!(end(&many, &[(1 << 30, 1)], &[], 40_000), None);
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    // Without a mvhd box nobody knows how long the edits are
    let headless = mp4_box(
      b"moov",
      &[&track(1, &[[4000, EMPTY], [4000, 0]], &even, &[])],
    );
    let end_of = |movie: Movie| movie.end_of_track(1, AVRational::new(1, 10_000), true, 40_000);
    assert_eq!(end_of(read_file(&[&headless])), None);
    assert_eq!(end(&[[4000, EMPTY]], &[], &[], 40_000), None);

    // The last pictures are shown before others
    reordered.extend([(1, 1600), (1, 0), (1, -400), (1, -400)]);
    assert_eq!(end(&[], &[(104, 400)], &reordered, 41_600), Some(42_000));
  }

  #[test]
  fn an_id_names_one_track() {
    let samples = |id| track(id, &[], &[(10, 100)], &[]);
    let movie = read_file(&[&moov(&[
      &samples(1),
      &samples(2),
      &samples(2),
      &track(3, &[], &[], &[]),
    ])]);
    let ends = [1, 2, 3, 4].map(|id| movie.end_of_track(id, AVRational::new(1, 1000), false, 1000));
    assert_eq!(ends, [Some(1000), None, None, None]);
  }

  /// A fragment with samples of (duration, offset). Without a time it is an old one.
  fn fragment(id: u32, time: Option<u32>, samples: &[(u32, i32)]) -> Vec<u8> {
    let time = time.map(|time| mp4_box(b"tfdt", &[&fields(1, &[0, time])]));
    // Both boxes have fields that come before those that count
    let mut run = vec![samples.len() as u32, 7];
    run.extend(
      samples
        .iter()
        .flat_map(|&(duration, offset)| [duration, 7, offset as u32]),
    );
    let samples = [
      mp4_box(
        b"tfhd",
        &[&0x2_u32.to_be_bytes(), &id.to_be_bytes(), &[7; 4]],
      ),
      time.unwrap_or_default(),
      mp4_box(b"trun", &[&0xB01_u32.to_be_bytes(), &fields(0, &run)[4..]]),
    ];
    let moof = mp4_box(b"moof", &[&mp4_box(b"traf", &[&samples.concat()])]);
    [moof, mp4_box(b"mdat", &[&[1; 2000]])].concat()
  }

  /// An index of fragments with these sizes
  fn index(distance: usize, sizes: &[usize]) -> Vec<u8> {
    let entries = sizes.iter().flat_map(|size| [*size as u32, 1000, 0]);
    let start = [1, 1000, 0, distance as u32, sizes.len() as u32];
    mp4_box(
      b"sidx",
      &[&fields(
        0,
        &start.into_iter().chain(entries).collect::<Vec<u32>>(),
      )],
    )
  }

  #[test]
  fn fragments_say_when_a_track_ends() {
    let edits = [[1000, -1], [0, 40]];
    let tracks = [
      track(1, &edits, &[], &[]),
      track(2, &[], &[], &[]),
      track(3, &[], &[], &[]),
    ];
    let header = moov(&[&tracks.concat(), &mp4_box(b"mvex", &[])]);
    let mut fragments = vec![fragment(2, Some(0), &[(500, 0)])];
    for i in 0..30 {
      fragments.push(fragment(1, Some(i * 80), &[(40, 80), (40, 0)]));
    }
    let sizes: Vec<_> = fragments.iter().map(Vec::len).collect();
    let sum: usize = sizes.iter().sum();
    let whole = index(0, &sizes);
    let mut of_other_track = whole.clone();
    of_other_track[15] = 9;
    let size_of_mfra = mp4_box(b"mfra", &[&fields(0, &[16])]);
    let no_box = Vec::new();
    // With the position of the index that counts
    for (index, end, whole_at) in [
      (no_box.clone(), &no_box, None),
      (whole.clone(), &no_box, Some(0)),
      // That of one track before that of another
      (
        [index(whole.len(), &sizes), whole.clone()].concat(),
        &no_box,
        Some(whole.len()),
      ),
      // FFmpeg does not stop to read with these
      (whole.clone(), &size_of_mfra, Some(0)),
      (whole.clone(), &mp4_box(b"free", &[]), None),
      (of_other_track, &no_box, None),
      (index(0, &[sum - 100, 100]), &no_box, Some(0)),
      (index(0, &sizes[..sizes.len() - 1]), &no_box, None),
      (index(usize::MAX, &sizes), &no_box, None),
      (index(0, &[0x7FFF_FFFF; 40]), &no_box, None),
      (mp4_box(b"sidx", &[&[1; 20]]), &no_box, None),
    ] {
      let movie = read_file(&[&header, &index, &fragments.concat(), end]);
      assert!(movie.is_fragmented);
      let late = whole_at.map(|start| LateFragments {
        index: (BEFORE_MOOV + header.len() + start + 8) as u64,
        single: None,
      });
      assert_eq!(movie.late_fragments, late);
      let end = |id, duration| movie.end_of_track(id, AVRational::new(1, 1000), true, duration);
      // The one before the last picture ends last. The index can be that of a shorter track.
      assert_eq!(
        [1, 2, 3].map(|id| end(id, 500)),
        [Some(1000 + 2400), Some(500), late.map(|_| 0)]
      );
      // The time of a fragment is damaged
      assert_eq!(end(1, 10_000), Some(1000 + 2400));
      assert_eq!(end(1, 10), None);
    }
    // An index of its own for each fragment
    let with_index = |fragment: &Vec<u8>| [index(0, &[fragment.len()]), fragment.clone()].concat();
    let indexed: Vec<_> = fragments.iter().map(with_index).collect();
    let last = indexed.last().map_or(0, Vec::len);
    let indexed = indexed.concat();
    let movie = read_file(&[&header, &indexed]);
    let start = (BEFORE_MOOV + header.len() + indexed.len() - last + 8) as u64;
    let after_index = index(0, &[0]).len() as u64;
    let late = LateFragments {
      index: start,
      single: Some(start + after_index),
    };
    assert_eq!(movie.late_fragments, Some(late));
    let ends = [1, 2].map(|id| movie.end_of_track(id, AVRational::new(1, 1000), true, 2400));
    assert_eq!(ends, [Some(1000 + 2400), Some(500)]);
    // FFmpeg knows when a fragment starts that does not say it
    fragments.push(fragment(1, None, &[(40, 80), (40, 0)]));
    let movie = read_file(&[&header, &fragments.concat()]);
    let end = movie.end_of_track(1, AVRational::new(1, 1000), true, 2480);
    assert_eq!(end, Some(1000 + 2480));
  }

  #[test]
  fn fragments_have_one_edit_after_an_empty_one() {
    let more = mp4_box(b"mvex", &[]);
    let samples = fragment(1, Some(0), &[(40, 0); 50]);
    for (edits, expected) in [
      (&[][..], 2000),
      (&[[1000, 0], [1000, 1500]], 2000),
      (&[[0, 40], [0, 40]], 1960),
      (&[[500, -1], [0, 40], [0, 40]], 2460),
      (&[[500, -1], [500, -1], [0, 40]], 2500),
      (&[[500, -1]], 2500),
    ] {
      let movie = read_file(&[&moov(&[&track(1, edits, &[], &[]), &more]), &samples]);
      let end = movie.end_of_track(1, AVRational::new(1, 1000), true, 2000);
      assert_eq!(end, Some(expected), "{edits:?}");
    }
  }

  #[test]
  fn samples_of_fragments_have_defaults() {
    let default = mp4_box(b"trex", &[&fields(0, &[1, 1, 25, 0, 0])]);
    let header = moov(&[&track(1, &[], &[], &[]), &mp4_box(b"mvex", &[&default])]);
    let end = |header_flags: u32, content: &[u8], runs: &[u8]| {
      let header_box = mp4_box(
        b"tfhd",
        &[&header_flags.to_be_bytes(), &[0, 0, 0, 1], content],
      );
      let time = mp4_box(b"tfdt", &[&fields(0, &[100])]);
      let moof = mp4_box(b"moof", &[&mp4_box(b"traf", &[&header_box, &time, runs])]);
      let movie = read_file(&[&header, &moof]);
      movie.end_of_track(1, AVRational::new(1, 1000), true, 0)
    };
    let run = |flags: u32, content: &[u32]| {
      mp4_box(b"trun", &[&flags.to_be_bytes(), &fields(0, content)[4..]])
    };
    let ten = run(0, &[10]);
    assert_eq!(end(0, &[], &ten), Some(100 + 250));
    assert_eq!(end(0x8, &[0, 0, 0, 30], &ten), Some(100 + 300));
    let all = [&[0; 12][..], &[0, 0, 0, 30]].concat();
    assert_eq!(end(0xB, &all, &[&ten[..], &ten].concat()), Some(100 + 600));
    // Only offsets, after the position of the data and the flags of the first sample
    assert_eq!(end(0, &[], &run(0x805, &[2, 9, 9, 50, 0])), Some(100 + 75));
    // Fewer samples than it claims, and more than there can be
    assert_eq!(end(0, &[], &run(0x800, &[3, 50, 0])), None);
    assert_eq!(end(0x8, &[0xFF; 4], &run(0, &[u32::MAX])), Some(i64::MAX));
  }

  #[test]
  fn damage_only_hides_the_box_that_it_is_in() {
    let time_base = AVRational::new(1, 1000);
    let edits = [[500, -1], [500, 0]];
    let whole = track(1, &edits, &[(20, 50)], &[(20, 0)]);
    let end = |boxes: &[&[u8]]| read_file(&[&moov(boxes)]).end_of_track(1, time_base, true, 1000);
    assert_eq!(end(&[&whole]), Some(1000));
    for length in 0..whole.len() {
      assert_eq!(
        end(&[&whole, &whole[..length.min(20)]]),
        Some(1000),
        "{length}"
      );
      end(&[&whole[..length]]);
      for value in [0, 1, 0x7F, 0xFF] {
        let mut damaged = whole.clone();
        damaged[length] = value;
        let fragments = [fragment(1, Some(0), &[(40, 80)]), index(0, &[9])].concat();
        let more = mp4_box(b"mvex", &[]);
        end(&[&damaged]);
        read_file(&[&moov(&[&damaged, &more]), &fragments]).end_of_track(1, time_base, true, 9);
        let mut damaged = fragments;
        if let Some(byte) = damaged.get_mut(length) {
          *byte = value;
        }
        read_file(&[&moov(&[&whole, &more]), &damaged]).end_of_track(1, time_base, true, 9);
      }
    }
    // Bytes that belong to nothing
    let stray = [[0; 3], [0xFF; 3]].concat();
    assert_eq!(end(&[&whole, &stray]), Some(1000));
    // Units that make no sense
    let movie = read_file(&[&moov(&[&whole])]);
    for time_base in [AVRational::new(1, i32::MAX), AVRational::new(0, 0)] {
      movie.end_of_track(1, time_base, true, i64::MAX);
    }
  }

  #[test]
  fn parse_edits_ignores_trailing_padding_past_entry_count() {
    // Version 0: entry_count = 1, followed by 1 real entry and 24 bytes of trailing padding
    let mut v0 = fields(0, &[1, 1000, 40, 0x1_0000]);
    v0.extend([0x00, 0x00, 0x03, 0xE8, 0x00, 0x00, 0x00, 0x00, 0, 1, 0, 0]);
    v0.extend([0xFF; 12]);
    assert_eq!(
      parse_edits(&v0),
      vec![Edit {
        duration: 1000,
        media_time: 40
      }]
    );

    // Version 1: entry_count = 1, followed by 1 real entry (20 bytes) and 20 bytes of trailing padding
    let mut v1 = fields(1, &[1]);
    v1.extend(2000i64.to_be_bytes());
    v1.extend((-1i64).to_be_bytes());
    v1.extend(0x0001_0000u32.to_be_bytes());
    v1.extend(9999i64.to_be_bytes());
    v1.extend(0i64.to_be_bytes());
    v1.extend(0x0001_0000u32.to_be_bytes());
    assert_eq!(
      parse_edits(&v1),
      vec![Edit {
        duration: 2000,
        media_time: -1
      }]
    );
  }

  #[test]
  fn vpx_fragment_gaps_record_last_sample_durations() {
    let track_with_codec = |id: u32, codec: &[u8; 4], edits: &[[i32; 2]]| {
      let entry = mp4_box(codec, &[&[0; 16]]);
      let stsd = mp4_box(b"stsd", &[&fields(0, &[1]), &entry]);
      let stbl = mp4_box(b"stbl", &[&stsd]);
      let mut list = vec![edits.len() as u32];
      list.extend(
        edits
          .iter()
          .flat_map(|edit| [edit[0] as u32, edit[1] as u32, 0x1_0000]),
      );
      mp4_box(
        b"trak",
        &[
          &mp4_box(b"tkhd", &[&fields(0, &[0, 0, id, 0, 0])]),
          &mp4_box(b"edts", &[&mp4_box(b"elst", &[&fields(0, &list)])]),
          &mp4_box(b"mdia", &[&mp4_box(b"minf", &[&stbl])]),
        ],
      )
    };
    let time_base = AVRational::new(1, 1000);
    let header = moov(&[
      &track_with_codec(1, b"vp09", &[]),
      &track_with_codec(2, b"avc1", &[]),
      &mp4_box(b"mvex", &[]),
    ]);

    // Contiguous fragments produce no gap overrides
    let contiguous = read_file(&[
      &header,
      &fragment(1, Some(0), &[(40, 0), (60, 0)]),
      &fragment(1, Some(100), &[(40, 0)]),
    ]);
    assert!(contiguous.fragment_gap_durations(1, time_base).is_empty());
    assert_eq!(contiguous.end_of_track(1, time_base, true, 0), Some(140));

    // Gap between fragment 1 (ends at 100) and fragment 2 (starts at 1000) records (40 -> 60)
    // Non-VPx track 2 with a gap is untouched
    let gapped = read_file(&[
      &header,
      &fragment(1, Some(0), &[(40, 0), (60, 0)]),
      &fragment(1, Some(1000), &[(50, 0)]),
      &fragment(1, Some(2000), &[(40, 0)]),
      &fragment(2, Some(0), &[(40, 0)]),
      &fragment(2, Some(1000), &[(40, 0)]),
    ]);
    let gaps = gapped.fragment_gap_durations(1, time_base);
    assert_eq!(gaps.get(&40), Some(&60));
    assert_eq!(gaps.get(&1000), Some(&50));
    assert_eq!(gaps.len(), 2);
    assert!(gapped.fragment_gap_durations(2, time_base).is_empty());
    assert_eq!(gapped.end_of_track(1, time_base, true, 0), Some(2040));

    // Edit list shifts the reported gap sample DTS to match FFmpeg's stream timestamps
    let shifted_header = moov(&[
      &track_with_codec(1, b"vp08", &[[500, -1], [0, 20]]),
      &mp4_box(b"mvex", &[]),
    ]);
    let shifted = read_file(&[
      &shifted_header,
      &fragment(1, Some(0), &[(40, 0), (60, 0)]),
      &fragment(1, Some(1000), &[(40, 0)]),
    ]);
    let gaps = shifted.fragment_gap_durations(1, time_base);
    assert_eq!(gaps.get(&(40 + 500 - 20)), Some(&60));
    assert_eq!(gaps.len(), 1);

    // Fragment without tfdt disables DTS-only overrides for the whole track (even after earlier
    // gapped fragments, since sidx may map the tfdt-less fragment onto an earlier DTS)
    let without_tfdt = read_file(&[
      &header,
      &fragment(1, Some(0), &[(100, 0)]),
      &fragment(1, Some(500), &[(40, 0)]),
      &fragment(1, None, &[(400, 0)]),
    ]);
    assert!(without_tfdt.fragment_gap_durations(1, time_base).is_empty());

    // Overlapping fragments can share a DTS with different durations; suppress ambiguous overrides
    let overlapping = read_file(&[
      &header,
      &fragment(1, Some(0), &[(40, 0)]),
      &fragment(1, Some(200), &[(40, 0)]),
      &fragment(1, Some(0), &[(20, 0)]),
      &fragment(1, Some(200), &[(40, 0)]),
    ]);
    assert!(overlapping.fragment_gap_durations(1, time_base).is_empty());
  }
}
