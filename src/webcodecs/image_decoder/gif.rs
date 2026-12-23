//! The frames of a GIF

use super::failure::{incomplete_data, reject_metadata};
use super::pixels::{bgra_frame, frame_fits};
use super::state::{CachedFrame, ImageDecoderInner};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::gif_decoder::{self, GifDecoder};
use napi::bindgen_prelude::*;
use std::sync::{Arc, Mutex};

/// The frames of a GIF, drawn like Chrome draws them, and its repetition count. While more data
/// can come, the frames from the first one whose data ends early are pending. Like Chrome, each
/// frame lasts its Graphic Control delay, and starts when the frames before it end.
pub(super) fn gif_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  data: &[u8],
  data_complete: bool,
  prefer_animation: Option<bool>,
) -> Result<(Vec<CachedFrame>, f64)> {
  let gif = match GifDecoder::new(data) {
    Ok(gif) => gif,
    Err(gif_decoder::TRUNCATED) if !data_complete => return Err(incomplete_data()),
    Err(error) => return Err(reject_metadata(inner, error == gif_decoder::TRUNCATED)),
  };
  // preferAnimation false keeps the first frame only
  let count = if prefer_animation == Some(false) {
    1
  } else {
    gif.frames().len()
  };
  // a canvas too large for a frame only has its data checked (see `frame_fits`)
  let fits = frame_fits(gif.width(), gif.height());
  let decoded = if fits { gif.decode() } else { gif.check() };
  let mut frames = Vec::new();
  let mut timestamp = 0;
  for (info, pixels) in gif.frames().iter().zip(decoded).take(count) {
    let format = if info.has_alpha {
      VideoPixelFormat::BGRA
    } else {
      VideoPixelFormat::BGRX
    };
    let frame = match pixels {
      Err(gif_decoder::TRUNCATED) if !data_complete => {
        frames.resize(count, CachedFrame::Pending);
        break;
      }
      Ok(pixels) if fits => bgra_frame(gif.width(), gif.height(), &pixels, timestamp),
      _ => None,
    };
    let duration = i64::from(info.delay) * 10_000;
    frames.push(match frame {
      Some(frame) => CachedFrame::Decoded {
        frame: frame.into_shared(),
        format,
        duration: Some(duration),
      },
      None => CachedFrame::Failed {
        required: info
          .required
          .filter(|&i| matches!(frames[i], CachedFrame::Failed { .. })),
      },
    });
    timestamp += duration;
  }
  if frames.is_empty() && !data_complete {
    return Err(incomplete_data());
  }
  Ok((frames, gif.repetition_count()))
}

#[cfg(test)]
mod tests {
  use super::super::decode::decode_cached_frame;
  use super::super::failure::{abort_if_reset, apply_frame_failure};
  use super::super::testing::{close, decoder, reason, reset};
  use crate::ffi::AVCodecID;

  /// gif(4, 2, PALETTE, [fullFrame({ codes: BAD_CODES })]) of image-decoder.spec.ts: its one frame
  /// fails, so every frame does
  const BAD_GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x04, 0x00, 0x02, 0x00, 0xf1, 0x00, 0x00, 0xff, 0x00, 0x00,
    0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
    0x02, 0x00, 0x00, 0x02, 0x01, 0x3c, 0x00, 0x3b,
  ];

  #[test]
  fn a_gif_whose_frames_all_fail_closes_the_decoder() {
    let inner = decoder(BAD_GIF, AVCodecID::Gif, "image/gif");
    assert_eq!(
      reason(decode_cached_frame(&inner, 0, 0)),
      "Failed to decode frame at index 0"
    );
    let guard = inner.lock().unwrap();
    assert!(guard.closed);
    assert!(guard.frames_failed);
  }

  #[test]
  fn a_gif_decode_made_before_a_reset_keeps_the_failure_for_the_next_decode() {
    let inner = decoder(BAD_GIF, AVCodecID::Gif, "image/gif");
    // The reset() lands once the call's turn has come (`abort_if_reset`), before its work: the
    // call builds the frames again, for the new cache_epoch, and they all fail
    reset(&inner);
    assert_eq!(
      reason(decode_cached_frame(&inner, 0, 0)),
      "Failed to decode frame at index 0"
    );
    {
      let guard = inner.lock().unwrap();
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
    let error = decode_cached_frame(&inner, 1, 1).err().unwrap();
    assert_eq!(error.reason, "Failed to decode frame at index 1");
    assert!(!inner.lock().unwrap().closed);
    assert_eq!(
      apply_frame_failure(&inner, 1, 1, error).reason,
      "Failed to decode frame at index 1"
    );
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_close_after_a_kept_gif_failure_wins() {
    let inner = decoder(BAD_GIF, AVCodecID::Gif, "image/gif");
    reset(&inner);
    let _ = decode_cached_frame(&inner, 0, 0);
    close(&inner);
    assert_eq!(
      reason(decode_cached_frame(&inner, 0, 1)),
      "InvalidStateError: ImageDecoder is closed"
    );
  }
}
