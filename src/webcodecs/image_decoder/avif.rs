//! The frames of an AVIF

use super::ffmpeg::{create_image_decoder, decode_av1};
use super::frame_cache::DecodedFrame;
use super::frames::{FrameReader, ImageFrames, Outcome, Work, decode_in_order, timestamps};
use super::pixels::frame_fits;
use super::read::{Read, ReadTrack, Unread};
use super::tracks::ImageTrackData;
use crate::codec::{CodecContext, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::webcodecs::avif::{self, AvifError, AvifImage, AvifSamples, Grid};
use crate::webcodecs::bitstream::av1::{starts_sequence, without_t35_metadata};
use crate::webcodecs::decoded_frame::{avif_frame, chroma_sample};
use std::borrow::Cow;
use std::sync::Arc;

/// The still picture, and the animation when there is one, like Chrome. (While Chrome has not
/// decoded the animation, it lists it as a still picture, or without frames.)
pub(super) fn read_avif(
  data: &[u8],
  prefer_animation: Option<bool>,
  data_complete: bool,
  stream_ended: bool,
) -> Result<Read, Unread> {
  // Chrome knows the size of a buffer, and not that of a stream, also once it ended
  let size_hint = if data_complete && !stream_ended {
    data.len() as u64
  } else {
    avif::STREAM_SIZE_HINT
  };
  let file = match avif::parse(data, prefer_animation, size_hint) {
    Ok(file) => file,
    Err(AvifError::PastSizeHint | AvifError::Rejected) => {
      return Err(Unread::Rejected { at_end: false });
    }
    // Chrome waits for the boxes the brands need, and fails the metadata when the data ends
    // before them. At the end of a stream it marks the data complete first: `completed`
    // resolves.
    Err(AvifError::Incomplete) if data_complete => return Err(Unread::Rejected { at_end: true }),
    Err(AvifError::Incomplete) => return Err(Unread::Incomplete),
  };
  let stream = stream_ended || !data_complete;
  let fits = |image: &AvifImage| {
    let mut samples = image.samples();
    !samples.any(|samples| samples.past_size_hint(size_hint))
  };
  let track = |image: Option<AvifImage>| {
    let image = image.filter(fits);
    image.map_or_else(ReadTrack::default, |image| read_track(image, stream))
  };
  let tracks: Vec<ReadTrack> = file.images.into_iter().map(track).collect();
  if tracks[file.selected].1.is_none() {
    return Err(Unread::Rejected { at_end: false });
  }
  Ok((tracks, file.selected))
}

fn read_track(image: AvifImage, stream: bool) -> ReadTrack {
  let count = image.color.len();
  let track = ImageTrackData::new(count, (count > 1).then_some(image.repetition));
  // Chrome's timing: CrabbyAvif's image_timing gives ticks / timescale seconds as an f64, or 0
  // when the timescale is 0 (an item's), and base::Seconds truncates it to microseconds, with
  // the f64 product (4099999 for 41 ticks at a timescale of 10). `as` truncates and saturates
  // like its saturated_cast.
  let micros = |ticks: i64| match image.timescale {
    0 => 0,
    timescale => (ticks as f64 / f64::from(timescale) * 1_000_000.0) as i64,
  };
  let ticks = (0..count).map(|i| i64::from(image.color.duration(i)));
  let frames = AvifFrames(Arc::new(AvifSequence {
    timestamps: timestamps(ticks.clone()).into_iter().map(micros).collect(),
    durations: ticks.map(micros).collect(),
    stream,
    image,
  }));
  (track, Some(Box::new(frames)))
}

struct AvifSequence {
  image: AvifImage,
  timestamps: Vec<i64>,
  durations: Vec<i64>,
  /// Whether the data is a stream's
  stream: bool,
}

struct AvifFrames(Arc<AvifSequence>);

impl ImageFrames for AvifFrames {
  fn known(&self, work: &Work, index: usize) -> Option<Outcome> {
    self.0.missing(work, index)
  }

  fn decode(&self, work: &Work, index: usize) -> Outcome {
    let sequence = &self.0;
    let starts_at = |i| {
      sequence.image.samples().all(|samples| {
        let tiles = samples.frame(work.data(), i);
        let start = tiles.as_ref().and_then(|tiles| tiles.first()?.first());
        start.is_some_and(|start| starts_sequence(start))
      })
    };
    decode_in_order(work, index, starts_at, || {
      let open = |samples: &AvifSamples| {
        create_image_decoder(AVCodecID::Av1, Some(samples.config.clone())).map_err(Outcome::Error)
      };
      Ok(Box::new(AvifReader {
        color: open(&sequence.image.color)?,
        alpha: sequence.image.alpha.as_ref().map(open).transpose()?,
        sequence: sequence.clone(),
      }))
    })
  }
}

impl AvifSequence {
  /// What a decode() of frame `i` finds when its samples have not all arrived
  fn missing(&self, work: &Work, i: usize) -> Option<Outcome> {
    let len = work.data().len();
    let samples = self.image.samples().find(|s| !s.arrived(len, i))?;
    Some(if !work.complete() {
      Outcome::Pending
    } else if self.stream
      && !samples.is_track()
      && !samples.is_progressive()
      && !samples.decode_error_on_truncation(len)
    {
      // Chrome's first read of the item is a short one, not one after the data
      Outcome::UnexpectedEnd
    } else {
      Outcome::FrameFailed
    })
  }
}

/// Like Chrome (see `avif`): the colour samples with one AV1 decoder and the alpha samples with
/// another, colour frame i with alpha frame i
struct AvifReader {
  sequence: Arc<AvifSequence>,
  color: CodecContext,
  alpha: Option<CodecContext>,
}

impl FrameReader for AvifReader {
  fn takes_more_data(&self) -> bool {
    true
  }

  fn read(&mut self, work: &Work, i: usize, wanted: &dyn Fn(u32, u32) -> bool) -> Option<Outcome> {
    let sequence = &self.sequence;
    if let Some(missing) = sequence.missing(work, i) {
      return Some(missing);
    }
    let image = &sequence.image;
    let color = decode_sample(&mut self.color, &image.color, work.data(), i);
    let alpha = match (&mut self.alpha, &image.alpha) {
      (Some(decoder), Some(samples)) => decode_sample(decoder, samples, work.data(), i).map(Some),
      _ => Some(None),
    };
    let (Some(color), Some(alpha)) = (color, alpha) else {
      return Some(Outcome::FrameFailed);
    };
    if !wanted(color.width(), color.height()) {
      return None;
    }
    let Ok((mut frame, format)) = avif_frame(color, alpha.as_ref(), image) else {
      return Some(Outcome::FrameFailed);
    };
    frame.set_pts(sequence.timestamps[i]);
    // Chrome gives every frame of an animation its duration, also 0
    let duration = (sequence.durations.len() > 1).then(|| sequence.durations[i]);
    let frame = DecodedFrame::new(frame, format, duration).oriented(image.orientation);
    Some(Outcome::Frame(frame))
  }
}

/// The one picture of a sample, or of the tiles of a grid
fn decode_sample(
  decoder: &mut CodecContext,
  samples: &AvifSamples,
  data: &[u8],
  i: usize,
) -> Option<Frame> {
  let mut pictures = samples.frame(data, i)?.into_iter().map(|parts| {
    let mut packet = Packet::new().ok()?;
    packet.copy_parts_from(&parts).ok()?;
    if let Cow::Owned(data) = without_t35_metadata(packet.as_slice()) {
      packet.copy_data_from(&data).ok()?;
    }
    let mut frames = decode_av1(decoder, &packet).ok()?;
    if !samples.is_track() {
      // the layers of a progressive item: the last one comes at the end
      frames.extend(decoder.flush_decoder().ok()?);
      decoder.flush();
    }
    <[Frame; 1]>::try_from(frames).ok().map(|[frame]| frame)
  });
  match &samples.grid {
    Some(grid) => join_tiles(grid, pictures),
    None => pictures.next()?,
  }
}

/// The picture that the tiles of a grid make. Like CrabbyAvif, it fails when they are not alike or do
/// not cover it as MIAF says. Unlike CrabbyAvif, it does not scale them to the size of their item.
fn join_tiles(grid: &Grid, mut tiles: impl Iterator<Item = Option<Frame>>) -> Option<Frame> {
  let first = tiles.next()??;
  let like = |frame: &Frame| {
    let size = (frame.width(), frame.height());
    let color = (
      frame.colorspace(),
      frame.color_primaries(),
      frame.color_trc(),
    );
    (size, frame.format_raw(), color, frame.color_range())
  };
  let kind = like(&first);
  let (tile_width, tile_height) = kind.0;
  let (width, height) = grid.size;
  let (chroma_width, chroma_height) = chroma_sample(&first)?;
  let fits = |side: u32, tile: u32, tiles: usize, chroma: u32| {
    // only the last tile can stick out
    let covered = u64::from(tile) * tiles as u64;
    tile >= 64
      && (covered - u64::from(tile)..covered).contains(&(u64::from(side) - 1))
      && side.is_multiple_of(chroma)
      && tile.is_multiple_of(chroma)
  };
  if grid.item_size != grid.size
    || grid.tile_size != kind.0
    || !fits(width, tile_width, grid.columns, chroma_width)
    || !fits(height, tile_height, grid.rows, chroma_height)
    || !frame_fits(width, height)
  {
    return None;
  }
  let mut picture = Frame::new_video(width, height, first.format()).ok()?;
  picture.copy_props_from(&first).ok()?;
  for (i, tile) in std::iter::once(Some(first)).chain(tiles).enumerate() {
    let tile = tile.filter(|tile| like(tile) == kind)?;
    let (x, y) = ((i % grid.columns) as u32, (i / grid.columns) as u32);
    picture.draw(&tile, x * tile_width, y * tile_height).ok()?;
  }
  Some(picture)
}
