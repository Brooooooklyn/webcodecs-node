//! The formats read and drawn frame by frame like Chrome, with FFmpeg decoding each frame: PNG and WebP

use super::decode::FrameCall;
use super::failure::{frame_failure, incomplete_data, reject_metadata};
use super::ffmpeg::decode_still;
use super::hooks::{before_layered_draw, before_layered_frame};
use super::pixels::{canvas_bytes, canvas_frame};
use super::png::read_png;
use super::state::{CachedFrame, ImageDecoderInner, LayeredDrawing};
use super::tracks::{ImageTrackData, set_tracks_ready};
use super::webp::read_webp;
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::apng::{self};
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::error::invalid_state_error;
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::webp::{self};
use napi::bindgen_prelude::*;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Whether this format is read and drawn like Chrome, frame by frame, with FFmpeg decoding each
/// frame on its own (see `layered_frames`): PNG (`apng`) and WebP (`webp`)
pub(super) fn layered_codec(codec_id: Option<AVCodecID>) -> bool {
  matches!(codec_id, Some(AVCodecID::Png | AVCodecID::Webp))
}

/// Whether a read of a PNG or a WebP draws the frames of `epoch` now, with none stored yet
/// (`LayeredState::drawing`)
pub(super) fn drawing_for(guard: &ImageDecoderInner, epoch: u64) -> bool {
  guard.cached_frames.is_none()
    && guard.cache_epoch == epoch
    && guard
      .layered
      .drawing
      .is_some_and(|(drawing, _)| drawing == epoch)
}

/// What the read of a PNG or a WebP found
pub(super) enum LayeredRead {
  /// The header has not arrived: Chrome waits
  Wait,
  /// Chrome fails the metadata (`at_end`: the data is complete, see `reject_metadata`)
  RejectMetadata { at_end: bool },
  /// Chrome fails the decoder after its header, once the data is complete: `completed` resolves,
  /// the decoder closes, and the decode() calls still pending reject with EncodingError
  FailDecoder,
  /// The header is here, nothing changed: the track and the frames stay as they are
  Keep,
  /// The track and the frames to decode
  Frames(LayeredPlan),
}

/// A frame of a `LayeredPlan`
pub(super) enum PlannedFrame {
  /// As it is
  Ready(CachedFrame),
  /// Decode this still image (a PNG, or a WebP) and draw it
  Decode(Vec<u8>),
}

/// The track, and what each frame needs, read under the decoder's lock
pub(super) struct LayeredPlan {
  pub(super) epoch: u64,
  pub(super) data_len: usize,
  pub(super) track: ImageTrackData,
  pub(super) frames: Vec<PlannedFrame>,
  pub(super) draw: LayeredDraw,
}

/// How the frames of a `LayeredPlan` are drawn
pub(super) enum LayeredDraw {
  Png(apng::PngLayout),
  /// A still WebP: its alpha flag, and whether Chrome decodes it to YUV planes
  WebpStill {
    alpha: bool,
    yuv: bool,
  },
  /// An animated WebP
  WebpAnim {
    width: u32,
    height: u32,
    frames: Vec<webp::AnimFrame>,
    alpha: Vec<bool>,
  },
}

/// The frames of a PNG or a WebP, read and drawn like Chrome (see `apng` and `webp`), and its
/// track. The header is the metadata, and Chrome decodes a frame only for a decode(). Here the
/// read first parses all the data so far (for a PNG, checking every chunk's CRC) and copies the
/// data of each whole frame not decoded yet. With all the data from the start (a buffer), it then
/// stores the track and sets `tracks.ready`, under the same lock, before any frame is drawn; so
/// much data at once sets it later than in Chrome, whose decoder stops at the header. On a
/// stream, the track is stored once the frames are drawn, with them, and the collector sets
/// `tracks.ready` after that read (`signal_tracks_ready`): a chunk with no whole frame (the header
/// alone) sets it at once, a chunk with the header and whole frames only once those are drawn. A
/// close() or a reset() stops the draw before its next frame, and its frames are dropped; after a
/// reset(), a stream's read still stores the track. Every frame is decoded once its data is
/// complete, with FFmpeg, on its own; a read of more data decodes only the frames that became
/// complete. While more data can come, a frame whose data is not complete is pending; once the
/// data is complete, it fails. A bare VP8 or VP8L bitstream (a WebP with no chunk header) has no
/// size: its frame stays pending until the end of the stream (`webp::image_complete`).
pub(super) fn layered_frames(
  inner: &Arc<Mutex<ImageDecoderInner>>,
  call: FrameCall,
  data_complete: bool,
  stream_ended: bool,
) -> Result<()> {
  // Whether the track is stored and `tracks.ready` set before the draw: a read with all the data
  // that is not the last read of a stream (see above)
  let early = data_complete && !stream_ended;
  let (read, drawing) = {
    let mut guard = inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    if guard.closed {
      return Err(invalid_state_error("ImageDecoder is closed"));
    }
    // A decode() whose read finds a read of its epoch drawing the frames (one that started after
    // the decode() looked, `decode_cached_frame`) does not read: it waits for those frames
    if let FrameCall::Decode(epoch) = call
      && drawing_for(&guard, epoch)
    {
      return Ok(());
    }
    let read = if guard.codec_id == Some(AVCodecID::Png) {
      read_png(&mut guard, data_complete, stream_ended)
    } else {
      read_webp(&mut guard, data_complete)
    };
    let drawing = match &read {
      LayeredRead::Frames(plan) => {
        // All the data from the start (a buffer; a decode() made after a reset() once a stream
        // ended): the data does not change, so no other read stores another track
        if early {
          store_track(&mut guard, plan.data_len, &plan.track);
          set_tracks_ready(&guard);
        }
        guard.layered.draws += 1;
        let id = guard.layered.draws;
        guard.layered.drawing = Some((plan.epoch, id));
        Some(LayeredDrawing { inner, id })
      }
      _ => None,
    };
    (read, drawing)
  };
  let plan = match read {
    LayeredRead::Wait => return Err(incomplete_data()),
    LayeredRead::RejectMetadata { at_end } => return Err(reject_metadata(inner, at_end)),
    LayeredRead::FailDecoder => {
      if let Ok(mut guard) = inner.lock()
        && !guard.closed
      {
        // Chrome resolves `completed` first (OnMetadata), then fails
        guard.complete.store(true, Ordering::Release);
        guard.frames_failed = true;
        guard.close();
      }
      return Err(frame_failure(0));
    }
    LayeredRead::Keep => return Ok(()),
    LayeredRead::Frames(plan) => plan,
  };
  before_layered_draw();
  // A close() or a reset() stops the draw before its next frame
  let frames = draw_frames(plan.frames, &plan.draw, || {
    inner.lock().map_or(true, |guard| {
      guard.closed || guard.cache_epoch != plan.epoch
    })
  });
  // Stored or dropped with the lock below held; `drawing` drops after it, and wakes the decode()
  // calls that wait for these frames
  let _drawing = drawing;
  let mut guard = inner
    .lock()
    .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
  if guard.closed {
    return Err(invalid_state_error("ImageDecoder is closed"));
  }
  // A stream's read: the track of the data it read, also when a reset() came and its frames are
  // dropped. The track comes from the layout, and Chrome's reset() keeps it; the collector then
  // sets `tracks.ready` as after any read.
  if !early {
    store_track(&mut guard, plan.data_len, &plan.track);
  }
  // reset() came, or a read of more data stored its frames first
  let Some(frames) = frames else {
    return Ok(());
  };
  if guard.cache_epoch != plan.epoch || plan.data_len < guard.cached_data_len {
    return Ok(());
  }
  guard.cached_frames = Some(frames);
  guard.context = None;
  guard.cached_data_len = plan.data_len;
  guard.declared_samples = None;
  Ok(())
}

/// Store the track of a PNG or a WebP read from `data_len` bytes, under the decoder's lock, unless
/// the stored one is from more data (`LayeredState::track_len`)
pub(super) fn store_track(guard: &mut ImageDecoderInner, data_len: usize, track: &ImageTrackData) {
  if data_len < guard.layered.track_len {
    return;
  }
  guard.layered.track_len = data_len;
  if let Ok(mut tracks) = guard.tracks.inner.lock()
    && let Some(stored) = tracks.tracks.get_mut(0)
  {
    *stored = track.clone();
  }
}

/// What Chrome reports for a track: animated when it has more than one frame or a repetition
/// (ImageTrack), and its repetition count
pub(super) fn layered_track(frame_count: usize, repetition: Option<f64>) -> ImageTrackData {
  ImageTrackData {
    animated: frame_count > 1 || repetition.is_some(),
    frame_count: frame_count as u32,
    repetition_count: repetition.unwrap_or(0.0),
  }
}

/// The frame cached for `i` that a read of more data keeps: a decoded frame, or a failure
pub(super) fn kept_frame(cached: Option<&Vec<CachedFrame>>, i: usize) -> Option<CachedFrame> {
  cached
    .and_then(|frames| frames.get(i))
    .filter(|frame| !matches!(frame, CachedFrame::Pending))
    .cloned()
}

/// Decode the frames a `LayeredPlan` asks for and draw them on their canvas, in order: a frame
/// drawn on another one needs that one's canvas. Before it decodes a frame it asks `stopped`
/// (a close() or a reset() came): then it stops, and returns None, dropping what it drew.
pub(super) fn draw_frames(
  planned: Vec<PlannedFrame>,
  draw: &LayeredDraw,
  stopped: impl Fn() -> bool,
) -> Option<Vec<CachedFrame>> {
  let mut frames: Vec<CachedFrame> = Vec::with_capacity(planned.len());
  let mut timestamp = 0i64;
  for (i, planned) in planned.into_iter().enumerate() {
    // Chrome gives every frame of an animation its duration, and starts it when the frames
    // before it end
    let duration = match draw {
      LayeredDraw::Png(layout) => (layout.repetition != apng::Repetition::None)
        .then(|| i64::from(layout.frames[i].duration_ms) * 1000),
      LayeredDraw::WebpStill { .. } => None,
      LayeredDraw::WebpAnim { frames, .. } => Some(i64::from(frames[i].duration_ms) * 1000),
    };
    let frame = match planned {
      PlannedFrame::Ready(frame) => frame,
      PlannedFrame::Decode(input) => {
        before_layered_frame();
        if stopped() {
          return None;
        }
        draw_frame(&frames, i, &input, draw, timestamp, duration).unwrap_or_else(|failed| failed)
      }
    };
    frames.push(frame);
    timestamp += duration.unwrap_or(0);
  }
  Some(frames)
}

/// Decode frame `i` and draw it (see `draw_frames`). Err: the failure to cache.
pub(super) fn draw_frame(
  frames: &[CachedFrame],
  i: usize,
  input: &[u8],
  draw: &LayeredDraw,
  pts: i64,
  duration: Option<i64>,
) -> std::result::Result<CachedFrame, CachedFrame> {
  let fail = || CachedFrame::Failed { required: None };
  // The canvas of the frame drawn on, read from its cached frame
  let base = |required: Option<usize>| match required {
    None => Ok(None),
    Some(r) => match &frames[r] {
      CachedFrame::Decoded { frame, .. } => Ok(Some(canvas_bytes(&frame.read()))),
      _ => Err(CachedFrame::Failed {
        required: Some(r).filter(|&r| matches!(frames[r], CachedFrame::Failed { .. })),
      }),
    },
  };
  let decoded = |codec, source| {
    decode_still(codec, input)
      .ok()
      .and_then(|frame| decoded_frame_format(frame, source).ok())
  };
  let (frame, format) = match draw {
    LayeredDraw::Png(layout) => {
      let info = &layout.frames[i];
      let base = base(info.required)?;
      let source = DecodedSource::Image {
        codec: AVCodecID::Png,
        alpha: Some(layout.header.alpha),
        yuv: None,
        pixels: layout.header.pixels,
      };
      let (sub, _) = decoded(AVCodecID::Png, source).ok_or_else(fail)?;
      let rect = info.rect;
      if (sub.width(), sub.height()) != (rect.x1 - rect.x0, rect.y1 - rect.y0) {
        return Err(fail());
      }
      let mut canvas = layout.start(i, info.required.zip(base.as_deref()));
      let pixels = sub.plane_data(0).ok_or_else(fail)?;
      layout.draw(i, &mut canvas, pixels, sub.linesize(0) as usize);
      let format = if info.has_alpha {
        VideoPixelFormat::BGRA
      } else {
        VideoPixelFormat::BGRX
      };
      let frame = canvas_frame(layout.width, layout.height, &canvas, &sub, pts).ok_or_else(fail)?;
      (frame, format)
    }
    LayeredDraw::WebpStill { alpha, yuv } => {
      let source = DecodedSource::Image {
        codec: AVCodecID::Webp,
        alpha: Some(*alpha),
        yuv: Some(*yuv),
        pixels: PixelHint::None,
      };
      let (mut frame, format) = decoded(AVCodecID::Webp, source).ok_or_else(fail)?;
      frame.set_pts(0);
      (frame, format)
    }
    LayeredDraw::WebpAnim {
      width,
      height,
      frames: anim,
      alpha,
    } => {
      let info = &anim[i];
      let base = base(info.required)?;
      // every frame's own alpha (an ALPH chunk, or VP8L's), blended by Blink
      let source = DecodedSource::Image {
        codec: AVCodecID::Webp,
        alpha: Some(true),
        yuv: Some(false),
        pixels: PixelHint::None,
      };
      let (sub, _) = decoded(AVCodecID::Webp, source).ok_or_else(fail)?;
      let rect = info.rect;
      if (sub.width(), sub.height()) != (rect.x1 - rect.x0, rect.y1 - rect.y0) {
        return Err(fail());
      }
      let mut canvas = webp::start_canvas(anim, i, *width, *height, base.as_deref());
      let pixels = sub.plane_data(0).ok_or_else(fail)?;
      webp::draw(
        anim,
        i,
        *width,
        &mut canvas,
        pixels,
        sub.linesize(0) as usize,
        base.as_deref(),
      );
      let format = if alpha[i] {
        VideoPixelFormat::BGRA
      } else {
        VideoPixelFormat::BGRX
      };
      let frame = canvas_frame(*width, *height, &canvas, &sub, pts).ok_or_else(fail)?;
      (frame, format)
    }
  };
  Ok(CachedFrame::Decoded {
    frame: frame.into_shared(),
    format,
    duration,
  })
}

#[cfg(test)]
mod tests {
  use super::super::decode::{FrameCall, cache_decoded_frames, decode_cached_frame};
  use super::super::failure::abort_if_reset;
  use super::super::hooks::{BEFORE_DECODE_READ, BEFORE_LAYERED_DRAW, BEFORE_LAYERED_FRAME};
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{
    TrackOf, close, decode_elsewhere, decoded_frames, layered_decoder, reason, reset, track_of,
  };
  use super::super::tracks::ImageTrackData;
  use crate::ffi::AVCodecID;
  use std::cell::{Cell, RefCell};
  use std::rc::Rc;
  use std::sync::atomic::Ordering;
  use std::sync::{Arc, Mutex};

  /// The read that the collector or the buffer's probe makes (`FrameCall::Probe`), with `hook` run
  /// where it is about to draw the frames (`before_layered_draw`; from a buffer, the track is
  /// stored then). Returns the error reason, and whether the hook ran.
  fn read_with_hook(
    inner: &Arc<Mutex<ImageDecoderInner>>,
    data_complete: bool,
    mut hook: impl FnMut() + 'static,
  ) -> (String, bool) {
    let ran = Rc::new(Cell::new(false));
    let hook_ran = ran.clone();
    BEFORE_LAYERED_DRAW.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        hook_ran.set(true);
        hook();
      }))
    });
    let result = cache_decoded_frames(inner, FrameCall::Probe, data_complete, false);
    BEFORE_LAYERED_DRAW.with(|slot| *slot.borrow_mut() = None);
    (reason(result), ran.get())
  }

  /// PNG and WebP files whose frames are all whole, with their codec and their track
  const LAYERED_FILES: [(&str, &[u8], AVCodecID, TrackOf); 4] = [
    (
      "apng-3f-inf.png",
      include_bytes!("../../../__test__/fixtures/png-webp/apng-3f-inf.png"),
      AVCodecID::Png,
      (true, 3, f64::INFINITY),
    ),
    (
      "four-colors.png",
      include_bytes!("../../../__test__/fixtures/wpt/four-colors.png"),
      AVCodecID::Png,
      (false, 1, 0.0),
    ),
    (
      "anim_lossy_opaque.webp",
      include_bytes!("../../../__test__/fixtures/png-webp/anim_lossy_opaque.webp"),
      AVCodecID::Webp,
      (true, 3, f64::INFINITY),
    ),
    (
      "webp-valid.webp",
      include_bytes!("../../../__test__/fixtures/png-webp/webp-valid.webp"),
      AVCodecID::Webp,
      (false, 1, 0.0),
    ),
  ];

  /// From a buffer, the read stores the track and sets tracks.ready before it draws the frames. On
  /// a stream, a chunk with the header and whole frames: the read stores the track with the
  /// frames, once they are drawn, and leaves tracks.ready to the collector, which sets it after
  /// the read (`signal_tracks_ready`)
  #[test]
  fn a_png_or_webp_track_and_tracks_ready_come_before_the_draw_from_a_buffer_and_after_it_on_a_stream()
   {
    for (name, data, codec_id, track) in LAYERED_FILES {
      // a buffer, or one chunk with every byte on a stream left open
      for open in [false, true] {
        let inner = layered_decoder(data, codec_id, open);
        let ready_notify = inner.lock().unwrap().tracks.ready_notify.clone();
        let seen = Rc::new(RefCell::new(None));
        let (hook_inner, hook_seen) = (inner.clone(), seen.clone());
        let (result, ran) = read_with_hook(&inner, !open, move || {
          let ready = hook_inner
            .lock()
            .unwrap()
            .tracks
            .ready
            .load(Ordering::Acquire);
          // set_tracks_ready leaves a permit: a waiter made now wakes at once
          let mut woken = std::pin::pin!(ready_notify.notified());
          let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
          let woken = woken.as_mut().poll(&mut cx).is_ready();
          *hook_seen.borrow_mut() = Some((
            ready,
            woken,
            track_of(&hook_inner),
            decoded_frames(&hook_inner),
          ));
        });
        let label = format!("{name} open {open}");
        assert_eq!(result, "ok", "{label}");
        assert!(ran, "{label}");
        // At the hook, no frame drawn yet. A buffer: ready, its waiters woken, the track stored.
        // A stream: not ready, the track as it was.
        let initial = ImageTrackData::initial(Some(codec_id));
        let at_hook = if open {
          (
            false,
            false,
            (
              initial.animated,
              initial.frame_count,
              initial.repetition_count,
            ),
            None,
          )
        } else {
          (true, true, track, None)
        };
        assert_eq!(seen.borrow_mut().take(), Some(at_hook), "{label}");
        // Then the frames, every one decoded, with the track
        assert_eq!(
          decoded_frames(&inner),
          Some((true, track.1 as usize)),
          "{label}"
        );
        assert_eq!(track_of(&inner), track, "{label}");
        assert_eq!(inner.lock().unwrap().layered.drawing, None, "{label}");
        // A stream's read leaves tracks.ready to the collector
        let ready = inner.lock().unwrap().tracks.ready.load(Ordering::Acquire);
        assert_eq!(ready, !open, "{label}");
      }
    }
  }

  #[test]
  fn a_png_or_webp_decode_made_while_the_frames_are_drawn_waits_for_them_and_draws_nothing() {
    for (name, data, codec_id, track) in LAYERED_FILES {
      for open in [false, true] {
        let inner = layered_decoder(data, codec_id, open);
        let notify = inner.lock().unwrap().decode_notify.clone();
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();
        let during = Rc::new(RefCell::new(String::new()));
        let (hook_inner, hook_during) = (inner.clone(), during.clone());
        let (result, ran) = read_with_hook(&inner, !open, move || {
          // a decode() of frame 0 runs now, on another thread (from a buffer, tracks.ready is
          // set; on a stream, a decode() made after a reset() finds no frames either)
          *hook_during.borrow_mut() = decode_elsewhere(&hook_inner, 0);
        });
        let label = format!("{name} open {open}");
        assert_eq!(result, "ok", "{label}");
        assert!(ran, "{label}");
        // It waited: no error, no frame of its own
        assert_eq!(*during.borrow(), "pending", "{label}");
        // The end of the draw wakes it, and it takes the frame drawn once
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(notified.as_mut().poll(&mut cx).is_ready(), "{label}");
        assert_eq!(decode_elsewhere(&inner, 0), "frame", "{label}");
        let last = track.1 as usize - 1;
        let inner2 = inner.clone();
        let last_frame =
          std::thread::spawn(move || matches!(decode_cached_frame(&inner2, last, 0), Ok(Some(_))))
            .join()
            .unwrap();
        assert!(last_frame, "{label}");
        assert_eq!(inner.lock().unwrap().layered.draws, 1, "{label}");
      }
    }
  }

  /// A decode() that found no read drawing, and whose own read then finds that one started (the
  /// collector's, on another thread, drawing under no lock), waits for that read's frames: the
  /// frames are drawn once
  #[test]
  fn a_png_or_webp_decode_whose_read_finds_a_draw_started_after_its_look_waits_for_it() {
    for (name, data, codec_id, track) in LAYERED_FILES {
      for open in [false, true] {
        let label = format!("{name} open {open}");
        let inner = layered_decoder(data, codec_id, open);
        let (at_draw, drawing) = std::sync::mpsc::channel::<()>();
        let (go, wait_go) = std::sync::mpsc::channel::<()>();
        let wait_go = Arc::new(Mutex::new(wait_go));
        let reader = Rc::new(RefCell::new(None));
        let (hook_inner, hook_reader) = (inner.clone(), reader.clone());
        BEFORE_DECODE_READ.with(|slot| {
          *slot.borrow_mut() = Some(Box::new(move || {
            // the read of the collector starts now, and stops where it draws
            let (inner, at_draw, wait_go) = (hook_inner.clone(), at_draw.clone(), wait_go.clone());
            *hook_reader.borrow_mut() = Some(std::thread::spawn(move || {
              BEFORE_LAYERED_DRAW.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                  at_draw.send(()).unwrap();
                  wait_go.lock().unwrap().recv().unwrap();
                }))
              });
              reason(cache_decoded_frames(&inner, FrameCall::Probe, !open, false))
            }));
            drawing.recv().unwrap();
          }))
        });
        let during = match decode_cached_frame(&inner, 0, 0) {
          Ok(None) => "pending".to_string(),
          Ok(Some(_)) => "frame".to_string(),
          Err(error) => error.reason,
        };
        BEFORE_DECODE_READ.with(|slot| *slot.borrow_mut() = None);
        go.send(()).unwrap();
        let reader = reader.borrow_mut().take().expect("the read started");
        assert_eq!(reader.join().unwrap(), "ok", "{label}");
        // It waited for the read's frames, and drew none of its own
        assert_eq!(during, "pending", "{label}");
        assert_eq!(inner.lock().unwrap().layered.draws, 1, "{label}");
        assert_eq!(
          decoded_frames(&inner),
          Some((true, track.1 as usize)),
          "{label}"
        );
        assert_eq!(decode_elsewhere(&inner, 0), "frame", "{label}");
        assert_eq!(inner.lock().unwrap().layered.draws, 1, "{label}");
      }
    }
  }

  #[test]
  fn a_png_or_webp_decode_made_after_a_reset_does_not_wait_for_the_draw_before_it() {
    let (_, data, codec_id, _) = LAYERED_FILES[0];
    let inner = layered_decoder(data, codec_id, true);
    let during = Rc::new(RefCell::new(String::new()));
    let (hook_inner, hook_during) = (inner.clone(), during.clone());
    let (result, ran) = read_with_hook(&inner, false, move || {
      reset(&hook_inner);
      // the decode() made after the reset() reads the data itself
      *hook_during.borrow_mut() = decode_elsewhere(&hook_inner, 1);
    });
    assert_eq!(result, "ok");
    assert!(ran);
    assert_eq!(*during.borrow(), "frame");
    // the draw of the stale read is dropped, and the track stays (reset() keeps it)
    assert_eq!(track_of(&inner), (true, 3, f64::INFINITY));
    assert_eq!(inner.lock().unwrap().layered.drawing, None);
  }

  /// The read that the collector or the buffer's probe makes (`FrameCall::Probe`), with `hook` run
  /// before each frame it decodes (`before_layered_frame`), given how many it ran before. Returns
  /// the error reason, and how many times the hook ran.
  fn read_with_frame_hook(
    inner: &Arc<Mutex<ImageDecoderInner>>,
    data_complete: bool,
    mut hook: impl FnMut(usize) + 'static,
  ) -> (String, usize) {
    let ran = Rc::new(Cell::new(0));
    let hook_ran = ran.clone();
    BEFORE_LAYERED_FRAME.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        let n = hook_ran.get();
        hook_ran.set(n + 1);
        hook(n);
      }))
    });
    let result = cache_decoded_frames(inner, FrameCall::Probe, data_complete, false);
    BEFORE_LAYERED_FRAME.with(|slot| *slot.borrow_mut() = None);
    (reason(result), ran.get())
  }

  /// On a stream, a reset() made while the read of a chunk with the header and whole frames draws
  /// them (before the first frame, or before the second one of an animation): the read stores
  /// the track it read, like Chrome, whose reset() keeps the track, drops the frames, and returns
  /// Ok, so the collector sets tracks.ready after it as after any read (`signal_tracks_ready`)
  #[test]
  fn a_reset_while_a_png_or_webp_stream_draws_keeps_the_track_it_read() {
    for (name, data, codec_id, track) in LAYERED_FILES {
      let places: &[usize] = if track.1 > 1 { &[0, 1] } else { &[0] };
      for &at in places {
        let label = format!("{name} reset before frame {at}");
        let inner = layered_decoder(data, codec_id, true);
        let hook_inner = inner.clone();
        let (result, frames) = read_with_frame_hook(&inner, false, move |n| {
          if n == at {
            reset(&hook_inner);
          }
        });
        assert_eq!(result, "ok", "{label}");
        assert_eq!(track_of(&inner), track, "{label}");
        let guard = inner.lock().unwrap();
        assert!(guard.cached_frames.is_none(), "{label}");
        assert_eq!(guard.layered.drawing, None, "{label}");
        // Left to the collector, which sets it after the read: never at the reset()
        assert!(!guard.tracks.ready.load(Ordering::Acquire), "{label}");
        // The draw stopped there: no frame was decoded after the reset()
        assert_eq!(frames, at + 1, "{label}");
      }
    }
  }

  /// A close() or a reset() made while a read draws the frames of an animation, from a buffer or
  /// on a stream, stops the draw before the next frame: nothing of it is stored, and the draw
  /// guard is cleared. A decode() of frame 0 that waited for those frames wakes, and ends as after
  /// any close() or reset(): with the closed decoder's error, or with AbortError on its turn
  /// (`abort_if_reset`); a decode() made after the reset() reads the data itself.
  #[test]
  fn a_close_or_a_reset_stops_a_png_or_webp_draw_before_its_next_frame() {
    for (name, data, codec_id, track) in LAYERED_FILES {
      if track.1 < 3 {
        continue;
      }
      for open in [false, true] {
        for close_it in [false, true] {
          let op = if close_it { "close" } else { "reset" };
          let label = format!("{name} open {open} {op} before frame 1");
          let inner = layered_decoder(data, codec_id, open);
          let notify = inner.lock().unwrap().decode_notify.clone();
          let mut notified = std::pin::pin!(notify.notified());
          notified.as_mut().enable();
          let waiting = Rc::new(RefCell::new(String::new()));
          let (hook_inner, hook_waiting) = (inner.clone(), waiting.clone());
          let (result, frames) = read_with_frame_hook(&inner, !open, move |n| match n {
            // a decode() of frame 0 made now waits for these frames
            0 => *hook_waiting.borrow_mut() = decode_elsewhere(&hook_inner, 0),
            1 if close_it => close(&hook_inner),
            1 => reset(&hook_inner),
            _ => {}
          });
          assert_eq!(*waiting.borrow(), "pending", "{label}");
          let expected = if close_it {
            "InvalidStateError: ImageDecoder is closed"
          } else {
            "ok"
          };
          assert_eq!(result, expected, "{label}");
          assert_eq!(frames, 2, "{label}");
          {
            let guard = inner.lock().unwrap();
            assert!(guard.cached_frames.is_none(), "{label}");
            assert_eq!(guard.layered.drawing, None, "{label}");
            assert_eq!(guard.layered.draws, 1, "{label}");
          }
          let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
          assert!(notified.as_mut().poll(&mut cx).is_ready(), "{label}");
          if close_it {
            assert_eq!(
              decode_elsewhere(&inner, 0),
              "InvalidStateError: ImageDecoder is closed",
              "{label}"
            );
          } else {
            assert_eq!(
              reason(abort_if_reset(&inner, 0)),
              "AbortError: Aborted by reset.",
              "{label}"
            );
            assert_eq!(track_of(&inner), track, "{label}");
            assert_eq!(decode_elsewhere(&inner, 1), "frame", "{label}");
          }
        }
      }
    }
  }
}
