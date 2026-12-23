//! The frames of a JPEG XL

use super::ffmpeg::create_image_decoder;
use super::frame_cache::DecodedFrame;
use super::frames::{FrameReader, ImageFrames, Outcome, Work, decode_in_order, timestamps};
use super::read::{Read, Unread, one_track};
use super::tracks::ImageTrackData;
use crate::codec::{CodecContext, CodecResult, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::jxl::{Jxl, JxlImage, codestream, parse};
use std::sync::Arc;

pub(super) fn read_jxl(data: &[u8], data_complete: bool) -> Result<Read, Unread> {
  let Some(codestream) = codestream(data) else {
    return Err(Unread::Rejected { at_end: false });
  };
  let image = match parse(&codestream) {
    // While the data streams in, the track has the frames whose headers have come
    Jxl::Ready(image) if image.ended || !data_complete => image,
    Jxl::Bad => return Err(Unread::Rejected { at_end: false }),
    // Chrome fails an animation that is cut short, too
    _ if data_complete => return Err(Unread::Rejected { at_end: true }),
    _ => return Err(Unread::Incomplete),
  };
  let track = ImageTrackData::new(image.durations.len(), image.repetition);
  let timestamps = timestamps(image.durations.iter().copied());
  let sequence = JxlSequence { image, timestamps };
  Ok(one_track(track, JxlFrames(Arc::new(sequence))))
}

struct JxlSequence {
  image: JxlImage,
  timestamps: Vec<i64>,
}

struct JxlFrames(Arc<JxlSequence>);

impl ImageFrames for JxlFrames {
  fn decode(&self, work: &Work, index: usize) -> Outcome {
    // libjxl keeps the frames that others are made of to itself: every picture is decoded from the
    // first one on
    decode_in_order(
      work,
      index,
      |_| false,
      || {
        let decoder = codestream(work.data()).and_then(|codestream| JxlDecoder::new(&codestream));
        match decoder {
          Some(decoder) => Ok(Box::new(JxlReader {
            sequence: self.0.clone(),
            decoder,
          })),
          None => Err(Outcome::FrameFailed),
        }
      },
    )
  }
}

struct JxlReader {
  sequence: Arc<JxlSequence>,
  decoder: JxlDecoder,
}

impl FrameReader for JxlReader {
  /// It got the codestream as far as it went
  fn takes_more_data(&self) -> bool {
    false
  }

  fn read(&mut self, work: &Work, i: usize, wanted: &dyn Fn(u32, u32) -> bool) -> Option<Outcome> {
    let JxlSequence { image, timestamps } = &*self.sequence;
    let Ok(Some(frame)) = self.decoder.next() else {
      // Only the data of the last frame can still be on its way
      let last = i + 1 == image.durations.len();
      return Some(if last && !work.complete() {
        Outcome::Pending
      } else {
        Outcome::FrameFailed
      });
    };
    if !wanted(frame.width(), frame.height()) {
      return None;
    }
    let source = DecodedSource::Image {
      codec: AVCodecID::Jpegxl,
      alpha: None,
      yuv: None,
      pixels: PixelHint::None,
    };
    let Ok((mut frame, format)) = decoded_frame_format(frame, source) else {
      return Some(Outcome::FrameFailed);
    };
    frame.set_pts(timestamps[i]);
    let duration = image.repetition.is_some().then(|| image.durations[i]);
    Some(Outcome::Frame(DecodedFrame::new(frame, format, duration)))
  }
}

/// FFmpeg's libjxl decoder on one codestream, frame by frame. Reading it past its last frame is
/// not safe: the decoder then takes the bytes that follow for another image, and never returns
/// when they end too early (see `crate::webcodecs::jxl`).
struct JxlDecoder {
  context: CodecContext,
  /// The end of the data was sent
  flushed: bool,
}

impl JxlDecoder {
  fn new(codestream: &[u8]) -> Option<Self> {
    let mut context = create_image_decoder(AVCodecID::JpegxlAnim, None).ok()?;
    let mut packet = Packet::new().ok()?;
    packet.copy_data_from(codestream).ok()?;
    context.send_packet(Some(&packet)).ok()?;
    Some(Self {
      context,
      flushed: false,
    })
  }

  /// The next frame, or None when its data ends early
  fn next(&mut self) -> CodecResult<Option<Frame>> {
    if let Some(frame) = self.context.receive_frame()? {
      return Ok(Some(frame));
    }
    // the last frame of a codestream comes once the decoder knows that no more data does
    if self.flushed {
      return Ok(None);
    }
    self.flushed = true;
    self.context.send_packet(None)?;
    self.context.receive_frame()
  }
}
