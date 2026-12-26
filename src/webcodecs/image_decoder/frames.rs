//! How a decode() gets one frame of an image whose header has been read: it decodes that frame, and
//! the frames it needs that are not kept (see `FrameCache`)

use super::frame_cache::DecodedFrame;
use super::hooks::before_frame;
use super::state::ImageDecoderInner;
use crate::webcodecs::animation::{FrameLink, Rect};
use napi::bindgen_prelude::Error;
use parking_lot::{Mutex, MutexGuard};
use std::sync::Arc;

/// What a read of the data found of a track. Nothing of it is decoded, and a reset() keeps it, as
/// Chrome's reset() keeps the decoder.
pub(super) struct Image {
  /// How many bytes it was read from
  pub(super) data_len: usize,
  pub(super) frame_count: usize,
  /// None: Chrome does not decode the track
  pub(super) frames: Option<Box<dyn ImageFrames>>,
}

/// The frames of one format
pub(super) trait ImageFrames: Send + Sync {
  /// What the read of the data already says of a decode() of a frame that is not kept: often that its
  /// data has not all arrived. None: it takes a decode to tell.
  fn known(&self, _work: &Work, _index: usize) -> Option<Outcome> {
    None
  }

  /// Decode a frame that is not kept, and of which nothing is `known`
  fn decode(&self, work: &Work, index: usize) -> Outcome;
}

/// What a decode() found
pub(super) enum Outcome {
  Frame(DecodedFrame),
  /// The data of the frame has not all arrived
  Pending,
  /// It never will: the decode() fails, and the decoder stays open
  UnexpectedEnd,
  /// These frames fail in Chrome: the frame, and the ones it is drawn on down to the first that
  /// fails. Chrome's decoder fails once all its frames did.
  Failed(Vec<usize>),
  /// The frame fails in Chrome, and its decoder with it, as the decode() settles
  /// (`apply_frame_failure`)
  FrameFailed,
  /// The same, but at once (see `fail_webp_decoder`)
  DecoderFailed,
  /// It does not decode, and the decoder stays open
  Error(Error),
  /// A close() or a reset() came
  Stopped,
}

/// The work of one decode()
pub(super) struct Work<'a> {
  inner: &'a Arc<Mutex<ImageDecoderInner>>,
  /// `cache_epoch` when it started
  epoch: u64,
  data: Arc<Vec<u8>>,
  data_len: usize,
  frame_count: usize,
  complete: bool,
}

impl<'a> Work<'a> {
  pub(super) fn new(
    inner: &'a Arc<Mutex<ImageDecoderInner>>,
    guard: &ImageDecoderInner,
    image: &Image,
    complete: bool,
  ) -> Self {
    Self {
      inner,
      epoch: guard.cache_epoch,
      data: guard.data.clone(),
      data_len: image.data_len,
      frame_count: image.frame_count,
      complete,
    }
  }

  /// The bytes that the image was read from
  pub(super) fn data(&self) -> &[u8] {
    &self.data[..self.data_len]
  }

  /// Whether no more data comes
  pub(super) fn complete(&self) -> bool {
    self.complete
  }

  /// The decoder, unless a close() or a reset() came: it has dropped the frames, and what this
  /// work decodes is not kept
  pub(super) fn decoder(&self) -> Option<MutexGuard<'a, ImageDecoderInner>> {
    let guard = self.inner.lock();
    (!guard.closed && guard.cache_epoch == self.epoch).then_some(guard)
  }

  /// Keep a decoded frame. `keep`: the frame that stays, however large it is.
  fn keep(&self, index: usize, frame: &DecodedFrame, keep: Option<usize>) {
    if let Some(mut decoder) = self.decoder() {
      decoder.frames.insert(index, frame.clone(), keep);
    }
  }

  /// The frame of an image that has only one
  pub(super) fn only_frame(&self, frame: DecodedFrame) -> Outcome {
    self.keep(0, &frame, Some(0));
    Outcome::Frame(frame)
  }
}

/// When each frame starts: once the ones before it end
pub(super) fn timestamps(durations: impl Iterator<Item = i64>) -> Vec<i64> {
  let mut end = 0i64;
  durations
    .map(|duration| {
      let start = end;
      end = end.saturating_add(duration);
      start
    })
    .collect()
}

/// A frame that another one starts from
pub(super) struct Base {
  pub(super) frame: DecodedFrame,
  /// The rect that is cleared first
  pub(super) cleared: Option<Rect>,
}

/// What came of one frame of an animation whose frames are drawn on one another
pub(super) enum Drawn {
  Frame(DecodedFrame),
  /// Its data has not all arrived
  Pending,
  Failed,
}

impl From<Option<DecodedFrame>> for Drawn {
  fn from(frame: Option<DecodedFrame>) -> Self {
    frame.map_or(Self::Failed, Self::Frame)
  }
}

/// Decode frame `index` of an animation whose frames are drawn on one another. It starts from the
/// last frame before it that is kept, or that needs no other, and keeps the last frames that it
/// draws, as many as the budget has room for. The frame that the next one starts from always stays,
/// so decoding the frames in order draws each of them once. A frame that is not kept becomes the
/// next one: without a copy, a frame of a few pixels costs little on a canvas of any size.
/// `canvas_bytes`: what a frame takes.
pub(super) fn decode_drawn(
  work: &Work,
  index: usize,
  links: &[FrameLink],
  canvas_bytes: usize,
  draw: impl Fn(usize, Option<Base>) -> Drawn,
) -> Outcome {
  let next = links.get(index + 1).map_or(Some(index), |next| next.latest);
  // The frame, and the ones it needs that are not kept, the last one first
  let mut chain = vec![index];
  let mut i = index;
  let mut base = loop {
    let Some(mut decoder) = work.decoder() else {
      return Outcome::Stopped;
    };
    // It failed before, and will again
    if decoder.failed_frames.contains(&i) {
      return Outcome::Failed(chain);
    }
    let Some(required) = links[i].required else {
      break None;
    };
    // The frames after the one it needs changed nothing but what it draws over
    let latest = links[i].latest.filter(|&latest| latest > required);
    if let Some(frame) = latest.and_then(|latest| decoder.frames.get(latest)) {
      break Some(Base {
        frame,
        cleared: None,
      });
    }
    if let Some(frame) = decoder.frames.get(required) {
      break Some(Base {
        frame,
        cleared: links[required].cleared,
      });
    }
    chain.push(required);
    i = required;
  };
  while let Some(i) = chain.pop() {
    before_frame();
    let budget = match work.decoder() {
      Some(mut decoder) => {
        decoder.frames.make_room(canvas_bytes, next);
        decoder.frames.budget
      }
      None => return Outcome::Stopped,
    };
    let frame = match draw(i, base.take()) {
      Drawn::Frame(frame) => frame,
      Drawn::Pending => return Outcome::Pending,
      Drawn::Failed => {
        chain.push(i);
        return Outcome::Failed(chain);
      }
    };
    if Some(i) == next || canvas_bytes.saturating_mul(chain.len() + 1) <= budget {
      work.keep(i, &frame, next);
    }
    if chain.is_empty() {
      return Outcome::Frame(frame);
    }
    base = Some(Base {
      frame,
      cleared: links[i].cleared,
    });
  }
  Outcome::Stopped
}

/// A decoder whose frames come in order, each from the state that the ones before it left
pub(super) trait FrameReader: Send {
  /// Whether it can go on when more data has come
  fn takes_more_data(&self) -> bool;

  /// Decode the next frame, which is `index`. `wanted`: whether a picture of this size is used.
  /// None for one that decodes and is not.
  fn read(
    &mut self,
    work: &Work,
    index: usize,
    wanted: &dyn Fn(u32, u32) -> bool,
  ) -> Option<Outcome>;
}

/// A `FrameReader` as a decode() left it
pub(super) struct Session {
  reader: Box<dyn FrameReader>,
  next: usize,
  data_len: usize,
}

/// Decode frame `index` with the kept session, or with a new one from the last frame before it that
/// needs none (`starts_at`; the first one always does). Decoding the frames in order reads each of
/// them once.
pub(super) fn decode_in_order(
  work: &Work,
  index: usize,
  starts_at: impl Fn(usize) -> bool,
  open: impl FnOnce() -> Result<Box<dyn FrameReader>, Outcome>,
) -> Outcome {
  let Some((kept, budget)) = work
    .decoder()
    .map(|mut decoder| (decoder.session.take(), decoder.frames.budget))
  else {
    return Outcome::Stopped;
  };
  let data_len = work.data().len();
  let kept = kept.filter(|kept| {
    kept.next <= index && (kept.data_len == data_len || kept.reader.takes_more_data())
  });
  let next = kept.as_ref().map_or(0, |kept| kept.next);
  let start = (next + 1..=index).rev().find(|&i| starts_at(i));
  let mut session = match (kept, start) {
    (Some(kept), None) => kept,
    _ => match open() {
      Ok(reader) => Session {
        reader,
        next: start.unwrap_or(next),
        data_len,
      },
      Err(outcome) => return outcome,
    },
  };
  loop {
    before_frame();
    if work.decoder().is_none() {
      return Outcome::Stopped;
    }
    let i = session.next;
    // The frames on the way that fit the budget are kept too, for a page that goes back
    let wanted = |width: u32, height: u32| {
      let bytes = width as usize * height as usize * 4;
      i == index || bytes.saturating_mul(index - i + 1) <= budget
    };
    let outcome = session.reader.read(work, i, &wanted);
    if let Some(Outcome::Frame(frame)) = &outcome {
      work.keep(i, frame, Some(i));
    }
    match outcome {
      Some(Outcome::Frame(_)) | None if i < index => session.next = i + 1,
      Some(outcome) => {
        match outcome {
          Outcome::Frame(_) => session.next = i + 1,
          // It has read nothing of this frame
          Outcome::Pending if session.reader.takes_more_data() => {}
          _ => return outcome,
        }
        // After the last frame it only holds memory and threads
        if (session.next < work.frame_count || !work.complete())
          && let Some(mut decoder) = work.decoder()
        {
          decoder.session = Some(session);
        }
        return outcome;
      }
      None => return Outcome::Stopped,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::super::decode::decode_frame;
  use super::super::failure::abort_if_reset;
  use super::super::frame_cache::DecodedFrame;
  use super::super::pixels::canvas;
  use super::super::read::{FrameCall, read_data};
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{
    TRUNCATED_JPEG, TrackOf, close, decoder, reason, reset, track_of, unread_decoder,
    with_frame_hook,
  };
  use super::{Base, Drawn, FrameReader, Outcome, Work, decode_drawn, decode_in_order};
  use crate::codec::Frame;
  use crate::ffi::{AVCodecID, AVPixelFormat};
  use crate::webcodecs::VideoPixelFormat;
  use crate::webcodecs::animation::{Dispose, Rect, SkiaFrames};
  use parking_lot::Mutex;
  use std::cell::RefCell;
  use std::sync::Arc;
  use std::sync::atomic::{AtomicUsize, Ordering};

  type Decoder = Arc<Mutex<ImageDecoderInner>>;

  /// One file of each format, with its track
  const FILES: [(&[u8], AVCodecID, TrackOf); 8] = [
    (
      include_bytes!("../../../__test__/fixtures/animated.gif"),
      AVCodecID::Gif,
      (true, 3, f64::INFINITY),
    ),
    (
      include_bytes!("../../../__test__/fixtures/png-webp/apng-blend.png"),
      AVCodecID::Png,
      (true, 6, f64::INFINITY),
    ),
    (
      include_bytes!("../../../__test__/fixtures/png-webp/anim_lossy_opaque.webp"),
      AVCodecID::Webp,
      (true, 3, f64::INFINITY),
    ),
    (
      include_bytes!("../../../__test__/fixtures/avif/panim8_420a.avif"),
      AVCodecID::Av1,
      (true, 3, f64::INFINITY),
    ),
    (
      include_bytes!("../../../__test__/fixtures/jxl/anim-alpha.jxl"),
      AVCodecID::Jpegxl,
      (true, 6, f64::INFINITY),
    ),
    (
      include_bytes!("../../../__test__/fixtures/wpt/four-colors.png"),
      AVCodecID::Png,
      (false, 1, 0.0),
    ),
    (
      include_bytes!("../../../__test__/fixtures/png-webp/webp-valid.webp"),
      AVCodecID::Webp,
      (false, 1, 0.0),
    ),
    (
      include_bytes!("../../../__test__/fixtures/avif/a8_420.avif"),
      AVCodecID::Av1,
      (false, 1, 0.0),
    ),
  ];

  /// A decoder that has read a buffer
  fn read_decoder(data: &[u8], codec_id: AVCodecID) -> Decoder {
    let inner = unread_decoder(data, codec_id, false);
    assert_eq!(
      reason(read_data(&inner, FrameCall::Probe, true, false)),
      "ok"
    );
    inner
  }

  fn work(inner: &Decoder) -> Work<'_> {
    let guard = inner.lock();
    Work {
      inner,
      epoch: guard.cache_epoch,
      data: guard.data.clone(),
      data_len: guard.data.len(),
      frame_count: 22,
      complete: guard.complete.load(Ordering::Acquire),
    }
  }

  /// The first row of the first plane, the time and the duration of frame `i`
  fn frame_of(inner: &Decoder, i: usize) -> (Vec<u8>, i64, Option<i64>) {
    let kept = inner.lock().frames.get(i);
    let frame = kept.unwrap_or_else(|| {
      let image = inner.lock().selected_image().unwrap();
      match image.frames.as_ref().unwrap().decode(&work(inner), i) {
        Outcome::Frame(frame) => frame,
        _ => panic!("no frame {i}"),
      }
    });
    let pixels = &frame.frame;
    (
      pixels.plane_data(0).unwrap()[..pixels.width() as usize].to_vec(),
      pixels.pts(),
      frame.duration,
    )
  }

  #[test]
  fn a_read_finds_the_track_and_decodes_nothing() {
    for (data, codec_id, track) in FILES {
      // a buffer, or one chunk with every byte on a stream left open
      for open in [false, true] {
        let inner = unread_decoder(data, codec_id, open);
        let (result, decoded) =
          with_frame_hook(|| read_data(&inner, FrameCall::Probe, !open, false), |_| {});
        assert_eq!((reason(result).as_str(), decoded), ("ok", 0));
        assert_eq!(track_of(&inner), track, "{codec_id:?} open {open}");
        assert!(inner.lock().frames.indexes().is_empty());
        // and a reset() keeps it
        reset(&inner);
        assert_eq!(track_of(&inner), track, "{codec_id:?} open {open}");
        assert!(matches!(decode_frame(&inner, 0, 1), Ok(Some(_))));
      }
    }
  }

  #[test]
  fn frames_in_order_are_decoded_once_and_every_order_gives_the_same_frames() {
    for (data, codec_id, (_, count, _)) in FILES {
      let count = count as usize;
      let mut expected = Vec::new();
      // with room for every frame, and for none
      for budget in [usize::MAX, 0] {
        let inner = read_decoder(data, codec_id);
        inner.lock().frames.budget = budget;
        let in_order = || (0..count).map(|i| frame_of(&inner, i)).collect::<Vec<_>>();
        let (frames, decoded) = with_frame_hook(in_order, |_| {});
        // (a still image has a decoder of its own)
        assert!(decoded == count || count == 1, "{codec_id:?}");
        if expected.is_empty() {
          expected = frames;
          assert!((1..count).all(|i| expected[i].1 >= expected[i - 1].1));
        } else {
          assert_eq!(frames, expected, "{codec_id:?}");
          assert!(inner.lock().frames.indexes().len() <= 1);
        }
        for i in (0..count).rev().chain([0, count - 1, count / 2, 0]) {
          assert_eq!(frame_of(&inner, i), expected[i], "{codec_id:?} frame {i}");
        }
      }
    }
  }

  /// A close() or a reset() made while a decode() of the last frame decodes the ones before it
  /// stops it there, and nothing of it is kept.
  #[test]
  fn a_close_or_a_reset_stops_a_decode_before_its_next_frame() {
    let mut stopped = 0;
    for (data, codec_id, track) in FILES {
      let last = track.1 as usize - 1;
      let inner = read_decoder(data, codec_id);
      let (_, frames) = with_frame_hook(|| frame_of(&inner, last), |_| {});
      if frames < 2 {
        continue;
      }
      stopped += 1;
      for close_it in [false, true] {
        let inner = read_decoder(data, codec_id);
        let hook_inner = inner.clone();
        let (result, frames) = with_frame_hook(
          || decode_frame(&inner, last, 0),
          move |n| match n {
            1 if close_it => close(&hook_inner),
            1 => reset(&hook_inner),
            _ => {}
          },
        );
        assert_eq!(frames, 2, "{codec_id:?}");
        {
          let guard = inner.lock();
          assert!(guard.frames.indexes().is_empty() && guard.session.is_none());
        }
        if close_it {
          assert_eq!(reason(result), "InvalidStateError: ImageDecoder is closed");
        } else {
          assert!(matches!(result, Ok(None)));
          assert_eq!(
            reason(abort_if_reset(&inner, 0)),
            "AbortError: Aborted by reset."
          );
          assert_eq!(track_of(&inner), track);
          assert!(matches!(decode_frame(&inner, last, 1), Ok(Some(_))));
        }
      }
    }
    assert!(stopped >= 3, "{stopped}");
  }

  fn random(seed: &mut u32, n: u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed % n
  }

  /// A decoder whose data does not matter
  fn any_decoder(budget: usize) -> Decoder {
    let inner = decoder(TRUNCATED_JPEG, AVCodecID::Gif, "");
    inner.lock().frames.budget = budget;
    inner
  }

  fn frame_with(side: u32, pixels: &[u32]) -> DecodedFrame {
    let mut frame = Frame::new_video(side, side, AVPixelFormat::Bgra).unwrap();
    let stride = frame.linesize(0) as usize;
    let rows = frame.plane_data_mut(0).unwrap();
    for (to, from) in rows.chunks_mut(stride).zip(pixels.chunks(side as usize)) {
      for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(from) {
        *to = from.to_ne_bytes();
      }
    }
    DecodedFrame::new(frame, VideoPixelFormat::BGRA, None)
  }

  fn pixels_of(frame: &DecodedFrame) -> Vec<u32> {
    let frame = &frame.frame;
    let row = frame.width() as usize * 4;
    let rows = frame
      .plane_data(0)
      .unwrap()
      .chunks(frame.linesize(0) as usize);
    rows
      .flat_map(|from| from[..row].as_chunks::<4>().0)
      .map(|&pixel| u32::from_ne_bytes(pixel))
      .collect()
  }

  #[test]
  fn random_animations_give_the_same_frames_in_every_order_and_with_every_budget() {
    let mut seed = 0x9e37_79b9;
    for round in 0..150 {
      let side = 2 + random(&mut seed, 5);
      let count = 1 + random(&mut seed, 40) as usize;
      let mut skia = SkiaFrames::new(side, side);
      let mut parts = Vec::new();
      // the canvas, as a player that shows every frame sees it
      let mut canvas = vec![0u32; (side * side) as usize];
      let mut shown = Vec::new();
      for i in 0..count {
        let (x0, y0) = (random(&mut seed, side), random(&mut seed, side));
        let rect = Rect {
          x0,
          y0,
          x1: (x0 + 1 + random(&mut seed, side)).min(side),
          y1: (y0 + 1 + random(&mut seed, side)).min(side),
        };
        let dispose = match random(&mut seed, 6) {
          0 => Dispose::Background,
          1 => Dispose::Previous,
          _ => Dispose::Keep,
        };
        let (alpha, blend) = (random(&mut seed, 3) == 0, random(&mut seed, 4) != 0);
        skia.push(rect, dispose, alpha, blend);
        // every other pixel of a frame with alpha is transparent
        let paint = move |canvas: &mut [u32]| {
          for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
              let pixel = &mut canvas[(y * side + x) as usize];
              if !alpha || (x + y) % 2 == 0 {
                *pixel = i as u32 + 1;
              } else if !blend {
                *pixel = 0;
              }
            }
          }
        };
        let clear = move |canvas: &mut [u32]| {
          for y in rect.y0..rect.y1 {
            canvas[(y * side + rect.x0) as usize..(y * side + rect.x1) as usize].fill(0);
          }
        };
        let before = canvas.clone();
        paint(&mut canvas);
        shown.push(canvas.clone());
        match dispose {
          Dispose::Keep => {}
          Dispose::Background => clear(&mut canvas),
          Dispose::Previous => canvas = before,
        }
        parts.push(paint);
      }
      let links = skia.into_links();
      let bytes = frame_with(side, &canvas).frame.byte_size().max(4096);
      for room in [0, 1, 3, count] {
        let inner = any_decoder(room * bytes);
        let drawn = AtomicUsize::new(0);
        let get = |i: usize| {
          let kept = inner.lock().frames.get(i);
          let frame = kept.unwrap_or_else(|| {
            let draw = |i: usize, base: Option<Base>| {
              drawn.fetch_add(1, Ordering::Relaxed);
              let mut canvas = vec![0; (side * side) as usize];
              if let Some(base) = base {
                canvas = pixels_of(&base.frame);
                if let Some(rect) = base.cleared {
                  for y in rect.y0..rect.y1 {
                    canvas[(y * side + rect.x0) as usize..(y * side + rect.x1) as usize].fill(0);
                  }
                }
              }
              parts[i](&mut canvas);
              Drawn::Frame(frame_with(side, &canvas))
            };
            match decode_drawn(&work(&inner), i, &links, bytes, draw) {
              Outcome::Frame(frame) => frame,
              _ => panic!("no frame"),
            }
          });
          assert_eq!(pixels_of(&frame), shown[i], "round {round} frame {i}");
          let kept = inner.lock().frames.indexes().len();
          assert!(kept <= room.max(2), "{kept} frames kept, room for {room}");
        };
        (0..count).for_each(get);
        assert_eq!(drawn.load(Ordering::Relaxed), count, "round {round}");
        (0..count).rev().for_each(get);
        for _ in 0..count {
          get(random(&mut seed, count as u32) as usize);
        }
      }
    }
  }

  #[test]
  fn a_frame_that_is_not_kept_becomes_the_next_one() {
    const SIDE: u32 = 64;
    let mut skia = SkiaFrames::new(SIDE, SIDE);
    for _ in 0..10 {
      skia.push(Rect::new(1, 1), Dispose::Keep, true, true);
    }
    let links = skia.into_links();
    let bytes = canvas(SIDE, SIDE, None).unwrap().byte_size();
    for room in [1, 3, 10] {
      let inner = any_decoder(room * bytes);
      let buffers = RefCell::new(Vec::new());
      let draw = |_: usize, base: Option<Base>| {
        let mut frame = canvas(SIDE, SIDE, base).unwrap();
        let pixels = frame.plane_data_mut(0).unwrap();
        pixels[0] += 1;
        buffers.borrow_mut().push(pixels.as_ptr());
        Drawn::Frame(DecodedFrame::new(frame, VideoPixelFormat::BGRA, None))
      };
      let Outcome::Frame(frame) = decode_drawn(&work(&inner), 9, &links, bytes, draw) else {
        panic!("no frame");
      };
      assert_eq!(frame.frame.plane_data(0).unwrap()[0], 10);
      let mut buffers = buffers.into_inner();
      buffers.dedup();
      assert_eq!(buffers.len(), room);
      let kept = inner.lock().frames.indexes();
      assert!(kept.into_iter().eq(10 - room..10));
    }
  }

  #[test]
  fn a_frame_that_failed_is_not_decoded_again() {
    let rect = Rect::new(2, 2);
    let mut skia = SkiaFrames::new(4, 4);
    for _ in 0..6 {
      skia.push(rect, Dispose::Keep, true, true);
    }
    let links = skia.into_links();
    let inner = any_decoder(usize::MAX);
    let drawn = RefCell::new(Vec::new());
    let decode = |i: usize| {
      let draw = |i: usize, _: Option<Base>| {
        drawn.borrow_mut().push(i);
        match i {
          3 => Drawn::Failed,
          _ => Drawn::Frame(frame_with(4, &[0; 16])),
        }
      };
      match decode_drawn(&work(&inner), i, &links, 64, draw) {
        Outcome::Failed(mut failed) => {
          inner.lock().failed_frames.extend(&failed);
          failed.sort();
          failed
        }
        _ => Vec::new(),
      }
    };
    assert_eq!(decode(4), [3, 4]);
    assert_eq!(decode(5), [4, 5]);
    assert_eq!(decode(3), [3]);
    assert!(decode(2).is_empty());
    // frame 2 was kept, and drawn on for frame 3
    assert_eq!(*drawn.borrow(), [0, 1, 2, 3, 2]);
  }

  /// A reader that logs the frames it reads. The data of frame `short` has not all arrived.
  struct LogReader {
    log: Arc<Mutex<Vec<String>>>,
    takes_more_data: bool,
    short: usize,
  }

  impl FrameReader for LogReader {
    fn takes_more_data(&self) -> bool {
      self.takes_more_data
    }

    fn read(
      &mut self,
      _: &Work,
      index: usize,
      wanted: &dyn Fn(u32, u32) -> bool,
    ) -> Option<Outcome> {
      if index == self.short {
        return Some(Outcome::Pending);
      }
      let wanted = wanted(16, 256);
      let mark = if wanted { "" } else { "-" };
      self.log.lock().push(format!("{index}{mark}"));
      wanted.then(|| Outcome::Frame(frame_with(16, &[0; 256])))
    }
  }

  #[test]
  fn a_reader_goes_on_where_it_was_and_starts_at_the_nearest_key_frame() {
    // room for three frames of 16x256 pixels
    let budget = 3 * 16 * 256 * 4;
    let inner = any_decoder(budget);
    let log = Arc::new(Mutex::new(Vec::new()));
    let decode = |i: usize, takes_more_data: bool, short: usize| {
      let open = || {
        log.lock().push("open".to_string());
        Ok(Box::new(LogReader {
          log: log.clone(),
          takes_more_data,
          short,
        }) as Box<dyn FrameReader>)
      };
      let outcome = decode_in_order(&work(&inner), i, |i| i % 10 == 0, open);
      let log = std::mem::take(&mut *log.lock()).join(" ");
      let end = match outcome {
        Outcome::Frame(_) => "",
        Outcome::Pending => " pending",
        _ => " other",
      };
      format!("{log}{end}")
    };
    assert_eq!(decode(0, true, 99), "open 0");
    assert_eq!(decode(1, true, 99), "1");
    // the frames on the way are used when they fit the budget
    assert_eq!(decode(6, true, 99), "2- 3- 4 5 6");
    // over a key frame, and right to one
    assert_eq!(decode(12, true, 99), "open 10 11 12");
    assert_eq!(decode(20, true, 99), "open 20");
    // the last one ends the reader
    let has_session = || inner.lock().session.is_some();
    assert!(has_session());
    assert_eq!(decode(21, true, 99), "21");
    assert!(!has_session());
    // back
    assert_eq!(decode(9, true, 99), "open 0- 1- 2- 3- 4- 5- 6- 7 8 9");
    assert_eq!(decode(10, true, 99), "10");
    // more data
    let more = || Arc::make_mut(&mut inner.lock().data).push(0);
    more();
    assert_eq!(decode(11, true, 99), "11");
    assert_eq!(decode(3, false, 99), "open 0- 1 2 3");
    more();
    assert_eq!(decode(4, false, 99), "open 0- 1- 2 3 4");
    // a reader that waits for a frame, and one that has to start again
    let restart = || {
      reset(&inner);
      inner.lock().frames.budget = budget;
    };
    restart();
    assert_eq!(decode(3, true, 2), "open 0- 1 pending");
    assert_eq!(decode(3, true, 2), " pending");
    restart();
    assert_eq!(decode(3, false, 2), "open 0- 1 pending");
    assert_eq!(decode(3, false, 2), "open 0- 1 pending");
  }
}
