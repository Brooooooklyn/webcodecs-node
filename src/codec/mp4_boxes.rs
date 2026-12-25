//! What the boxes of an MP4 file say that FFmpeg's demuxer does not tell

use super::io_buffer::InputStream;
use crate::ffi::AVRational;
use crate::ffi::avutil::av_rescale_q;
use std::io::{self, BufReader, Read, Seek};
use std::ops::Range;

/// How many boxes are looked at, at the top of a file and again in its `moov` box. Each one can cost
/// a read of its own.
const MAX_BOXES: usize = 10_000;

/// What is read at once, enough for all that comes before the media of a track
const READ_SIZE: usize = 512;

/// The most that is read of a list, more than any real file has. The longest index of fragments has
/// 786 KB.
const MAX_LIST_SIZE: u64 = 1 << 20;

/// What a file of ISO base media boxes holds
pub enum Contents {
  /// An AVIF or HEIF image: it has a `meta` box, but no movie
  Image,
  Movie(Movie),
}

/// What the header of a movie says of its timing
#[derive(Debug, Default)]
pub struct Movie {
  /// Whether samples can come in fragments after the header
  pub is_fragmented: bool,
  /// Whether an index before the fragments lists all of them. FFmpeg then reads each one only when it
  /// gets there.
  pub has_whole_index: bool,
  /// Units of a second for the durations of edits
  time_scale: i32,
  tracks: Vec<Track>,
}

#[derive(Debug, Default)]
struct Track {
  id: u32,
  edits: Vec<Edit>,
  /// The time of the first fragment in the media: what an index of all says, else when it is decoded
  first_fragment: Option<i64>,
}

/// An entry of an edit list. These say what is shown of the media of a track, one after the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edit {
  duration: i64,
  /// From where on, in units of the track. -1 is a time in which nothing is shown.
  media_time: i64,
}

/// When the media of a track are shown, in units of the track
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edits {
  /// When the last edit ends, from zero. `None` without edits.
  pub end: Option<i64>,
  /// By how much the end can be off, because the durations of edits have units of their own
  pub precision: i64,
  /// When the start of the media would be shown, from zero: before it if the first edit leaves
  /// something out, and later if it is a pause
  pub media_start: i64,
  /// Whether more than one part of the media is shown
  pub are_many: bool,
  /// The time of the first fragment in the media
  pub first_fragment: i64,
}

impl Movie {
  /// The edits of the track with this ID, or `None` when the header has no such track.
  ///
  /// Rounded as FFmpeg does it, so that the times fit to the timestamps of the packets.
  pub fn edits(&self, track_id: u32, time_base: AVRational) -> Option<Edits> {
    let track = self.tracks.iter().find(|track| track.id == track_id)?;
    let movie_units = AVRational::new(1, self.time_scale.max(1));
    // SAFETY: only computes
    let units = |time| unsafe { av_rescale_q(time, movie_units, time_base) };
    let is_empty = |edit: &&Edit| edit.media_time == -1;
    let durations = track.edits.iter().map(|edit| units(edit.duration));
    let end = durations.fold(0, i64::saturating_add);
    let pause = track.edits.first().filter(is_empty);
    let pause = pause.map_or(0, |pause| units(pause.duration));
    let shown = track.edits.iter().find(|edit| !is_empty(edit));
    Some(Edits {
      end: (!track.edits.is_empty()).then_some(end),
      precision: units(1).saturating_add(1),
      media_start: pause.saturating_sub(shown.map_or(0, |edit| edit.media_time.max(0))),
      are_many: track.edits.iter().filter(|edit| !is_empty(edit)).count() > 1,
      first_fragment: track.first_fragment.unwrap_or(0),
    })
  }

  fn set_first_fragment(&mut self, track_id: u32, time: i64) {
    let track = self.tracks.iter_mut().find(|track| track.id == track_id);
    if let Some(track) = track {
      track.first_fragment.get_or_insert(time);
    }
  }
}

/// Read what `input` holds. An error when there are too many boxes to tell.
///
/// FFmpeg without our patches makes a track of each picture and tile in an image. Some broken ones
/// keep it busy for ever, and others take gigabytes.
pub fn read(input: &mut impl InputStream) -> io::Result<Contents> {
  let size = input.size()?;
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
      let mut movie = read_movie(&mut input, content)?;
      if movie.is_fragmented {
        read_fragments(&mut input, after..size, &mut movie)?;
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

/// Read the edit lists in a `moov` box. What comes after damage or too many boxes is left out.
fn read_movie(input: &mut BufReader<impl Read + Seek>, moov: Range<u64>) -> io::Result<Movie> {
  let mut movie = Movie::default();
  let mut position = moov.start;
  for _ in 0..MAX_BOXES {
    let Some((kind, content)) = box_at(input, position, moov.end)? else {
      break;
    };
    position = content.end;
    match &kind {
      // Go on with the boxes in it
      b"trak" => {
        movie.tracks.push(Track::default());
        position = content.start;
      }
      b"edts" => position = content.start,
      b"mvex" => movie.is_fragmented = true,
      b"mvhd" => {
        let time_scale = field_after_times(&read_content(input, content, 24)?);
        movie.time_scale = time_scale.and_then(|v| v.try_into().ok()).unwrap_or(1);
      }
      b"tkhd" => {
        let id = field_after_times(&read_content(input, content, 24)?);
        if let (Some(track), Some(id)) = (movie.tracks.last_mut(), id) {
          track.id = id;
        }
      }
      b"elst" => {
        let edits = parse_edits(&read_content(input, content, MAX_LIST_SIZE)?);
        if let Some(track) = movie.tracks.last_mut() {
          track.edits = edits;
        }
      }
      _ => {}
    }
  }
  Ok(movie)
}

/// Look for an index of all fragments, or else for the first fragment of each track. FFmpeg reads
/// these boxes too.
fn read_fragments(
  input: &mut BufReader<impl Read + Seek>,
  range: Range<u64>,
  movie: &mut Movie,
) -> io::Result<()> {
  let mut position = range.start;
  let mut track_id = None;
  for _ in 0..MAX_BOXES {
    if movie.tracks.iter().all(|t| t.first_fragment.is_some()) {
      break;
    }
    let Some((kind, content)) = box_at(input, position, range.end)? else {
      break;
    };
    position = content.end;
    match &kind {
      // Each track can have one
      b"sidx" => {
        let index = read_content(input, content.clone(), MAX_LIST_SIZE)?;
        let Some(index) = FragmentIndex::parse(&index, content.end) else {
          continue;
        };
        // FFmpeg allows an index for seeking after the fragments
        let next = box_at(input, index.end, range.end)?;
        if index.end <= range.end && next.is_none_or(|(kind, _)| &kind == b"mfra") {
          movie.has_whole_index = true;
          movie.set_first_fragment(index.track_id, index.start);
        }
      }
      b"moof" if movie.has_whole_index => break,
      // Go on with the boxes in it
      b"moof" | b"traf" => position = content.start,
      b"tfhd" => track_id = u32_at(&read_content(input, content, 8)?, 4),
      b"tfdt" => {
        let content = read_content(input, content, 12)?;
        let time = if content.first() == Some(&1) {
          i64_at(&content, 4)
        } else {
          u32_at(&content, 4).map(i64::from)
        };
        if let (Some(track_id), Some(time)) = (track_id, time) {
          movie.set_first_fragment(track_id, time);
        }
      }
      _ => {}
    }
  }
  Ok(())
}

/// What a `sidx` box says of the fragments that it lists
struct FragmentIndex {
  track_id: u32,
  /// When the first one is shown
  start: i64,
  /// Where the last one ends in the file
  end: u64,
}

impl FragmentIndex {
  /// Parse the content of a box that ends at `position`, or `None` if it is damaged
  fn parse(content: &[u8], position: u64) -> Option<Self> {
    let (start, distance, list) = if *content.first()? == 1 {
      (i64_at(content, 12)?, i64_at(content, 20)?, 32)
    } else {
      let field = |start| u32_at(content, start).map(i64::from);
      (field(12)?, field(16)?, 24)
    };
    let count = u16::from_be_bytes(*content.get(list - 2..)?.first_chunk()?);
    let entries = content
      .get(list..)?
      .as_chunks::<12>()
      .0
      .iter()
      .take(count.into());
    // The highest bit says what the entry is about
    let sizes = entries.filter_map(|entry| Some(u64::from(u32_at(entry, 0)? & 0x7FFF_FFFF)));
    let first = position.checked_add(distance.try_into().ok()?)?;
    Some(Self {
      track_id: u32_at(content, 4)?,
      start,
      end: first.checked_add(sizes.sum())?,
    })
  }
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
  // Keeps what is in the buffer, unlike seek()
  let distance = range.start.wrapping_sub(input.stream_position()?);
  input.seek_relative(distance as i64)?;
  let mut bytes = Vec::new();
  let size = limit.min(range.end.saturating_sub(range.start));
  input.by_ref().take(size).read_to_end(&mut bytes)?;
  Ok(bytes)
}

/// The field after the times of creation and change, with which `mvhd` and `tkhd` start
fn field_after_times(content: &[u8]) -> Option<u32> {
  u32_at(content, if *content.first()? == 1 { 20 } else { 12 })
}

fn u32_at(content: &[u8], start: usize) -> Option<u32> {
  let field = content.get(start..)?.first_chunk()?;
  Some(u32::from_be_bytes(*field))
}

fn i64_at(content: &[u8], start: usize) -> Option<i64> {
  let field = content.get(start..)?.first_chunk()?;
  Some(i64::from_be_bytes(*field))
}

/// The entries of an `elst` box, as many as it has room for
fn parse_edits(content: &[u8]) -> Vec<Edit> {
  let Some((version_and_count, entries)) = content.split_at_checked(8) else {
    return Vec::new();
  };
  let is_long = version_and_count[0] == 1;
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
  entries.chunks_exact(size).filter_map(edit).collect()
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

  fn movie(boxes: &[&[u8]]) -> Movie {
    // A time scale of 1000
    let header = mp4_box(b"mvhd", &[&fields(0, &[0, 0, 1000, 0, 0])]);
    let moov = mp4_box(b"moov", &[&header, &boxes.concat()]);
    let mut file = BufferInput::new([mp4_box(b"ftyp", &[b"isom"]), moov].concat());
    match read(&mut file).unwrap() {
      Contents::Movie(movie) => movie,
      Contents::Image => panic!("no movie"),
    }
  }

  fn track(id: u32, edits: &[u8]) -> Vec<u8> {
    let header = mp4_box(b"tkhd", &[&fields(0, &[0, 0, id, 0, 0])]);
    let list = mp4_box(b"edts", &[&mp4_box(b"elst", &[edits])]);
    // More than what is read at once
    let media = mp4_box(b"mdia", &[&[0; 3000]]);
    mp4_box(b"trak", &[&header, &list, &media])
  }

  #[test]
  fn the_edits_of_each_track_are_in_its_own_units() {
    const EMPTY: u32 = -1_i32 as u32;
    const RATE: u32 = 0x1_0000;
    let late = fields(0, &[2, 2000, EMPTY, RATE, 6500, 1024, RATE]);
    // 64 bits
    let long = fields(1, &[1, 1, 0, 0, 4800, RATE]);
    let twice = fields(0, &[2, 1000, 0, RATE, 1000, 0, RATE]);
    let boxes = [
      track(1, &late),
      track(2, &long),
      track(7, &twice),
      track(8, &[]),
      mp4_box(
        b"trak",
        &[&mp4_box(b"tkhd", &[&fields(1, &[0, 0, 0, 0, 9])])],
      ),
    ];
    let movie = movie(&boxes.each_ref().map(Vec::as_slice));
    assert!(!movie.is_fragmented);
    let edits = |id, units| {
      let edits = movie.edits(id, AVRational::new(1, units));
      edits.map(|edits| (edits.end, edits.media_start, edits.are_many))
    };
    assert_eq!(
      edits(1, 12_800),
      Some((Some(108_800), 25_600 - 1024, false))
    );
    let length = (1 << 32) * 48;
    assert_eq!(edits(2, 48_000), Some((Some(length), -4800, false)));
    assert_eq!(edits(7, 1000), Some((Some(2000), 0, true)));
    assert_eq!(edits(8, 1000), Some((None, 0, false)));
    assert_eq!(edits(9, 1000), Some((None, 0, false)));
    assert_eq!(edits(3, 1000), None);
  }

  #[test]
  fn the_first_fragment_or_a_whole_index_is_found() {
    let ftyp = mp4_box(b"ftyp", &[b"isom"]);
    let tracks = [track(1, &[]), track(2, &[])].concat();
    let moov = mp4_box(b"moov", &[&tracks, &mp4_box(b"mvex", &[])]);
    let fragment = |id, time: &[u8]| {
      let header = mp4_box(b"tfhd", &[&fields(0, &[id])]);
      let samples = mp4_box(b"traf", &[&header, &mp4_box(b"tfdt", &[time])]);
      let moof = mp4_box(b"moof", &[&mp4_box(b"mfhd", &[&[0; 8]]), &samples]);
      [moof, mp4_box(b"mdat", &[&[1; 2000]])].concat()
    };
    let fragments = [
      fragment(1, &fields(0, &[500])),
      fragment(1, &fields(0, &[700])),
      fragment(2, &fields(1, &[1, 2])),
    ]
    .concat();
    let size = fragments.len() as u32;
    let index = |id, distance, sizes: &[u32]| {
      let entries: Vec<u32> = sizes.iter().flat_map(|size| [*size, 1000, 0]).collect();
      let start = [id, 1000, 40 + id, distance, sizes.len() as u32];
      mp4_box(b"sidx", &[&fields(0, &[&start[..], &entries].concat())])
    };
    let end = mp4_box(b"mfra", &[&[0; 20]]);
    let from_fragments = [500, (1 << 32) + 2];
    for (index, last, is_whole, first) in [
      (vec![], &end[..], false, from_fragments),
      (index(1, 0, &[size]), &[], true, [41, 0]),
      (index(1, 0, &[size - 100, 100]), &end, true, [41, 0]),
      (index(1, 0, &[size - 100]), &end, false, from_fragments),
      (index(1, 0, &[size + 100]), &[], false, from_fragments),
      (
        [index(1, 44, &[size]), index(2, 0, &[size])].concat(),
        &end,
        true,
        [41, 42],
      ),
      (index(1, 0, &[1 << 31]), &end, false, from_fragments),
      (mp4_box(b"sidx", &[&[1; 20]]), &end, false, from_fragments),
    ] {
      let file = [&ftyp, &moov, &index, &fragments, last].concat();
      let Contents::Movie(movie) = read(&mut BufferInput::new(file)).unwrap() else {
        panic!("no movie");
      };
      assert!(movie.is_fragmented);
      assert_eq!(movie.has_whole_index, is_whole);
      let edits = |id| movie.edits(id, AVRational::new(1, 1000)).unwrap();
      assert_eq!([1, 2].map(|id| edits(id).first_fragment), first);
    }
  }

  #[test]
  fn damaged_boxes_end_the_header() {
    let list = fields(0, &[1, 500, 0, 0]);
    let whole = track(1, &list);
    for length in 0..200 {
      movie(&[&whole, &whole[..length]]);
      movie(&[&whole[..length]]);
    }
    // More entries than the box has room for, and none
    let time_base = AVRational::new(1, 1000);
    let edits = |list: &[u32]| movie(&[&track(1, &fields(0, list))]).edits(1, time_base);
    assert_eq!(edits(&[u32::MAX, 500, 0, 0]).unwrap().end, Some(500));
    assert_eq!(edits(&[1, 500, 0]).unwrap().end, None);
    let longest = [1, 0x7FFF_FFFF, u32::MAX, 0, 0, 0];
    let movie = movie(&[
      &track(1, &fields(1, &longest)),
      &mp4_box(b"mvex", &[]),
      &mp4_box(b"trak", &[&[0, 0, 0, 1], b"free", &[0xFF; 8]]),
    ]);
    assert!(movie.is_fragmented);
    movie.edits(1, AVRational::new(1, i32::MAX));
    movie.edits(1, AVRational::new(0, 0));
  }
}
