//! Tells V8 how much native memory its objects keep.
//!
//! To the garbage collector a VideoFrame is a few words, however many megabytes of pixels it holds.
//! Without a hint it sees no reason to collect the ones that nobody closed, and chunks have no
//! close() at all. So the bytes count from the moment JS gets the object until close(), or until the
//! object is collected.
//!
//! V8 answers with a full collection each time the sum has grown by 64 MB from its lowest value since
//! the last one. That is right for garbage, but not for a program that opens and closes the same few
//! frames over and over: 8 pictures in 4K are 100 MB. So V8 learns of objects that can be closed only
//! when there are more of them than such a program needs. Codecs have a limit of their own, or the few
//! that work all the time would leave nothing of it for their frames. And as a single one can keep more
//! than 64 MB, V8 learns of a quarter of what they keep: a server above the limit that opens and closes
//! them would have a full collection for each.

use std::cell::Cell;
use std::sync::OnceLock;

use napi::bindgen_prelude::*;
use napi::sys;

/// The objects that keep native memory, by what a program normally has of them
#[derive(Clone, Copy)]
pub(crate) enum Keeper {
  /// Has no close()
  Chunk,
  /// Can be closed: frames, AudioData, demuxers and image decoders
  Open,
  /// A configured codec
  Codec,
}

impl Keeper {
  /// What V8 learns when the objects of this kind keep so many bytes
  fn known_bytes(self, kept: i64) -> i64 {
    match self {
      Self::Chunk => kept,
      // 10 pictures in 4K with 10 bits
      Self::Open => (kept - (256 << 20)).max(0),
      // 8 encoders in 1080p, or a few in 4K
      Self::Codec => (kept - (1 << 30)).max(0) / 4,
    }
  }
}

thread_local! {
  /// In all objects of each `Keeper`. V8 has one heap per thread, whatever envs are on it.
  static KEPT_BYTES: [Cell<i64>; 3] = const { [const { Cell::new(0) }; 3] };
}

/// The native memory of one JS object, or of several clones that share it (then in an `Arc`).
///
/// It is made on any thread, together with the object. The JS thread reports it, and from then on
/// only that thread has the object, so that it is also dropped there: in a method, or in the
/// finalizer of the object, which Node.js also runs when the env ends.
#[derive(Default)]
pub(crate) struct ExternalMemory(OnceLock<Reported>);

struct Reported {
  /// A pointer as a number, because the objects are sent between threads until they are reported
  env: usize,
  bytes: i64,
  keeper: Keeper,
  /// [`adjust`] of the copy of this package that counted the bytes. A second one in the process has
  /// counters of its own, and may be the last to drop a frame that it got from the first.
  adjust: fn(sys::napi_env, i64, Keeper),
}

impl ExternalMemory {
  /// JS got an object that keeps this memory until it is collected. JS thread
  pub(crate) fn report(&self, env: sys::napi_env, bytes: usize) {
    self.add(env, bytes, Keeper::Chunk);
  }

  /// JS got an object that keeps this memory until its close(). JS thread
  pub(crate) fn report_open(&self, env: sys::napi_env, bytes: usize) {
    self.add(env, bytes, Keeper::Open);
  }

  /// The object keeps so many bytes now. JS thread
  pub(crate) fn update(&mut self, env: sys::napi_env, keeper: Keeper, bytes: usize) {
    let before = self.0.take();
    let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
    let reported = Reported {
      env: env as usize,
      bytes,
      keeper,
      adjust: before.as_ref().map_or(adjust, |before| before.adjust),
    };
    let change = bytes - before.map_or(0, |before| before.bytes);
    if change != 0 {
      (reported.adjust)(env, change, keeper);
    }
    let _ = self.0.set(reported);
  }

  /// Only the first call for an object and its clones counts.
  fn add(&self, env: sys::napi_env, bytes: usize, keeper: Keeper) {
    let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
    let reported = Reported {
      env: env as usize,
      bytes,
      keeper,
      adjust,
    };
    if self.0.set(reported).is_ok() {
      adjust(env, bytes, keeper);
    }
  }
}

impl Drop for ExternalMemory {
  fn drop(&mut self) {
    if let Some(reported) = self.0.take() {
      (reported.adjust)(reported.env as _, -reported.bytes, reported.keeper);
    }
  }
}

fn adjust(env: sys::napi_env, bytes: i64, keeper: Keeper) {
  let change = KEPT_BYTES.with(|kept| {
    let kept = &kept[keeper as usize];
    let before = keeper.known_bytes(kept.get());
    kept.set(kept.get().saturating_add(bytes));
    keeper.known_bytes(kept.get()) - before
  });
  if change != 0 {
    tell_v8(env, change);
  }
}

/// Node-API allows this in finalizers. It can start a garbage collection, but runs no JS: other
/// finalizers wait for a task of their own.
#[cfg(not(test))]
fn tell_v8(env: sys::napi_env, change: i64) {
  let mut total = 0;
  // It only fails without an env.
  unsafe { sys::napi_adjust_external_memory(env, change, &mut total) };
}

#[cfg(test)]
use tests::tell_v8;

/// An object whose native memory V8 should know
pub(crate) trait KeepsMemory {
  fn report_memory(&self, env: sys::napi_env);
}

/// Hands an object from native code to JS and reports its memory. Every value of these classes that
/// napi-rs converts has to come in one.
pub(crate) struct Reporting<T>(pub(crate) T);

impl<T: KeepsMemory + ToNapiValue> ToNapiValue for Reporting<T> {
  unsafe fn to_napi_value(env: sys::napi_env, Self(object): Self) -> Result<sys::napi_value> {
    object.report_memory(env);
    unsafe { T::to_napi_value(env, object) }
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use super::*;
  use crate::codec::{EncodedData, Frame};
  use crate::ffi::{AVPixelFormat, AVSampleFormat};
  use crate::webcodecs::{
    AudioData, EncodedVideoChunk, EncodedVideoChunkInner, EncodedVideoChunkType, VideoFrame,
    VideoPixelFormat,
  };

  thread_local! {
    static KNOWN: Cell<i64> = const { Cell::new(0) };
    static CALLS: Cell<u32> = const { Cell::new(0) };
  }

  pub(super) fn tell_v8(_env: sys::napi_env, change: i64) {
    KNOWN.set(KNOWN.get() + change);
    CALLS.set(CALLS.get() + 1);
  }

  const NO_ENV: sys::napi_env = std::ptr::null_mut();

  fn kept(keeper: Keeper) -> i64 {
    KEPT_BYTES.with(|kept| kept[keeper as usize].get())
  }

  fn open_bytes() -> i64 {
    kept(Keeper::Open)
  }

  /// Of a frame below
  const FRAME_BYTES: i64 = 8192 * 4096 * 4;

  fn frame() -> VideoFrame {
    let frame = Frame::new_video(8192, 4096, AVPixelFormat::Rgba).unwrap();
    VideoFrame::from_shared(
      Arc::new(frame),
      VideoPixelFormat::RGBA,
      0,
      None,
      Default::default(),
      Default::default(),
    )
  }

  #[test]
  fn a_chunk_counts_until_it_is_collected() {
    let chunk = EncodedVideoChunk::from(EncodedVideoChunkInner {
      data: EncodedData::Bytes(vec![0; 1000]),
      chunk_type: EncodedVideoChunkType::Key,
      timestamp_us: 0,
      duration_us: None,
      dts_us: None,
    });
    assert_eq!(KNOWN.get(), 0);
    chunk.report_memory(NO_ENV);
    chunk.report_memory(NO_ENV);
    assert_eq!(KNOWN.get(), 1000);
    // Its data is still in use by a decoder.
    let _decoding = chunk.inner.clone();
    drop(chunk);
    assert_eq!(KNOWN.get(), 0);
  }

  #[test]
  fn frames_count_from_a_limit_on_and_clones_only_once() {
    let env = Env::from_raw(NO_ENV);
    let calls = CALLS.get();
    // 128 MiB each
    let frames = [frame(), frame(), frame()];
    let known = frames.each_ref().map(|frame| {
      frame.report_memory(NO_ENV);
      KNOWN.get()
    });
    assert_eq!(known, [0, 0, FRAME_BYTES]);
    let clones = frames.each_ref().map(|frame| {
      let clone = frame.clone_frame(env).unwrap();
      clone.report_memory(NO_ENV);
      clone
    });
    let known = frames.each_ref().map(|frame| {
      frame.close(env).unwrap();
      frame.close(env).unwrap();
      KNOWN.get()
    });
    assert_eq!(known, [FRAME_BYTES; 3]);
    let [first, others @ ..] = clones;
    first.close(env).unwrap();
    assert_eq!(KNOWN.get(), 0);
    assert_eq!(open_bytes(), 2 * FRAME_BYTES);
    drop(others);
    drop(frames);
    assert_eq!((KNOWN.get(), open_bytes()), (0, 0));
    assert_eq!(CALLS.get() - calls, 2);
  }

  #[test]
  fn clones_of_an_audio_data_count_once() {
    let env = Env::from_raw(NO_ENV);
    let samples = Frame::new_audio(1000, 2, 48_000, AVSampleFormat::Flt).unwrap();
    let data = AudioData::from_internal(samples, 0);
    data.report_memory(NO_ENV);
    let bytes = open_bytes();
    assert!(bytes >= 8000);
    let clone = data.clone_audio_data(env).unwrap();
    clone.report_memory(NO_ENV);
    data.close();
    drop(data);
    assert_eq!(open_bytes(), bytes);
    clone.close();
    assert_eq!(open_bytes(), 0);
  }

  #[test]
  fn an_object_can_keep_more_and_less() {
    let mut memory = ExternalMemory::default();
    for bytes in [1000, 0, 5000, 5000, 20] {
      memory.update(NO_ENV, Keeper::Open, bytes);
      assert_eq!(open_bytes(), bytes as i64);
    }
    drop(memory);
    assert_eq!(open_bytes(), 0);
  }

  #[test]
  fn codecs_and_frames_have_limits_of_their_own() {
    let known = KNOWN.get();
    let mut codecs = [(); 3].map(|()| ExternalMemory::default());
    let told = codecs.each_mut().map(|codec| {
      codec.update(NO_ENV, Keeper::Codec, 500 << 20);
      (KNOWN.get() - known) >> 20
    });
    assert_eq!(told, [0, 0, (1500 - 1024) / 4]);
    let frame = ExternalMemory::default();
    frame.report_open(NO_ENV, 200 << 20);
    assert_eq!((KNOWN.get() - known) >> 20, (1500 - 1024) / 4);
    // One more in 1080p, of the largest kind, is less than what V8 collects for.
    let before = KNOWN.get();
    let mut another = ExternalMemory::default();
    another.update(NO_ENV, Keeper::Codec, 210 << 20);
    assert!((1..64 << 20).contains(&(KNOWN.get() - before)));
    drop(another);
    assert_eq!(KNOWN.get(), before);
    codecs[0].update(NO_ENV, Keeper::Codec, 0);
    assert_eq!(KNOWN.get(), known);
    drop(codecs);
    assert_eq!((KNOWN.get(), kept(Keeper::Codec)), (known, 0));
  }

  #[test]
  fn the_copy_of_the_package_that_counted_the_bytes_gives_them_back() {
    thread_local! {
      static OTHERS: Cell<i64> = const { Cell::new(1000) };
    }
    let mut memory = ExternalMemory(OnceLock::from(Reported {
      env: 0,
      bytes: 1000,
      keeper: Keeper::Open,
      adjust: |_, bytes, _| OTHERS.set(OTHERS.get() + bytes),
    }));
    let open = open_bytes();
    memory.update(NO_ENV, Keeper::Open, 3000);
    assert_eq!(OTHERS.get(), 3000);
    drop(memory);
    assert_eq!((OTHERS.get(), open_bytes()), (0, open));
  }

  #[test]
  fn an_object_that_js_never_got_does_not_count() {
    std::thread::spawn(|| {
      drop(frame());
      assert_eq!((open_bytes(), CALLS.get()), (0, 0));
    })
    .join()
    .unwrap();
  }
}
