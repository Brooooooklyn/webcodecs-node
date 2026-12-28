//! How many pictures are read and decoded at the same time

use super::state::{ImageDecoderInner, wait_until};
use crate::webcodecs::error::failed;
use futures::future::{Either, select};
use napi::bindgen_prelude::*;
use napi::tokio::sync::{Semaphore, SemaphorePermit};
use napi::tokio::task::spawn_blocking;
use parking_lot::Mutex;
use std::num::NonZero;
use std::pin::pin;
use std::sync::{Arc, LazyLock};
use std::thread::available_parallelism;

/// Who decodes a frame. As many as the process has cores: more would not be faster, but each one has
/// its decoder and its pixels in memory. What needs no decode must not wait here, because a frame can
/// take seconds.
pub(super) static FRAMES: LazyLock<Semaphore> = LazyLock::new(cores);
/// Who reads data: a PNG or a WebP on a stream after every chunk
static READS: LazyLock<Semaphore> = LazyLock::new(cores);

/// At least two, so that a picture that takes long does not stop all the others
fn cores() -> Semaphore {
  let cores = available_parallelism().map_or(1, NonZero::get);
  Semaphore::new(cores.max(2))
}

/// The right to work, for one read or one frame. It must not wait for JS or for more data: the other
/// decoders wait for it.
pub(super) struct Core(Option<SemaphorePermit<'static>>);

impl Core {
  /// To decode for a decode() made when `cache_epoch` was `epoch`. A reset() or a close() ends the
  /// wait: then the work ends at once, and needs no core.
  pub(super) async fn for_frame(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> Self {
    Self::wait(&FRAMES, inner, |inner| {
      inner.closed || inner.cache_epoch != epoch
    })
    .await
  }

  /// For a read of the data. The close of the decoder ends the wait.
  pub(super) async fn for_read(inner: &Arc<Mutex<ImageDecoderInner>>) -> Self {
    let decodes = inner.lock().probe_decodes();
    let cores = if decodes { &FRAMES } else { &READS };
    Self::wait(cores, inner, |inner| inner.closed).await
  }

  async fn wait(
    cores: &'static Semaphore,
    inner: &Arc<Mutex<ImageDecoderInner>>,
    is_over: impl Fn(&ImageDecoderInner) -> bool,
  ) -> Self {
    let over = pin!(wait_until(inner, is_over));
    match select(over, pin!(cores.acquire())).await {
      Either::Left(_) => Self(None),
      Either::Right((core, _)) => Self(core.ok()),
    }
  }

  /// Runs `work` on another thread. Its panic is an error.
  pub(super) async fn run<T: Send + 'static>(
    self,
    work: impl FnOnce() -> T + Send + 'static,
  ) -> Result<T> {
    let Self(core) = self;
    // The thread keeps it: it works on also when nobody waits for the result any more
    let work = move || {
      let result = work();
      drop(core);
      result
    };
    spawn_blocking(work)
      .await
      .map_err(|error| failed(format!("The decoder panicked: {error}")))
  }
}

#[cfg(test)]
mod tests {
  use super::super::decode::{DecodeWork, decode_frame};
  use super::super::read::read;
  use super::super::testing::{
    JPEG_420, all_frames, close, decoder, jpeg_decoder, poll, poll_until, reason, reset,
    unread_decoder,
  };
  use super::Core;
  use crate::ffi::AVCodecID;
  use napi::tokio::runtime::Builder;
  use std::pin::pin;
  use std::task::Poll;

  const PNG: &[u8] = include_bytes!("../../../__test__/fixtures/test.png");

  #[test]
  fn a_decode_waits_for_a_core_but_not_after_a_reset_or_a_close() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let all = runtime.block_on(all_frames());
    let decoders = [(); 3].map(|()| jpeg_decoder(JPEG_420));
    let mut works = decoders
      .each_ref()
      .map(|inner| Box::pin(DecodeWork::first(inner).run()));
    for work in &mut works {
      assert!(poll(&mut work.as_mut()).is_pending());
    }
    let [waits, is_reset, is_closed] = &decoders;
    reset(is_reset);
    close(is_closed);
    let [mut waiting, mut aborted, closed] = works;
    // Its work is over at once
    let Poll::Ready(result) = poll(&mut aborted.as_mut()) else {
      panic!("still waits")
    };
    assert_eq!(reason(result), "AbortError: Aborted by reset.");
    let result = runtime.block_on(closed);
    assert_eq!(reason(result), "InvalidStateError: ImageDecoder is closed");
    assert!(poll(&mut waiting.as_mut()).is_pending());
    assert!(waits.lock().frames.get(0).is_none());

    drop(all);
    assert_eq!(reason(runtime.block_on(waiting)), "ok");
  }

  #[test]
  fn what_decodes_nothing_does_not_wait_for_a_core() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let _context = runtime.enter();
    let all = runtime.block_on(all_frames());
    let read_all = |inner, complete| {
      let mut work = pin!(read(inner, complete, false));
      let Poll::Ready(result) = poll_until(&mut work, Poll::is_ready) else {
        unreachable!()
      };
      reason(result)
    };
    let png = decoder(PNG, AVCodecID::Png, "image/png");
    let jpeg = jpeg_decoder(JPEG_420);
    for inner in [&png, &jpeg] {
      assert_eq!(read_all(inner, true), "ok");
      let decode = |frame_index| {
        let first = DecodeWork::first(inner);
        let mut work = pin!(
          DecodeWork {
            frame_index,
            ..first
          }
          .run()
        );
        match poll(&mut work) {
          Poll::Ready(result) => reason(result),
          Poll::Pending => "pending".to_string(),
        }
      };
      let error = "RangeError: Frame index 1 out of bounds (image has 1 frames)";
      assert_eq!(decode(1), error);
      assert_eq!(decode(0), "pending");
      // This takes no core
      assert_eq!(reason(decode_frame(inner, 0, 0)), "ok");
      assert_eq!(decode(0), "ok");
    }

    // A frame that has not all arrived: the call waits for more of the stream, not for a core
    let cut = unread_decoder(&PNG[..PNG.len() - 20], AVCodecID::Png, true);
    assert_eq!(read_all(&cut, false), "ok");
    cut.lock().ready = true;
    assert!(poll(&mut pin!(DecodeWork::first(&cut).run())).is_pending());
    assert_eq!(cut.lock().waiting, 1);

    // A read decodes a JPEG once part of it was decoded to RGB, unless there is its frame
    jpeg.lock().rgb_decode = true;
    assert_eq!(read_all(&jpeg, true), "ok");
    reset(&jpeg);
    let mut waits = pin!(read(&jpeg, true, false));
    assert!(poll(&mut waits).is_pending());
    drop(all);
    assert_eq!(reason(runtime.block_on(waits)), "ok");
    assert!(jpeg.lock().frames.get(0).is_some());
  }

  #[test]
  fn a_panic_gives_the_core_back() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let inner = jpeg_decoder(JPEG_420);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    for _ in 0..2 * cores + 2 {
      let result = runtime.block_on(async {
        let core = Core::for_read(&inner).await;
        core.run(|| panic!("in the work")).await
      });
      assert!(reason::<()>(result).contains("panicked"));
    }
  }
}
