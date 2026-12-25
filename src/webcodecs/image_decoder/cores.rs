//! How many pictures are read and decoded at the same time

use super::state::{ImageDecoderInner, wait_until};
use crate::ffi::AVCodecID;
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
/// its decoder and its pixels in memory.
static FRAMES: LazyLock<Semaphore> = LazyLock::new(cores);
/// Who reads data. They do not wait for the frames, which take much longer: a PNG or a WebP on a
/// stream is read after every chunk.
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
  /// For the frame of a decode() made when `cache_epoch` was `epoch`. A reset() or a close() ends
  /// the wait: then the work ends at once, and needs no core.
  pub(super) async fn for_frame(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> Self {
    Self::wait(&FRAMES, inner, |inner| {
      inner.closed || inner.cache_epoch != epoch
    })
    .await
  }

  /// For a read of the data. The close of the decoder ends the wait.
  pub(super) async fn for_read(inner: &Arc<Mutex<ImageDecoderInner>>) -> Self {
    // Reads can decode a JPEG (`read_jpeg`).
    let jpeg = inner.lock().codec_id == Some(AVCodecID::Mjpeg);
    let cores = if jpeg { &FRAMES } else { &READS };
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
  use super::super::decode::DecodeWork;
  use super::super::read::{FrameCall, read};
  use super::super::testing::{JPEG_420, close, decoder, jpeg_decoder, poll, reason, reset};
  use super::{Core, FRAMES};
  use crate::ffi::AVCodecID;
  use napi::tokio::runtime::Builder;
  use std::pin::pin;
  use std::task::Poll;

  #[test]
  fn a_decode_waits_for_a_core_but_not_after_a_reset_or_a_close() {
    let runtime = Builder::new_current_thread().build().unwrap();
    // The other tests wait meanwhile
    let all = {
      let count = std::thread::available_parallelism().map_or(1, |n| n.get());
      runtime.block_on(FRAMES.acquire_many(count.max(2) as u32))
    };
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

    // Reads go on, but not those of a JPEG, which can decode it
    let bytes = include_bytes!("../../../__test__/fixtures/test.png");
    let png = decoder(bytes, AVCodecID::Png, "image/png");
    let done = runtime.block_on(read(&png, FrameCall::Probe, true, false));
    assert_eq!(reason(done), "ok");
    let mut jpeg = pin!(read(waits, FrameCall::Probe, true, false));
    assert!(poll(&mut jpeg).is_pending());

    drop(all);
    assert_eq!(reason(runtime.block_on(jpeg)), "ok");
    assert_eq!(reason(runtime.block_on(waiting)), "ok");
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
