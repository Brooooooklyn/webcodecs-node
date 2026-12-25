//! The frames of a GIF

use super::frame_cache::DecodedFrame;
use super::frames::{Base, Drawn, ImageFrames, Outcome, Work, decode_drawn, timestamps};
use super::pixels::{bgra_format, canvas, frame_fits, tag_colors, tag_rgb};
use super::read::{Read, Unread, one_track};
use super::tracks::ImageTrackData;
use crate::webcodecs::gif_decoder::{self, GifDecoder};
use crate::webcodecs::icc::SRGB;

pub(super) fn read_gif(data: &[u8], data_complete: bool) -> Result<Read, Unread> {
  let gif = match GifDecoder::new(data) {
    Ok(gif) => gif,
    Err(gif_decoder::TRUNCATED) if !data_complete => return Err(Unread::Incomplete),
    Err(error) => {
      return Err(Unread::Rejected {
        at_end: error == gif_decoder::TRUNCATED,
      });
    }
  };
  let count = gif.frames().len();
  if count == 0 && !data_complete {
    return Err(Unread::Incomplete);
  }
  let track = ImageTrackData::new(count, Some(gif.repetition_count()));
  let timestamps = timestamps((0..count).map(|i| duration(&gif, i)));
  Ok(one_track(track, GifFrames { gif, timestamps }))
}

/// Like Chrome, a frame lasts its Graphic Control delay
fn duration(gif: &GifDecoder, i: usize) -> i64 {
  i64::from(gif.frames()[i].delay) * 10_000
}

struct GifFrames {
  gif: GifDecoder,
  timestamps: Vec<i64>,
}

impl ImageFrames for GifFrames {
  fn decode(&self, work: &Work, index: usize) -> Outcome {
    let gif = &self.gif;
    let canvas_bytes = gif.width() as usize * gif.height() as usize * 4;
    decode_drawn(work, index, gif.links(), canvas_bytes, |i, base| {
      self.draw(work, i, base)
    })
  }
}

impl GifFrames {
  fn draw(&self, work: &Work, i: usize, base: Option<Base>) -> Drawn {
    let gif = &self.gif;
    let failed = |error| match error {
      gif_decoder::TRUNCATED if !work.complete() => Drawn::Pending,
      _ => Drawn::Failed,
    };
    // A file that is small next to its canvas (35 bytes can declare 1 GiB) is checked before there
    // is a canvas. That is all that is done for a canvas too large for a frame (see `frame_fits`).
    let fits = frame_fits(gif.width(), gif.height());
    let canvas_bytes = gif.width() as usize * gif.height() as usize * 4;
    if !fits || canvas_bytes / 64 > work.data().len() {
      match gif.draw(work.data(), i, &mut [], 0) {
        Err(error) => return failed(error),
        Ok(()) if !fits => return Drawn::Failed,
        Ok(()) => {}
      }
    }
    let Some(mut frame) = canvas(gif.width(), gif.height(), base) else {
      return Drawn::Failed;
    };
    let row = frame.linesize(0) as usize / 4;
    let Some(pixels) = frame.plane_data_mut(0) else {
      return Drawn::Failed;
    };
    if let Err(error) = gif.draw(work.data(), i, pixels, row) {
      return failed(error);
    }
    frame.set_pts(self.timestamps[i]);
    tag_rgb(&mut frame);
    tag_colors(&mut frame, SRGB);
    let format = bgra_format(gif.links()[i].has_alpha);
    Drawn::Frame(DecodedFrame::new(frame, format, Some(duration(gif, i))))
  }
}

#[cfg(test)]
mod tests {
  use super::super::decode::decode_frame;
  use super::super::failure::{abort_if_reset, apply_frame_failure};
  use super::super::read::{FrameCall, read_data};
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{close, reason, reset, unread_decoder};
  use crate::ffi::AVCodecID;
  use parking_lot::Mutex;
  use std::sync::Arc;

  /// gif(4, 2, PALETTE, [fullFrame({ codes: BAD_CODES })]) of image-decoder.spec.ts: its one frame
  /// fails, so every frame does
  const BAD_GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x04, 0x00, 0x02, 0x00, 0xf1, 0x00, 0x00, 0xff, 0x00, 0x00,
    0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
    0x02, 0x00, 0x00, 0x02, 0x01, 0x3c, 0x00, 0x3b,
  ];

  fn bad_gif() -> Arc<Mutex<ImageDecoderInner>> {
    let inner = unread_decoder(BAD_GIF, AVCodecID::Gif, false);
    assert_eq!(
      reason(read_data(&inner, FrameCall::Probe, true, false)),
      "ok"
    );
    inner
  }

  #[test]
  fn a_gif_whose_frames_all_fail_closes_the_decoder() {
    let inner = bad_gif();
    assert_eq!(
      reason(decode_frame(&inner, 0, 0)),
      "Failed to decode frame at index 0"
    );
    let guard = inner.lock();
    assert!(guard.closed);
    assert!(guard.frames_failed);
  }

  #[test]
  fn a_gif_decode_made_before_a_reset_keeps_the_failure_for_the_next_decode() {
    let inner = bad_gif();
    // The reset() lands once the call's turn has come (`abort_if_reset`), before its work: the
    // call decodes the frame for the new cache_epoch, and it fails
    reset(&inner);
    assert_eq!(
      reason(decode_frame(&inner, 0, 0)),
      "Failed to decode frame at index 0"
    );
    {
      let guard = inner.lock();
      // Like Chrome, the reset() dropped what the call found: the decoder is still open
      assert!(!guard.closed);
      // and it stays failed, like Chrome's decoder
      assert!(guard.frames_failed);
    }
    assert_eq!(
      reason(abort_if_reset(&inner, 0)),
      "AbortError: Aborted by reset."
    );
    // Like Chrome, the next decode() fails, whatever the frame index (the GIF has no frame 1),
    // and closes the decoder on the JS thread
    let error = decode_frame(&inner, 1, 1).err().unwrap();
    assert_eq!(error.reason, "Failed to decode frame at index 1");
    assert!(!inner.lock().closed);
    assert_eq!(
      apply_frame_failure(&inner, 1, 1, error).reason,
      "Failed to decode frame at index 1"
    );
    assert!(inner.lock().closed);
  }

  #[test]
  fn a_close_after_a_kept_gif_failure_wins() {
    let inner = bad_gif();
    reset(&inner);
    let _ = decode_frame(&inner, 0, 0);
    close(&inner);
    assert_eq!(
      reason(decode_frame(&inner, 0, 1)),
      "InvalidStateError: ImageDecoder is closed"
    );
  }
}
