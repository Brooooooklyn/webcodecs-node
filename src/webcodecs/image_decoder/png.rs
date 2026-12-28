//! The frames of a PNG

use super::ffmpeg::decode_still;
use super::frame_cache::DecodedFrame;
use super::frames::{Base, Drawn, ImageFrames, Outcome, Work, decode_drawn, timestamps};
use super::pixels::{bgra_format, canvas, rows, tag_colors, tag_rgb};
use super::read::{Read, Unread, one_track};
use super::tracks::ImageTrackData;
use crate::codec::Frame;
use crate::ffi::{AVCodecID, AVColorPrimaries, AVPixelFormat};
use crate::webcodecs::animation::{FrameLink, Rect};
use crate::webcodecs::apng::{
  Blend, CrcMemo, DataState, PngColors, PngLayout, PngParse, Repetition, parse_with,
};
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::icc::{self, Colors};
use std::sync::OnceLock;

/// Read a PNG like Chrome (see `apng`). `crc`: the CRC checks that the reads before made.
pub(super) fn read_png(
  data: &[u8],
  crc: &mut CrcMemo,
  data_complete: bool,
  stream_ended: bool,
) -> Result<Read, Unread> {
  let layout = match parse_with(data, crc) {
    PngParse::Ready(layout) => layout,
    // Chrome fails a header that the data ends before
    PngParse::Incomplete if data_complete => return Err(Unread::Rejected { at_end: true }),
    PngParse::Incomplete => return Err(Unread::Incomplete),
    PngParse::Bad => {
      return Err(Unread::Rejected {
        at_end: stream_ended,
      });
    }
  };
  let repetition = match layout.repetition {
    Repetition::None => None,
    Repetition::Once => Some(0.0),
    Repetition::Infinite => Some(f64::INFINITY),
    Repetition::Count(n) => Some(f64::from(n)),
  };
  let frames = PngFrames {
    links: layout.links(),
    timestamps: timestamps(
      layout
        .frames
        .iter()
        .map(|f| i64::from(f.duration_ms) * 1000),
    ),
    layout,
    profile_colors: OnceLock::new(),
  };
  let track = ImageTrackData::new(frames.links.len(), repetition);
  Ok(one_track(track, frames))
}

struct PngFrames {
  layout: PngLayout,
  links: Vec<FrameLink>,
  timestamps: Vec<i64>,
  /// Read once, for all frames
  profile_colors: OnceLock<Option<Colors>>,
}

impl ImageFrames for PngFrames {
  fn known(&self, work: &Work, index: usize) -> Option<Outcome> {
    let is_cut = self.layout.frames[index].state == DataState::Incomplete;
    (is_cut && !work.complete()).then_some(Outcome::Pending)
  }

  fn decode(&self, work: &Work, index: usize) -> Outcome {
    let layout = &self.layout;
    let canvas_bytes = layout.width as usize * layout.height as usize * 4;
    decode_drawn(work, index, &self.links, canvas_bytes, |i, base| {
      if layout.frames[i].state == DataState::Complete {
        self.draw(work, i, base).into()
      } else {
        Drawn::Failed
      }
    })
  }
}

impl PngFrames {
  fn draw(&self, work: &Work, i: usize, base: Option<Base>) -> Option<DecodedFrame> {
    let layout = &self.layout;
    let source = DecodedSource::Image {
      codec: AVCodecID::Png,
      alpha: Some(layout.header.alpha),
      yuv: None,
      pixels: layout.header.pixels,
    };
    let still = decode_still(AVCodecID::Png, &layout.still_png(work.data(), i)?).ok()?;
    let (picture, _) = decoded_frame_format(still, source).ok()?;
    let info = &layout.frames[i];
    if (picture.width(), picture.height()) != (info.rect.width(), info.rect.height()) {
      return None;
    }
    let has_alpha = self.links[i].has_alpha;
    let covers = info.rect == Rect::new(layout.width, layout.height)
      && (info.blend == Blend::Source || !has_alpha);
    let mut frame = if covers && picture.format() == AVPixelFormat::Bgra {
      picture
    } else {
      self.compose(i, base, &picture)?
    };
    frame.set_pts(self.timestamps[i]);
    tag_rgb(&mut frame);
    let profile = self.profile_colors.get_or_init(|| {
      let (from, to) = layout.profile?;
      let profile = icc::from_iccp(&work.data()[from..to])?;
      icc::read(&profile, |space| match space {
        b"CMYK" => false,
        b"GRAY" => layout.is_gray(),
        _ => true,
      })
    });
    match profile.map_or(layout.colors, PngColors::Known) {
      PngColors::Known(colors) => tag_colors(&mut frame, colors),
      PngColors::Gamma => frame.set_color_primaries(AVColorPrimaries::Bt709),
      PngColors::Chunks => {}
    }
    let duration =
      (layout.repetition != Repetition::None).then(|| i64::from(info.duration_ms) * 1000);
    let format = bgra_format(has_alpha);
    Some(DecodedFrame::new(frame, format, duration).oriented(layout.orientation))
  }

  fn compose(&self, i: usize, base: Option<Base>, picture: &Frame) -> Option<Frame> {
    let clear = base.is_none();
    let mut frame = canvas(self.layout.width, self.layout.height, base)?;
    // A frame below has them from its own picture
    if clear {
      frame.copy_props_from(picture).ok()?;
    }
    let stride = frame.linesize(0) as usize;
    let has_alpha = self.links[i].has_alpha;
    let (to, from) = (frame.plane_data_mut(0)?, rows(picture)?);
    self.layout.draw(i, has_alpha, to, stride, from);
    Some(frame)
  }
}
