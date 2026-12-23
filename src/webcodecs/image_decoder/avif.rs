//! The frames of an AVIF

use super::ffmpeg::create_image_decoder;
use crate::codec::{CodecContext, CodecError, Frame, Packet};
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::avif::{AvifImage, AvifSamples};
use crate::webcodecs::decoded_frame::avif_frame;
use napi::bindgen_prelude::*;

/// Decode an AVIF like Chrome (see `avif`): the colour samples with one AV1 decoder and the alpha
/// samples with another, colour frame i with alpha frame i. While the data streams in, only the
/// frames whose samples have all arrived. Timestamps and durations come from the track.
pub(super) type AvifDecodeResult = (CodecContext, Vec<(Frame, VideoPixelFormat)>, Option<usize>);

pub(super) fn decode_avif(data: &[u8], image: &AvifImage) -> Result<AvifDecodeResult> {
  let arrived = |samples: &AvifSamples, i| samples.arrived(data.len(), i);
  let count = (0..image.color.len())
    .take_while(|&i| arrived(&image.color, i) && image.alpha.iter().all(|a| arrived(a, i)))
    .count();
  let (context, mut frames, color_bad) = decode_av1_samples(data, &image.color, count)?;
  let (mut alpha, alpha_bad) = match &image.alpha {
    Some(alpha) => {
      let (_, frames, bad) = decode_av1_samples(data, alpha, color_bad.unwrap_or(count))?;
      (frames, bad)
    }
    None => (Vec::new(), None),
  };
  let bad_sample = match (color_bad, alpha_bad) {
    (Some(color), Some(alpha)) => Some(color.min(alpha)),
    (Some(index), None) | (None, Some(index)) => Some(index),
    _ => None,
  };
  if let Some(index) = bad_sample {
    frames.truncate(index);
    alpha.truncate(index);
  }
  // A sample that produced no frame without an error still fails the decode.
  if color_bad.is_none() && alpha_bad.is_none() && frames.len() != count {
    return Err(Error::new(
      Status::GenericFailure,
      "Decode failed: an AV1 sample gave no frame",
    ));
  }
  if color_bad.is_none() && alpha_bad.is_none() && image.alpha.is_some() && alpha.len() != count {
    return Err(Error::new(
      Status::GenericFailure,
      "Decode failed: an AV1 sample gave no frame",
    ));
  }
  // Chrome's timing: CrabbyAvif's image_timing gives ticks / timescale seconds as an f64, or 0
  // when the timescale is 0 (an item's), and base::Seconds truncates it to microseconds, with
  // the f64 product (4099999 for 41 ticks at a timescale of 10). `as` truncates and saturates
  // like its saturated_cast.
  let micros = |ticks: u64| match image.timescale {
    0 => 0,
    timescale => (ticks as f64 / f64::from(timescale) * 1_000_000.0) as i64,
  };
  let mut ticks = 0;
  for (i, frame) in frames.iter_mut().enumerate() {
    let duration = u64::from(image.color.duration(i));
    frame.set_pts(micros(ticks));
    frame.set_duration(micros(duration));
    ticks += duration;
  }
  let mut alpha = alpha.into_iter();
  let frames = frames
    .into_iter()
    .enumerate()
    .map(|(i, frame)| {
      avif_frame(frame, alpha.next().as_ref(), image).map_err(|_| {
        Error::new(
          Status::GenericFailure,
          format!("Failed to decode frame at index {i}"),
        )
      })
    })
    .collect::<Result<_>>()?;
  Ok((context, frames, bad_sample))
}

/// Decode the first `count` samples of an AVIF image with an AV1 decoder of their own.
/// The optional index is the first corrupt sample; valid frames before it are kept.
pub(super) fn decode_av1_samples(
  data: &[u8],
  samples: &AvifSamples,
  count: usize,
) -> Result<(CodecContext, Vec<Frame>, Option<usize>)> {
  let (context, frames, bad) = decode_av1_samples_once(data, samples, count)?;
  let required = bad.unwrap_or(count);
  if frames.len() >= required {
    return Ok((context, frames, bad));
  }

  // Delayed output and an earlier no-output failure can leave the prefix short even when a
  // later packet has an explicit error. That error supplies the first known-deficient prefix.
  let upper = bad.map_or(count, |index| index + 1);
  let (bad, valid) = first_bad_prefix(upper, |prefix| {
    let (context, frames, bad) = decode_av1_samples_once(data, samples, prefix)?;
    Ok((bad.is_none() && frames.len() == prefix).then_some((context, frames)))
  })?;
  if let Some((valid_context, valid_frames)) = valid {
    Ok((valid_context, valid_frames, Some(bad)))
  } else {
    Ok((context, frames, Some(bad)))
  }
}

/// Find the first deficient sample and the result for the valid prefix before it. The full
/// `count` prefix is already known deficient. Exponential and binary search use O(log count)
/// probes, without recursion or a probe for every sample.
pub(super) fn first_bad_prefix<T>(
  count: usize,
  mut probe: impl FnMut(usize) -> Result<Option<T>>,
) -> Result<(usize, Option<T>)> {
  debug_assert!(count > 0);
  let mut low = 0;
  let mut high = count;
  let mut valid = None;
  let mut next = 1;
  while next < high {
    match probe(next)? {
      Some(result) => {
        low = next;
        valid = Some(result);
        next = next.saturating_mul(2);
      }
      None => {
        high = next;
        break;
      }
    }
  }
  while high - low > 1 {
    let middle = low + (high - low) / 2;
    match probe(middle)? {
      Some(result) => {
        low = middle;
        valid = Some(result);
      }
      None => high = middle,
    }
  }
  Ok((high - 1, valid))
}

/// Make one decode pass and tag an explicit error without recursively repairing its prefix.
pub(super) fn decode_av1_samples_once(
  data: &[u8],
  samples: &AvifSamples,
  count: usize,
) -> Result<(CodecContext, Vec<Frame>, Option<usize>)> {
  let failed = |e: CodecError| Error::new(Status::GenericFailure, format!("Decode failed: {e}"));
  let fail = |context: CodecContext, frames: Vec<Frame>, _error: CodecError, index: usize| {
    Ok((context, frames, Some(index)))
  };
  let mut context = create_image_decoder(AVCodecID::Av1, Some(samples.config.clone()))?;
  let mut frames = Vec::new();
  for (index, parts) in (0..count).filter_map(|i| samples.sample(data, i).map(|parts| (i, parts))) {
    let mut packet = match Packet::new() {
      Ok(packet) => packet,
      Err(error) => return fail(context, frames, error, index),
    };
    if let Err(error) = packet.copy_parts_from(&parts) {
      return fail(context, frames, error, index);
    }
    match context.decode(Some(&packet)) {
      Ok(decoded) => frames.extend(decoded),
      Err(error) => return fail(context, frames, error, index),
    }
  }
  match context.flush_decoder() {
    Ok(decoded) => frames.extend(decoded),
    Err(error) => {
      if count == 0 {
        return Err(failed(error));
      }
      return Ok((context, frames, Some(count - 1)));
    }
  }
  Ok((context, frames, None))
}

#[cfg(test)]
mod tests {
  use super::super::decode::{FrameCall, cache_decoded_frames, decode_cached_frame};
  use super::super::hooks::BEFORE_STORE_FRAMES;
  use super::super::stream::begin_terminal_refresh;
  use super::super::testing::{decoder, reason, reset};
  use super::first_bad_prefix;
  use crate::ffi::AVCodecID;
  use std::sync::atomic::Ordering;

  #[test]
  fn avif_prefix_search_skips_valid_delayed_samples() {
    // With libdav1d, all three packets can return no frame immediately. Their own flushes give
    // one and two frames for the valid prefixes, but only two for all three samples.
    let mut probes = Vec::new();
    let (bad, valid) = first_bad_prefix(3, |prefix| {
      probes.push(prefix);
      let frames = if prefix < 3 { prefix } else { 2 };
      Ok((frames == prefix).then_some(frames))
    })
    .unwrap();
    assert_eq!(bad, 2);
    assert_eq!(valid, Some(2));
    assert_eq!(probes, [1, 2]);
  }

  #[test]
  fn avif_prefix_search_finds_every_first_deficient_sample() {
    for count in 1..=65 {
      for expected in 0..count {
        let (bad, valid) =
          first_bad_prefix(count, |prefix| Ok((prefix <= expected).then_some(prefix))).unwrap();
        assert_eq!(bad, expected, "count {count}");
        assert_eq!(valid, (expected > 0).then_some(expected), "count {count}");
      }
    }
  }

  #[test]
  fn avif_prefix_search_is_iterative_and_bounded() {
    const COUNT: usize = 2_592_000;
    let mut probes = 0;
    let (bad, valid) = first_bad_prefix(COUNT, |prefix| {
      probes += 1;
      Ok((prefix < COUNT).then_some(prefix))
    })
    .unwrap();
    assert_eq!(bad, COUNT - 1);
    assert_eq!(valid, Some(COUNT - 1));
    assert!(probes <= 2 * usize::BITS as usize, "{probes} probes");
  }

  #[test]
  fn a_reset_during_the_final_avif_probe_preserves_terminal_stream_rules() {
    let data = include_bytes!("../../../__test__/fixtures/avif/anim8_420.avif");
    let inner = decoder(&data[..2871], AVCodecID::Av1, "image/avif");
    {
      let mut guard = inner.lock().unwrap();
      guard.all_data = false;
      guard.complete.store(false, Ordering::Release);
      assert_eq!(guard.declared_samples, None);
    }
    assert!(!begin_terminal_refresh(&inner));

    // Reset after the final probe decoded its frames but before its cache commit. The stale
    // commit must not be the only place that terminal-stream state survives.
    let hook_inner = inner.clone();
    BEFORE_STORE_FRAMES.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || reset(&hook_inner)));
    });
    let result = cache_decoded_frames(&inner, FrameCall::Probe, true, true);
    BEFORE_STORE_FRAMES.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(reason(result), "ok");
    {
      let guard = inner.lock().unwrap();
      assert!(guard.terminal_stream);
      assert_eq!(guard.cache_epoch, 1);
      assert!(guard.cached_frames.is_none());
      assert_eq!(guard.declared_samples, None);
    }

    // The collector marks the data complete after the stale probe. A later decode must rebuild
    // the two available frames with the stream size hint and retain the missing third sample.
    inner
      .lock()
      .unwrap()
      .complete
      .store(true, Ordering::Release);
    assert!(matches!(decode_cached_frame(&inner, 0, 1), Ok(Some(_))));
    {
      let guard = inner.lock().unwrap();
      assert!(!guard.closed);
      assert!(!guard.tracks.failed.load(Ordering::Acquire));
      assert_eq!(guard.declared_samples, Some(3));
      assert_eq!(guard.cached_frames.as_ref().map(Vec::len), Some(2));
    }
    assert_eq!(
      reason(decode_cached_frame(&inner, 2, 1)),
      "Failed to decode frame at index 2"
    );
  }
}
