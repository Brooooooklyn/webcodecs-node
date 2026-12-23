//! The frames of a JPEG XL

use super::failure::{incomplete_data, reject_metadata};
use super::ffmpeg::create_image_decoder;
use super::state::{CachedFrame, ImageDecoderInner};
use crate::codec::{CodecContext, CodecResult, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::jxl::{Jxl, codestream, parse};
use napi::bindgen_prelude::*;
use std::sync::{Arc, Mutex};

/// The frames up to the first one that does not decode
pub(super) struct JxlFrames {
  /// See `JxlImage`
  pub(super) repetition: Option<f64>,
  pub(super) durations: Vec<i64>,
  pub(super) frames: Vec<CachedFrame>,
}

pub(super) fn jxl_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  data: &[u8],
  data_complete: bool,
) -> Result<JxlFrames> {
  let Some(codestream) = codestream(data) else {
    return Err(reject_metadata(inner, false));
  };
  let image = match parse(&codestream) {
    Jxl::Ready(image) if image.ended => image,
    Jxl::Bad => return Err(reject_metadata(inner, false)),
    // Chrome fails an animation that is cut short, too
    _ if data_complete => return Err(reject_metadata(inner, true)),
    _ => return Err(incomplete_data()),
  };
  let mut session = JxlSession::new(&codestream);
  let mut frames = Vec::new();
  let mut timestamp = 0;
  for &duration in &image.durations {
    let frame = session
      .as_mut()
      .and_then(|session| session.next().ok().flatten())
      .and_then(|frame| {
        let source = DecodedSource::Image {
          codec: AVCodecID::Jpegxl,
          alpha: None,
          yuv: None,
          pixels: PixelHint::None,
        };
        decoded_frame_format(frame, source).ok()
      });
    let Some((mut frame, format)) = frame else {
      break;
    };
    frame.set_pts(timestamp);
    timestamp += duration;
    frames.push(CachedFrame::Decoded {
      frame: frame.into_shared(),
      format,
      duration: image.repetition.is_some().then_some(duration),
    });
  }
  if frames.len() < image.durations.len() && !data_complete {
    return Err(incomplete_data());
  }
  Ok(JxlFrames {
    repetition: image.repetition,
    durations: image.durations,
    frames,
  })
}

/// FFmpeg's libjxl decoder on one codestream, frame by frame. Reading it past its last frame is
/// not safe: the decoder then takes the bytes that follow for another image, and never returns
/// when they end too early (see `crate::webcodecs::jxl`).
pub(super) struct JxlSession {
  context: CodecContext,
  /// The end of the data was sent
  flushed: bool,
}

impl JxlSession {
  pub(super) fn new(codestream: &[u8]) -> Option<Self> {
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
  pub(super) fn next(&mut self) -> CodecResult<Option<Frame>> {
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
