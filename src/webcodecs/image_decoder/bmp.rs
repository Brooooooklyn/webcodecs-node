//! The frame of a BMP

use super::frame_cache::DecodedFrame;
use super::frames::{ImageFrames, Outcome, Work};
use super::pixels::{bgra_format, bgra_frame, frame_fits};
use super::read::{Read, Unread};
use super::tracks::ImageTrackData;
use crate::webcodecs::bmp_decoder::{self, BmpDecoder};

pub(super) fn read_bmp(data: &[u8], data_complete: bool) -> Result<Read, Unread> {
  match BmpDecoder::new(data) {
    Ok(_) => Ok((ImageTrackData::new(1, None), Box::new(BmpFrame))),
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
    let failed = || Outcome::Failed(vec![0]);
    let Ok(bmp) = BmpDecoder::new(work.data()) else {
      return failed();
    };
    // an image too large for a frame only has its data checked (see `frame_fits`)
    let fits = frame_fits(bmp.width(), bmp.height());
    let pixels = if fits {
      bmp.decode()
    } else {
      bmp.check().map(|()| Vec::new())
    };
    let frame = match pixels {
      Err(bmp_decoder::TRUNCATED) if !work.complete() => return Outcome::Pending,
      Ok(pixels) if fits => bgra_frame(bmp.width(), bmp.height(), &pixels),
      _ => None,
    };
    let Some(frame) = frame else {
      return failed();
    };
    let format = bgra_format(bmp.has_alpha());
    work.only_frame(DecodedFrame::new(frame, format, None))
  }
}
