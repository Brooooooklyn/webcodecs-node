//! The frame of a BMP

use super::frame_cache::DecodedFrame;
use super::frames::{ImageFrames, Outcome, Work};
use super::pixels::{bgra_format, canvas, frame_fits, tag_colors, tag_rgb};
use super::read::{Read, Unread, one_track};
use super::tracks::ImageTrackData;
use crate::codec::Frame;
use crate::webcodecs::bmp_decoder::{self, BmpDecoder};
use crate::webcodecs::icc;

pub(super) fn read_bmp(data: &[u8], data_complete: bool) -> Result<Read, Unread> {
  match BmpDecoder::new(data) {
    Ok(_) => Ok(one_track(ImageTrackData::new(1, None), BmpFrame)),
    Err(bmp_decoder::TRUNCATED) if !data_complete => Err(Unread::Incomplete),
    Err(error) => Err(Unread::Rejected {
      at_end: error == bmp_decoder::TRUNCATED,
    }),
  }
}

struct BmpFrame;

impl ImageFrames for BmpFrame {
  /// Like Chrome decodes it
  fn decode(&self, work: &Work, _: usize) -> Outcome {
    let Ok(bmp) = BmpDecoder::new(work.data()) else {
      return Outcome::Failed(vec![0]);
    };
    // The data is checked before there is a frame (see `BmpDecoder::check`), and all that is done
    // for an image too large for one (see `frame_fits`)
    let frame = match bmp.check() {
      Err(bmp_decoder::TRUNCATED) if !work.complete() => return Outcome::Pending,
      Ok(()) if frame_fits(bmp.width(), bmp.height()) => draw(&bmp),
      _ => None,
    };
    let Some(frame) = frame else {
      return Outcome::Failed(vec![0]);
    };
    let format = bgra_format(bmp.has_alpha());
    work.only_frame(DecodedFrame::new(frame, format, None))
  }
}

fn draw(bmp: &BmpDecoder) -> Option<Frame> {
  let mut frame = canvas(bmp.width(), bmp.height(), None)?;
  let stride = frame.linesize(0) as usize;
  bmp.decode(frame.plane_data_mut(0)?, stride).ok()?;
  frame.set_pts(0);
  tag_rgb(&mut frame);
  // Chrome looks at the kind of profile for all formats but this one
  tag_colors(&mut frame, icc::colors(bmp.profile(), |_| true));
  Some(frame)
}
