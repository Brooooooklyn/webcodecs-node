//! The frames of an AVIF

use super::ffmpeg::{create_image_decoder, read_demuxed};
use super::frame_cache::DecodedFrame;
use super::frames::{FrameReader, ImageFrames, Outcome, Work, decode_in_order, timestamps};
use super::read::{Read, Unread};
use super::tracks::ImageTrackData;
use crate::codec::{CodecContext, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::webcodecs::avif::{self, Avif, AvifImage, AvifSamples};
use crate::webcodecs::bitstream::av1::starts_sequence;
use crate::webcodecs::decoded_frame::avif_frame;
use std::sync::Arc;

/// Chrome reads an AVIF with CrabbyAvif, and so does `avif`. FFmpeg's mov demuxer reads what it
/// declines (a grid, ...).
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
  let image = match avif::parse(data, prefer_animation, size_hint) {
    Avif::Image(image) => image,
    // a track sample past the size hint (see `Avif::PastSizeHint`)
    Avif::PastSizeHint => return Err(Unread::Rejected { at_end: false }),
    // Chrome waits for the boxes the brands need, and fails the metadata when the data ends
    // before them. At the end of a stream it marks the data complete first: `completed`
    // resolves.
    Avif::Incomplete if data_complete => return Err(Unread::Rejected { at_end: true }),
    Avif::Incomplete => return Err(Unread::Incomplete),
    Avif::Decline => return read_demuxed(data, data_complete),
  };
  if image
    .samples()
    .any(|samples| samples.past_size_hint(size_hint))
  {
    return Err(Unread::Rejected { at_end: false });
  }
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
    stream: stream_ended || !data_complete,
    image,
  }));
  Ok((track, Box::new(frames)))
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
  fn decode(&self, work: &Work, index: usize) -> Outcome {
    let sequence = &self.0;
    if let Some(missing) = sequence.missing(work, index) {
      return missing;
    }
    let starts_at = |i| {
      sequence.image.samples().all(|samples| {
        let parts = samples.sample(work.data(), i);
        parts.is_some_and(|parts| parts.first().is_some_and(|sample| starts_sequence(sample)))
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
      && !samples.decode_error_on_truncation(len, i)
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
    frame.set_duration(sequence.durations[i]);
    // Chrome gives every frame of an animation its duration, also 0
    let duration = (sequence.durations.len() > 1).then(|| sequence.durations[i]);
    Some(Outcome::Frame(DecodedFrame::new(frame, format, duration)))
  }
}

/// The one frame of a sample
fn decode_sample(
  decoder: &mut CodecContext,
  samples: &AvifSamples,
  data: &[u8],
  i: usize,
) -> Option<Frame> {
  let mut packet = Packet::new().ok()?;
  packet.copy_parts_from(&samples.sample(data, i)?).ok()?;
  let mut frames = decoder.decode(Some(&packet)).ok()?;
  if !samples.is_track() {
    // the layers of a progressive item: the last one comes at the end
    frames.extend(decoder.flush_decoder().ok()?);
  }
  match <[Frame; 1]>::try_from(frames) {
    Ok([frame]) => Some(frame),
    Err(_) => None,
  }
}
