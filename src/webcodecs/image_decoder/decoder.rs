//! The ImageDecoder class

use super::decode::{DecodeTurn, DecodeWork};
use super::failure::{apply_frame_failure, close_if_metadata_failed};
use super::init::{ImageDecodeOptions, ImageDecodeResult, ImageDecoderInit, parse_mime_type};
use super::jpeg_tries::{JpegPost, queue_jpeg_post};
use super::js_thread::{JsThread, spawn_work};
use super::promises::{
  ABORTED_BY_CLOSE, Promised, abort_value, clear_pending_exception, create_call_promise,
  create_promise, decode_rejection, give_up_promises, has_call, has_calls, push_call, reject_calls,
  rejection_value, settle_call, settle_listed_call, settle_promise,
};
use super::read::{FrameCall, read_data};
use super::state::{Closed, ImageDecoderInner, close_decoder, signal_tracks_ready, update_loop};
use super::stream::{StreamEnd, collect, end_with_frame_failure};
use super::stream_reader::{ReaderRefs, StreamReader, cancel_stream, release_refs, take_error};
use super::tracks::{define, new_list, update_list};
use crate::ffi::AVCodecID;
use crate::webcodecs::buffer_source::{self, Uint8ArrayCopy};
use crate::webcodecs::error::{construct, failed, invalid_state_error, throw_type_error};
use crate::webcodecs::external_memory::{ExternalMemory, KeepsMemory};
use crate::webcodecs::webidl::{FromDictionary, check_new, promise, string};
use napi::bindgen_prelude::*;
use napi::tokio::task::spawn_blocking;
use napi_derive::napi;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

/// Decodes JPEG, PNG, WebP, GIF, BMP, AVIF and JPEG XL images, also animated ones, to VideoFrames.
///
/// ```javascript
/// const decoder = new ImageDecoder({ data: imageBytes, type: 'image/png' })
/// const { image } = await decoder.decode()
/// ```
#[napi]
pub struct ImageDecoder {
  pub(super) inner: Arc<Mutex<ImageDecoderInner>>,
  /// Where its promises wait (`DECODE_CALLS`, `PROMISES`)
  pub(super) id: u64,
  /// The reader of its ReadableStream
  stream: Option<Weak<Mutex<ReaderRefs>>>,
  _memory: Arc<Mutex<ExternalMemory>>,
}

impl Drop for ImageDecoder {
  /// In the garbage collector. The state can live on: a stream that never ends holds it. But no
  /// decode() can come any more that wants a frame.
  fn drop(&mut self) {
    let mut inner = self.inner.lock();
    if inner.calls == 0 {
      inner.frames = Default::default();
      inner.session = None;
    }
  }
}

/// Its properties with what it has once, which JS gets from its getters
const COMPLETED: &str = "[[completed]]";
const TRACKS: &str = "[[tracks]]";

/// `completed`, and the list of the tracks with `ready`
fn define_promises(env: &Env, this: &This, inner: &Arc<Mutex<ImageDecoderInner>>) -> Result<()> {
  let (id, tracks) = {
    let guard = inner.lock();
    (guard.id, guard.tracks.clone())
  };
  let define_both = || {
    let completed = create_promise(env, id, Promised::Completed)?;
    let ready = create_promise(env, id, Promised::Ready)?;
    let list = new_list(env, &tracks, ready)?;
    let hidden = PropertyAttributes::Default;
    define(env, &this.object, COMPLETED, completed, hidden)?;
    define(env, &this.object, TRACKS, list.raw(), hidden)
  };
  define_both().inspect_err(|_| give_up_promises(env, id))
}

/// The error of a stream that failed, with what it failed with as its cause
fn stream_error(
  env: &Env,
  error: Error,
  cause: Option<napi::sys::napi_value>,
) -> napi::sys::napi_value {
  let value = rejection_value(env, error);
  if let Some(cause) = cause {
    let attributes = PropertyAttributes::Writable | PropertyAttributes::Configurable;
    let error = Object::from_raw(env.raw(), value);
    if define(env, &error, "cause", cause, attributes).is_err() {
      clear_pending_exception(env);
    }
  }
  value
}

/// The `id` of the next ImageDecoder
pub(super) static NEXT_DECODER_ID: AtomicU64 = AtomicU64::new(0);

#[napi]
impl ImageDecoder {
  /// `data` is a BufferSource, which is copied, or a ReadableStream of Uint8Arrays, which is read
  /// at once and kept without a limit. A stream that gives no more data does not keep the process
  /// alive.
  #[napi(catch_unwind, constructor)]
  pub fn new<'env>(env: &'env Env, this: This, init: ImageDecoderInit<'env>) -> Result<Self> {
    check_new::<Self>(env, &this)?;
    construct(env, || Self::make(env, this, init))
  }

  fn make<'env>(env: &'env Env, this: This, init: ImageDecoderInit<'env>) -> Result<Self> {
    let id = NEXT_DECODER_ID.fetch_add(1, Ordering::Relaxed);
    let codec_id = parse_mime_type(&init.mime_type).ok();

    let memory = Arc::<Mutex<ExternalMemory>>::default();
    let inner = Arc::new(Mutex::new(ImageDecoderInner {
      id,
      memory: Arc::downgrade(&memory),
      js: Some(JsThread::new(env)?),
      mime_type: init.mime_type.clone(),
      codec_id,
      color_space_conversion: init.color_space_conversion,
      desired_width: init.desired_width,
      desired_height: init.desired_height,
      prefer_animation: init.prefer_animation,
      ..Default::default()
    }));
    inner.lock().this = Arc::downgrade(&inner);
    let mut stream_refs = None;

    if let Some(raw) = unsafe { buffer_source::inspect(env.raw(), init.data.raw())? } {
      // BufferSource: copy the bytes now. Every init getter has already run;
      // keeping a pointer into the caller's buffer would let JS detach, shrink
      // or rewrite it while decode work reads it on another thread.
      let bytes = raw.to_vec()?;
      // Like Chrome, empty (or detached) data is a TypeError, except for an
      // unsupported type: decode() rejects with NotSupportedError instead.
      if codec_id.is_some() && bytes.is_empty() {
        return throw_type_error(env, "No image data provided");
      }
      if let Some(transfer) = init.transfer {
        transfer.detach(env)?;
      }
      {
        let mut inner = inner.lock();
        inner.data = Arc::new(bytes);
        inner.all_data = true;
        inner.complete.store(true, Ordering::Release);
      }
      define_promises(env, &this, &inner)?;
      settle_promise(env, id, Promised::Completed, Ok(()));

      // Like Chrome, a rejected metadata closes the decoder in a JS task of its own, so a decode()
      // made before that task is still pending.
      inner.lock().probing = true;
      let read_inner = inner.clone();
      let ready_inner = inner.clone();
      spawn_work(
        &inner,
        async move {
          let read = move || read_data(&read_inner, FrameCall::Probe, true, false);
          spawn_blocking(read)
            .await
            .map_err(|error| failed(error.to_string()))
        },
        move |_, _| {
          ready_inner.lock().probing = false;
          close_if_metadata_failed(&ready_inner);
          signal_tracks_ready(&ready_inner);
        },
      );
    } else if unsafe { init.data.cast::<ReadableStream<Uint8ArrayCopy>>() }.is_ok() {
      if let Some(transfer) = init.transfer {
        transfer.detach(env)?;
      }
      let unsupported = inner.lock().unsupported();
      if let Some(error) = unsupported {
        // Like Chrome, do not read what nothing can decode
        define_promises(env, &this, &inner)?;
        let error = rejection_value(env, error);
        settle_promise(env, id, Promised::Completed, Err(error));
      } else {
        stream_refs = Some(Self::read_stream(
          env, &this, &inner, id, codec_id, init.data,
        )?);
      }
    } else {
      return Err(Error::new(Status::InvalidArg, "Invalid data type"));
    }
    if codec_id.is_none() {
      // No data makes a track of it
      signal_tracks_ready(&inner);
    }
    update_loop(env, &inner);

    Ok(Self {
      inner,
      id,
      stream: stream_refs,
      _memory: memory,
    })
  }

  /// Starts to read a stream. Returns the references that do it.
  fn read_stream(
    env: &Env,
    this: &This,
    inner: &Arc<Mutex<ImageDecoderInner>>,
    id: u64,
    codec_id: Option<AVCodecID>,
    data: Unknown,
  ) -> Result<Weak<Mutex<ReaderRefs>>> {
    // Each chunk is copied on the JS thread when its read() settles, before
    // the bytes cross to the decode task: the producer may detach or reuse
    // a chunk's buffer right after enqueueing it.
    // Stream data: append chunks incrementally and probe at geometrically
    // increasing byte thresholds. This avoids O(n^2) reparsing while letting
    // `tracks.ready` and decode() resolve before a delayed stream close.
    let reader = StreamReader::start(env, unsafe { data.cast::<Object>() }?, inner)?;
    let refs = reader.refs.clone();
    let stream_refs = Arc::downgrade(&refs);
    define_promises(env, this, inner)?;

    inner.lock().collecting = true;
    let end_inner = inner.clone();
    spawn_work(
      inner,
      collect(reader, inner.clone(), codec_id),
      move |env, end| {
        end_inner.lock().collecting = false;
        let cause = take_error(&refs);
        let aborted = match end {
          Ok(StreamEnd::Aborted(aborted)) => Ok(aborted),
          Ok(StreamEnd::FrameFailure(error)) => match (end_with_frame_failure(&end_inner), error) {
            (false, Some(error)) => Err(error),
            (aborted, _) => Ok(aborted),
          },
          Err(error) => Err(error),
        };
        // As the specification says for a stream that fails. (Chrome resolves.)
        let cancel = matches!(aborted, Ok(true));
        let completed = match aborted {
          Ok(false) => Ok(()),
          Ok(true) => Err(abort_value(env, "Aborted by close.")),
          Err(error) => Err(stream_error(env, error, cause)),
        };
        settle_promise(env, id, Promised::Completed, completed);
        if cancel {
          cancel_stream(env, &refs);
        }
        release_refs(&refs);
      },
    );
    Ok(stream_refs)
  }

  /// Whether all the data is here. False until the end of a stream.
  #[napi(catch_unwind, getter)]
  pub fn complete(&self) -> bool {
    self.inner.lock().complete.load(Ordering::Relaxed)
  }

  /// Resolves when all the data is here. Rejects with an AbortError when the decoder closes before,
  /// and with a NotReadableError when the stream fails.
  #[napi(catch_unwind, getter, ts_return_type = "Promise<undefined>")]
  pub fn completed<'env>(&self, this: This<'env>) -> Result<Unknown<'env>> {
    this.get_named_property(COMPLETED)
  }

  /// The MIME type, in lower case
  #[napi(catch_unwind, getter, js_name = "type")]
  pub fn get_type(&self) -> String {
    self.inner.lock().mime_type.clone()
  }

  /// The tracks of the image: always the same object
  #[napi(catch_unwind, getter, ts_return_type = "ImageTrackList")]
  pub fn tracks<'env>(&self, this: This<'env>) -> Result<Unknown<'env>> {
    this.get_named_property(TRACKS)
  }

  /// Decode a frame of the selected track, the first one if not told otherwise
  #[napi(
    catch_unwind,
    ts_args_type = "options?: ImageDecodeOptions | undefined | null"
  )]
  pub fn decode<'env>(
    &self,
    env: &'env Env,
    options: Unknown,
  ) -> Result<PromiseRaw<'env, ImageDecodeResult>> {
    promise(env, || {
      let promise = self.start_decode(env, ImageDecodeOptions::convert(options)?);
      update_loop(env, &self.inner);
      promise
    })
  }

  fn start_decode<'env>(
    &self,
    env: &'env Env,
    options: ImageDecodeOptions,
  ) -> Result<PromiseRaw<'env, ImageDecodeResult>> {
    // The call's promise. Like Chrome's, it is settled on the JS thread: by the work's callback
    // below, or at once by a reset() or a close() (see `DecodeCall`).
    let (deferred, promise) = create_call_promise(env)?;
    let promise = PromiseRaw::new(env.raw(), promise);

    let id = self.id;
    let inner = self.inner.clone();
    let frame_index = options.frame_index.unwrap_or(0) as usize;
    // Read now: a decode() made before the decoder fails rejects differently from one made
    // after (see `closed_error`), and one made before a reset() rejects (see `abort_if_reset`).
    // Like Chrome, the calls are handled in call order: what one finds can depend on the frames
    // that the ones before it failed.
    let mut guard = inner.lock();
    // Like Chrome, a call made on a closed decoder rejects at once, after the calls that close()
    // rejected (see `ImageDecoder::close`). Not while calls made before it wait: this one then
    // waits for its turn. Those are calls made before a failure closed the decoder, which reject
    // on their turns (`closed_error`), and a call whose rejection is being made (page code can
    // run there, see the work's callback below).
    let refused = if guard.closed && !has_calls(id) {
      Some(invalid_state_error("ImageDecoder is closed"))
    } else if let Some(error) = guard.unsupported() {
      Some(error)
    } else if guard.tracks.lock().none_selected() {
      Some(invalid_state_error("No selected track."))
    } else {
      None
    };
    if let Some(error) = refused {
      drop(guard);
      let error = decode_rejection(env, error);
      settle_call(env, deferred, Err(error));
      return Ok(promise);
    }
    let jpeg_request =
      frame_index == 0 && !guard.closed && guard.codec_id == Some(AVCodecID::Mjpeg);
    if jpeg_request {
      guard.jpeg_requests += 1;
    }
    // Like Chrome, a decode() made while the stream is open tries the data read so far: after
    // what the stream gave before the decode(), before what it gives after (see
    // `queue_jpeg_post`).
    let post = (jpeg_request && guard.items.is_some() && !guard.stream_ended).then(|| {
      guard.jpeg_unposted += 1;
      JpegPost {
        epoch: guard.cache_epoch,
        decode_reads: guard.stream_reads,
        reads: guard.stream_reads,
        first: true,
      }
    });
    // Every call takes a ticket, also one made on a closed decoder (see `DecodeTurn`)
    let ticket = guard.next_decode;
    guard.next_decode += 1;
    guard.calls += 1;
    let epoch = guard.cache_epoch;
    let work = DecodeWork {
      inner: inner.clone(),
      frame_index,
      ticket,
      epoch,
      closed: guard.closed,
    };
    drop(guard);
    push_call(id, ticket, deferred);
    if let Some(post) = post {
      queue_jpeg_post(env, &inner, post);
    }

    let request_inner = inner.clone();
    let work = async move {
      let result = work.run().await;
      // The decode() no longer waits (see `jpeg_requests`).
      if jpeg_request {
        let mut guard = request_inner.lock();
        if guard.cache_epoch == epoch {
          guard.jpeg_requests = guard.jpeg_requests.saturating_sub(1);
        }
      }
      result
    };
    let turn = DecodeTurn(inner.clone());
    let settle_inner = inner.clone();
    spawn_work(&inner, work, move |env, result| {
      // A frame failure counts first (`apply_frame_failure`), then the next decode() call's
      // turn (see `DecodeTurn`)
      let result =
        result.map_err(|error| apply_frame_failure(&settle_inner, epoch, frame_index, error));
      drop(turn);
      settle_inner.lock().calls -= 1;
      // The call's promise, unless a reset() or a close() rejected it first: like Chrome, which
      // drops the result of a decode in flight, the result is dropped here, with its frame
      // (never given to JS)
      if !has_call(id, ticket) {
        return;
      }
      let value = match result {
        Ok(result) => {
          result.image.report_memory();
          // SAFETY: on the JS thread, with its env
          unsafe { ImageDecodeResult::to_napi_value(env.raw(), result) }
            .map_err(|error| decode_rejection(env, error))
        }
        Err(error) => Err(decode_rejection(env, error)),
      };
      settle_listed_call(env, id, ticket, value);
    });
    Ok(promise)
  }

  /// Reject the decode() calls that are pending with an AbortError, and drop the decoded frames.
  /// The data and the tracks stay. Does nothing on a closed decoder.
  #[napi(catch_unwind)]
  pub fn reset(&self, env: Env) -> Result<()> {
    let made = {
      let mut inner = self.inner.lock();
      if inner.closed {
        return Ok(());
      }
      inner.reset();
      inner.next_decode
    };
    // Like Chrome (ImageDecoderExternal::reset), every decode() call not settled yet rejects
    // now, in call order: one that waits for the tracks (they stay pending), for data, for its
    // frame work, or whose frame waits to be delivered. Its work ends on its turn
    // (`abort_if_reset`).
    reject_calls(&env, self.id, made, "Aborted by reset.");
    update_loop(&env, &self.inner);
    Ok(())
  }

  /// Close the decoder: what is pending rejects with AbortError, and a ReadableStream that has not
  /// ended is cancelled.
  #[napi(catch_unwind)]
  pub fn close(&self, env: Env) -> Result<()> {
    // Like Chrome (ImageDecoderExternal::close), the list loses its tracks, and `tracks.ready`,
    // `completed` and then every decode() call not settled yet reject now, in call order. Not when
    // a failure closed the decoder first: those calls reject with EncodingError on their turns
    // (`closed_error`).
    if let Some(Closed { incomplete, made }) = close_decoder(&self.inner) {
      update_list(&env, &self.inner);
      if incomplete {
        let error = abort_value(&env, ABORTED_BY_CLOSE);
        settle_promise(&env, self.id, Promised::Completed, Err(error));
      }
      reject_calls(&env, self.id, made, ABORTED_BY_CLOSE);
      // Last, as it runs page code
      if let Some(refs) = self.stream.as_ref().and_then(Weak::upgrade) {
        cancel_stream(&env, &refs);
      }
      update_loop(&env, &self.inner);
    }
    Ok(())
  }

  /// Whether the decoder is closed. An extension: neither the specification nor Chrome has it.
  #[napi(catch_unwind, getter)]
  pub fn closed(&self) -> bool {
    self.inner.lock().closed
  }

  /// Whether images of a MIME type can be decoded
  #[napi(
    catch_unwind,
    writable,
    enumerable,
    configurable,
    ts_args_type = "mimeType: string"
  )]
  pub fn is_type_supported<'env>(
    env: &'env Env,
    mime_type: Unknown,
  ) -> Result<PromiseRaw<'env, bool>> {
    promise(env, || {
      PromiseRaw::resolve(env, parse_mime_type(&string(mime_type)?).is_ok())
    })
  }
}
