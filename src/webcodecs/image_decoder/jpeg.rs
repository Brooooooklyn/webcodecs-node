//! The frame of a JPEG

use super::failure::{frame_failure, reject_metadata};
use super::frame_cache::DecodedFrame;
use super::hooks::after_jpeg_decode;
use super::read::FrameCall;
use super::state::ImageDecoderInner;
use crate::codec::Frame;
use crate::codec::jpeg::{JpegDecode, decode_jpeg, jpeg_info};
use crate::ffi::AVPixelFormat;
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::error::invalid_state_error;
use napi::bindgen_prelude::*;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// The JPEG frame decode that a decode() runs (see `ImageDecoderInner::jpeg_fill`). It ends when
/// that decode() has its result, also on an error or a panic, and wakes the calls that wait for
/// it. A reset() moves `cache_epoch`: the calls made after it do not wait for this one.
pub(super) struct JpegFill<'a> {
  pub(super) inner: &'a Arc<Mutex<ImageDecoderInner>>,
  pub(super) epoch: u64,
}

impl Drop for JpegFill<'_> {
  fn drop(&mut self) {
    if let Ok(mut guard) = self.inner.lock() {
      if guard.jpeg_fill == Some(self.epoch) {
        guard.jpeg_fill = None;
      }
      guard.decode_notify.notify_waiters();
    }
  }
}

/// Read the data so far: the metadata, and the frame when Chrome decodes it now (`jpeg_frame`)
pub(super) fn read_jpeg(inner: &Arc<Mutex<ImageDecoderInner>>, call: FrameCall) -> Result<()> {
  let (data, desired, state) = {
    let guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    if guard.closed {
      return Err(invalid_state_error("ImageDecoder is closed"));
    }
    let state = JpegState {
      all_data: guard.all_data,
      complete: guard.complete.load(Ordering::Acquire),
      rgb_decode: guard.rgb_decode,
      cache_epoch: guard.cache_epoch,
    };
    let desired = guard.desired_width.zip(guard.desired_height);
    (guard.data.clone(), desired, state)
  };
  let Some((frame, format)) = jpeg_frame(inner, &data, desired, state, call)? else {
    return Ok(());
  };
  let frame = DecodedFrame::new(frame, format, None);
  let mut guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if guard.closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  // A reset() drops the frame of the work in flight
  if guard.cache_epoch == state.cache_epoch {
    guard.frames.insert(0, frame, Some(0));
  }
  Ok(())
}

/// What `jpeg_frame` needs of the decoder state, read with the data
#[derive(Clone, Copy)]
pub(super) struct JpegState {
  pub(super) all_data: bool,
  pub(super) complete: bool,
  pub(super) rgb_decode: bool,
  pub(super) cache_epoch: u64,
}

/// Chrome's frame for a JPEG: Blink's JPEGImageDecoder on the libjpeg-turbo Chrome ships (see
/// `codec::jpeg`), at M/8 of its size for desiredWidth/desiredHeight (`jpeg_scale_numerator`).
/// - The header is the metadata. Chrome rejects it when it is bad, when the data ends before it
///   does, or when M is 0.
/// - Like Chrome, the frame is decoded only for a decode() (see `FrameCall`), or, once Chrome
///   decodes to RGB, as the data arrives. A decode of part of the data that gets to output rows
///   makes Chrome decode to RGB from then on (`rgb_decode`): the frame is YUV planes only when
///   no decode got that far before all the data was here, else BGRX.
/// - None: no frame (yet). The data so far ends before the image does, or nothing decoded it.
pub(super) fn jpeg_frame(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  data: &[u8],
  desired: Option<(u32, u32)>,
  state: JpegState,
  call: FrameCall,
) -> Result<Option<(Frame, VideoPixelFormat)>> {
  let all_data = state.all_data;
  let allow_yuv = all_data && !state.rgb_decode;
  let info = match jpeg_info(data, 8, allow_yuv) {
    Ok(Some(info)) => info,
    Ok(None) if !all_data => {
      return Err(Error::new(
        Status::GenericFailure,
        "The JPEG header has not arrived yet",
      ));
    }
    // A header cut short by the end of the data fails only once the data is complete.
    Ok(None) => return Err(reject_metadata(inner, true)),
    Err(_) => return Err(reject_metadata(inner, false)),
  };
  let scale = desired.map_or(8, |desired| {
    jpeg_scale_numerator(info.width, info.height, desired)
  });
  // Chrome rejects the metadata and closes the decoder.
  if scale == 0 {
    return Err(reject_metadata(inner, false));
  }
  let decode = match call {
    FrameCall::Probe => state.rgb_decode,
    // Not after a reset(): Chrome checks the abort flag before it decodes
    // (image_decoder_core.cc Decode).
    FrameCall::Decode(epoch) => all_data && state.complete && epoch == state.cache_epoch,
    FrameCall::Arrival(_) => true,
  };
  if !decode {
    return Ok(None);
  }
  let attempt = call != FrameCall::Probe;
  let result = decode_jpeg(data, scale, allow_yuv);
  after_jpeg_decode();
  if attempt
    && !all_data
    && matches!(
      result,
      Ok(JpegDecode::Frame(_) | JpegDecode::Incomplete { rows_started: true })
    )
    && let Ok(mut guard) = inner.lock()
  {
    guard.rgb_decode = true;
  }
  match result {
    Ok(JpegDecode::Frame(mut frame)) => {
      frame.set_pts(0);
      let format = match frame.format() {
        // alpha 255
        AVPixelFormat::Bgra => VideoPixelFormat::BGRX,
        yuv => VideoPixelFormat::from_av_format(yuv).unwrap_or(VideoPixelFormat::I420),
      };
      Ok(Some((frame, format)))
    }
    // Part of the data. Chrome resolves `completed` before it tries the frame with all the data.
    Ok(JpegDecode::Incomplete { .. })
      if !all_data
        || !inner
          .lock()
          .is_ok_and(|guard| guard.complete.load(Ordering::Acquire)) =>
    {
      Ok(None)
    }
    // A frame Chrome fails to decode fails the decoder (see `frame_failed`) when Chrome tries
    // it: an error as soon as it decodes it, data that ends before the image does at a decode()
    // once the data is complete. Only recorded here, with the epoch this work was made for: the
    // JS thread applies it.
    result => {
      if let Ok(mut guard) = inner.lock() {
        // A close() that came first wins (`ImageDecoder::close`), as for a frame that decodes
        // (`read_jpeg`).
        if guard.closed {
          return Err(invalid_state_error("ImageDecoder is closed"));
        }
        if (attempt || result.is_err()) && guard.frame_failed.is_none() {
          guard.frame_failed = Some(match call {
            FrameCall::Decode(epoch) | FrameCall::Arrival(epoch) => epoch,
            FrameCall::Probe => state.cache_epoch,
          });
        }
      }
      Err(frame_failure(0))
    }
  }
}

/// Chrome's scale numerator M: libjpeg decodes a JPEG at M/8 of its size so that its 4-byte
/// pixels fit the budget that desiredWidth/desiredHeight give
/// (JPEGImageDecoder::DesiredScaleNumerator, CalculateMaxDecodedBytes). 8 is full size; 0 means
/// that even 1/8 is over the budget, and Chrome then fails. Chrome computes in 32 bits: a side
/// of 2^31 or more is a negative int (no budget), and the byte counts wrap.
pub(super) fn jpeg_scale_numerator(width: u32, height: u32, desired: (u32, u32)) -> u32 {
  let (desired_width, desired_height) = (desired.0 as i32, desired.1 as i32);
  // An empty SkISize sets no budget.
  if desired_width <= 0 || desired_height <= 0 {
    return 8;
  }
  let max_bytes = (desired_width as u32)
    .wrapping_mul(desired_height as u32)
    .wrapping_mul(4);
  let original_bytes = width.wrapping_mul(height).wrapping_mul(4);
  if original_bytes <= max_bytes {
    return 8;
  }
  ((f64::from(max_bytes) / f64::from(original_bytes)).sqrt() * 8.0).floor() as u32
}

#[cfg(test)]
mod tests {
  use super::super::decode::decode_frame;
  use super::super::failure::{
    abort_if_reset, apply_frame_failure, frame_failure, frame_failure_pending, take_frame_failure,
  };
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{
    JPEG_420, TRUNCATED_JPEG, TWELVE_BIT_JPEG, close, decode_elsewhere, decode_with_hook,
    failed_open_jpeg_stream, jpeg_decoder, reason, reset,
  };
  use super::jpeg_scale_numerator;
  use std::cell::RefCell;
  use std::rc::Rc;
  use std::sync::{Arc, Mutex};

  #[test]
  fn computes_chromes_jpeg_scale_numerator() {
    // (JPEG size, desired size, M): Chrome 155 decodes at ceil(size * M / 8), and fails for 0
    for ((width, height), desired, m) in [
      ((64, 48), (32, 24), 4),
      ((64, 48), (63, 47), 7),
      ((64, 48), (64, 12), 4),
      ((64, 48), (31, 23), 3),
      ((64, 48), (64, 48), 8),
      ((64, 48), (128, 96), 8),
      ((64, 48), (7, 6), 0),
      ((64, 48), (0, 24), 8),
      ((37, 9), (36, 8), 7),
      ((4000, 3000), (800, 600), 1),
      ((4000, 3000), (999, 749), 1),
      ((4000, 3000), (1000, 750), 2),
      ((4000, 3000), (3999, 2999), 7),
      ((4000, 3000), (499, 374), 0),
      ((4000, 3000), (16000, 1), 0),
      // the budget (4 bytes per desired pixel) wraps at 2^32
      ((4000, 3000), (32768, 32768), 0),
      ((4000, 3000), (32768, 32769), 0),
      ((4000, 3000), (46341, 46341), 0),
      ((4000, 3000), (65535, 65535), 8),
      ((64, 48), (65536, 16384), 0),
      ((64, 48), (65536, 16385), 8),
      ((320, 240), (65536, 16385), 7),
      ((320, 240), (46341, 46341), 1),
      // a side of 2^31 or more is a negative int: no budget
      ((4000, 3000), (1 << 31, 24), 8),
      ((4000, 3000), (1 << 31, 1 << 31), 8),
      ((320, 240), (u32::MAX, 1), 8),
    ] {
      assert_eq!(
        jpeg_scale_numerator(width, height, desired),
        m,
        "{width}x{height} at {desired:?}"
      );
    }
  }

  #[test]
  fn a_jpeg_frame_failure_closes_the_decoder_on_the_js_thread() {
    let inner = jpeg_decoder(TRUNCATED_JPEG);
    let (error, ran) = decode_with_hook(&inner, 0, 0, || {});
    assert!(ran);
    assert_eq!(error, "Failed to decode frame at index 0");
    // The work only records the failure, with its epoch
    {
      let guard = inner.lock().unwrap();
      assert!(!guard.closed);
      assert_eq!(guard.frame_failed, Some(0));
    }
    // The decode() closes the decoder on the JS thread, as it settles
    assert_eq!(
      apply_frame_failure(&inner, 0, 0, frame_failure(0)).reason,
      "Failed to decode frame at index 0"
    );
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_reset_while_the_jpeg_work_runs_keeps_the_failure_for_the_next_decode() {
    let inner = jpeg_decoder(TRUNCATED_JPEG);
    let hook_inner = inner.clone();
    let (error, ran) = decode_with_hook(&inner, 0, 0, move || reset(&hook_inner));
    assert!(ran);
    assert_eq!(error, "Failed to decode frame at index 0");
    {
      let guard = inner.lock().unwrap();
      // Like Chrome, the reset() dropped what the work found: the decoder is still open
      assert!(!guard.closed);
      // and it stays failed, like Chrome's decoder: the failure of the work made at epoch 0
      assert_eq!(guard.frame_failed, Some(0));
    }
    assert_eq!(
      reason(abort_if_reset(&inner, 0)),
      "AbortError: Aborted by reset."
    );
    // Like Chrome, the next decode() fails, whatever the frame index, and closes the decoder on
    // the JS thread
    let (error, ran) = decode_with_hook(&inner, 1, 1, || {});
    assert!(!ran);
    assert_eq!(error, "Failed to decode frame at index 1");
    assert!(!inner.lock().unwrap().closed);
    assert_eq!(
      apply_frame_failure(&inner, 1, 1, frame_failure(1)).reason,
      "Failed to decode frame at index 1"
    );
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_reset_before_the_jpeg_work_starts_runs_no_libjpeg() {
    let inner = jpeg_decoder(TRUNCATED_JPEG);
    reset(&inner);
    let (_, ran) = decode_with_hook(&inner, 0, 0, || {});
    // Like Chrome, which checks the abort flag before it decodes
    assert!(!ran);
    {
      let guard = inner.lock().unwrap();
      assert!(!guard.closed);
      assert!(guard.frame_failed.is_none());
    }
    assert_eq!(
      reason(abort_if_reset(&inner, 0)),
      "AbortError: Aborted by reset."
    );
    // The next decode() does the work, and fails; it closes the decoder on the JS thread
    let (error, ran) = decode_with_hook(&inner, 0, 1, || {});
    assert!(ran);
    assert_eq!(error, "Failed to decode frame at index 0");
    assert!(!inner.lock().unwrap().closed);
    apply_frame_failure(&inner, 1, 0, frame_failure(0));
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_close_while_the_jpeg_work_runs_wins() {
    let inner = jpeg_decoder(TRUNCATED_JPEG);
    let hook_inner = inner.clone();
    let (error, ran) = decode_with_hook(&inner, 0, 0, move || close(&hook_inner));
    assert!(ran);
    assert_eq!(error, "InvalidStateError: ImageDecoder is closed");
    let guard = inner.lock().unwrap();
    assert!(guard.closed);
    assert!(guard.frame_failed.is_none());
  }

  #[test]
  fn a_close_after_a_kept_jpeg_failure_wins() {
    let inner = jpeg_decoder(TRUNCATED_JPEG);
    let hook_inner = inner.clone();
    decode_with_hook(&inner, 0, 0, move || reset(&hook_inner));
    close(&inner);
    let (error, ran) = decode_with_hook(&inner, 0, 1, || {});
    assert!(!ran);
    assert_eq!(error, "InvalidStateError: ImageDecoder is closed");
  }

  /// A decode() of a buffered JPEG made while another one's libjpeg decode runs, and what the
  /// first one returns. Checks that the second one waits and is woken when the first one ends.
  fn decode_during_another(data: &[u8]) -> (Arc<Mutex<ImageDecoderInner>>, String) {
    let inner = jpeg_decoder(data);
    let notify = inner.lock().unwrap().decode_notify.clone();
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    let second = Rc::new(RefCell::new(String::new()));
    let (hook_inner, hook_second) = (inner.clone(), second.clone());
    let (first, ran) = decode_with_hook(&inner, 0, 0, move || {
      *hook_second.borrow_mut() = decode_elsewhere(&hook_inner, 0);
    });
    assert!(ran);
    // Like Chrome's decoder thread, which decodes the frame once: the second call runs no libjpeg
    assert_eq!(*second.borrow(), "pending");
    // The end of the first call's decode wakes it
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(notified.as_mut().poll(&mut cx).is_ready());
    assert_eq!(inner.lock().unwrap().jpeg_fill, None);
    (inner, first)
  }

  #[test]
  fn a_jpeg_decode_made_while_another_decodes_takes_its_frame() {
    let (inner, first) = decode_during_another(JPEG_420);
    assert_eq!(first, "ok");
    let (second, ran) = decode_with_hook(&inner, 0, 0, || {});
    assert!(!ran);
    assert_eq!(second, "ok");
  }

  #[test]
  fn a_jpeg_decode_made_while_another_decodes_takes_its_frame_failure() {
    let (inner, first) = decode_during_another(TRUNCATED_JPEG);
    assert_eq!(first, "Failed to decode frame at index 0");
    let (second, ran) = decode_with_hook(&inner, 0, 0, || {});
    assert!(!ran);
    assert_eq!(second, "Failed to decode frame at index 0");
    // Still only recorded: a decode() closes the decoder on the JS thread
    assert!(!inner.lock().unwrap().closed);
  }

  #[test]
  fn a_jpeg_decode_made_after_a_reset_does_not_wait_for_the_decode_before_it() {
    let inner = jpeg_decoder(JPEG_420);
    let second = Rc::new(RefCell::new(String::new()));
    let (hook_inner, hook_second) = (inner.clone(), second.clone());
    let (_, ran) = decode_with_hook(&inner, 0, 0, move || {
      reset(&hook_inner);
      *hook_second.borrow_mut() = decode_elsewhere(&hook_inner, 1);
    });
    assert!(ran);
    assert_eq!(*second.borrow(), "frame");
    assert_eq!(
      reason(abort_if_reset(&inner, 0)),
      "AbortError: Aborted by reset."
    );
    assert_eq!(inner.lock().unwrap().jpeg_fill, None);
  }

  #[test]
  fn a_jpeg_frame_failure_found_for_a_waiting_decode_closes_the_decoder_on_the_js_thread() {
    let inner = failed_open_jpeg_stream(TWELVE_BIT_JPEG);
    // The collector left the decoder open, and so does the decode(), off the JS thread
    assert!(!inner.lock().unwrap().closed);
    let error = decode_frame(&inner, 0, 0).err().unwrap();
    assert!(!inner.lock().unwrap().closed);
    // It closes the decoder on the JS thread
    assert_eq!(
      apply_frame_failure(&inner, 0, 0, error).reason,
      "Failed to decode frame at index 0"
    );
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_reset_before_the_js_thread_keeps_a_jpeg_frame_failure_for_the_next_decode() {
    let inner = failed_open_jpeg_stream(TWELVE_BIT_JPEG);
    let error = decode_frame(&inner, 0, 0).err().unwrap();
    // Like Chrome, a reset() made before the failure reaches the JS thread (in the task of the
    // decode(), say) drops it
    reset(&inner);
    assert_eq!(
      apply_frame_failure(&inner, 0, 0, error).reason,
      "AbortError: Aborted by reset."
    );
    {
      let guard = inner.lock().unwrap();
      assert!(!guard.closed);
      assert_eq!(guard.frame_failed, Some(0));
    }
    // The next decode() fails and closes the decoder
    let error = decode_frame(&inner, 0, 1).err().unwrap();
    assert!(!inner.lock().unwrap().closed);
    assert_eq!(
      apply_frame_failure(&inner, 1, 0, error).reason,
      "Failed to decode frame at index 0"
    );
    assert!(inner.lock().unwrap().closed);
  }

  #[test]
  fn a_close_before_the_js_thread_wins_over_a_jpeg_frame_failure() {
    let inner = failed_open_jpeg_stream(TWELVE_BIT_JPEG);
    let error = decode_frame(&inner, 0, 0).err().unwrap();
    close(&inner);
    assert_eq!(
      apply_frame_failure(&inner, 0, 0, error).reason,
      "InvalidStateError: ImageDecoder is closed"
    );
  }

  #[test]
  fn a_decode_made_after_a_kept_jpeg_failure_owns_it_through_its_try() {
    let inner = failed_open_jpeg_stream(TWELVE_BIT_JPEG);
    reset(&inner);
    // The try that a decode() made after the reset() posted fails at once, like Chrome's
    assert!(!take_frame_failure(&inner, 0));
    assert!(take_frame_failure(&inner, 1));
    let guard = inner.lock().unwrap();
    assert_eq!(guard.frame_failed, Some(1));
    assert!(frame_failure_pending(&guard));
  }
}
