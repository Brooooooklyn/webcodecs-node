//! The ImageDecoder class

use super::decode::{
  DecodeTurn, FrameCall, cache_decoded_frames, decode_cached_frame, wait_for_turn,
};
use super::failure::{abort_if_reset, apply_frame_failure, close_if_metadata_failed};
use super::init::{
  ImageDecodeOptions, ImageDecodeResult, ImageDecoderData, ImageDecoderInit, parse_mime_type,
};
use super::jpeg_stream::JpegChunkReader;
use super::jpeg_tries::{JpegPost, queue_jpeg_post};
use super::promises::{
  ABORTED_BY_CLOSE, abort_value, clear_pending_exception, create_call_promise, decode_rejection,
  error_value, has_call, has_calls, push_call, push_completed, reject_calls, settle_call,
  settle_completed, settle_listed_call, take_call, take_completed,
};
use super::state::{ImageDecoderInner, LayeredState, close_decoder, reset_or_closed};
use super::stream::collect;
use super::stream::{ChunkReader, StreamEnd, StreamHandle, end_with_frame_failure};
use super::tracks::{
  ImageTrackData, ImageTrackList, ImageTrackListInner, signal_tracks_ready, wait_for_flag,
};
use crate::ffi::AVCodecID;
use crate::webcodecs::buffer_source::{self, Uint8ArrayCopy};
use crate::webcodecs::error::{invalid_state_error, throw_invalid_state_error};
use crate::webcodecs::webidl::FromDictionary;
use crate::webcodecs::webidl::{promise, string};
use futures::future::{Either, select};
use napi::bindgen_prelude::*;
use napi::tokio::sync::Notify;
use napi_derive::napi;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub(super) const COMPLETED_PROMISE: &str = "[[completed]]";

pub(super) const READY_PROMISE: &str = "[[ready]]";

/// ImageDecoder - WebCodecs-compliant image decoder
///
/// Decodes image data (JPEG, PNG, WebP, GIF, BMP) into VideoFrame objects.
///
/// Example:
/// ```javascript
/// const decoder = new ImageDecoder({
///   data: imageBytes,
///   type: 'image/png'
/// });
///
/// const result = await decoder.decode();
/// const frame = result.image;
/// ```
#[napi]
pub struct ImageDecoder {
  pub(super) inner: Arc<Mutex<ImageDecoderInner>>,
  /// Where its promises wait (`DECODE_CALLS`, `COMPLETED`)
  pub(super) id: u64,
  /// For a ReadableStream
  pub(super) stream: Option<StreamHandle>,
}

/// The `id` of the next ImageDecoder
pub(super) static NEXT_DECODER_ID: AtomicU64 = AtomicU64::new(0);

#[napi]
impl ImageDecoder {
  /// Create a new ImageDecoder
  /// Supports a BufferSource (copied here) or a ReadableStream as data source per W3C spec.
  /// ReadableStream input is buffered without a fixed size limit.
  #[napi(constructor)]
  pub fn new<'env>(env: &'env Env, mut this: This, init: ImageDecoderInit<'env>) -> Result<Self> {
    let id = NEXT_DECODER_ID.fetch_add(1, Ordering::Relaxed);
    let mut stream_handle = None;
    // Parse MIME type to codec ID - accept invalid types (will fail at decode time per W3C spec)
    let codec_id = parse_mime_type(&init.mime_type).ok();

    // Create async signaling primitives
    let complete = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let ready_notify = Arc::new(Notify::new());

    let track_list_inner = Arc::new(Mutex::new(ImageTrackListInner {
      tracks: vec![ImageTrackData::initial(codec_id)],
      selected_index: Some(0),
    }));

    let tracks = ImageTrackList {
      inner: track_list_inner,
      ready: ready.clone(),
      failed: Arc::default(),
      aborted: Arc::default(),
      ready_notify: ready_notify.clone(),
    };

    // Create inner state first so we can share it with async tasks
    let inner = Arc::new(Mutex::new(ImageDecoderInner {
      data: ImageDecoderData::Empty,
      mime_type: init.mime_type.clone(),
      codec_id,
      context: None,
      complete: complete.clone(),
      all_data: false,
      rgb_decode: false,
      stream_bytes: 0,
      stream_ended: false,
      decode_posted_bytes: 0,
      stream_reads: 0,
      stream_closed: false,
      jpeg_unposted: 0,
      jpeg_drains: Vec::new(),
      jpeg_items: None,
      jpeg_requests: 0,
      jpeg_fill: None,
      frame_failed: None,
      end_deferred: false,
      terminal_stream: false,
      declared_samples: None,
      corrupt_sample: None,
      missing_item: None,
      layered: LayeredState::default(),
      tracks: tracks.clone(),
      decode_notify: Arc::new(Notify::new()),
      closed: false,
      close_called: false,
      cached_frames: None,
      failed_frames: HashSet::new(),
      frames_failed: false,
      next_decode: 0,
      decode_turn: 0,
      cache_epoch: 0,
      cached_data_len: 0,
      color_space_conversion: init.color_space_conversion,
      desired_width: init.desired_width,
      desired_height: init.desired_height,
      prefer_animation: init.prefer_animation,
    }));

    if let Some(raw) = unsafe { buffer_source::inspect(env.raw(), init.data.raw())? } {
      // BufferSource: copy the bytes now. Every init getter has already run;
      // keeping a pointer into the caller's buffer would let JS detach, shrink
      // or rewrite it while decode work reads it on another thread.
      let bytes = raw.to_vec()?;
      // Like Chrome, empty (or detached) data is a TypeError, except for an
      // unsupported type: decode() rejects with NotSupportedError instead.
      if codec_id.is_some() && bytes.is_empty() {
        env.throw_type_error("No image data provided", None)?;
        return Err(Error::new(Status::InvalidArg, "No image data provided"));
      }
      if let Some(transfer) = init.transfer {
        transfer.detach(env)?;
      }
      {
        let mut inner_guard = inner
          .lock()
          .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
        inner_guard.data = ImageDecoderData::Vec(bytes);
        inner_guard.all_data = true;
      }
      complete.store(true, Ordering::Release);

      // For buffer data: completed resolves immediately (data is already available)
      let completed_promise = env.spawn_future(async { Ok(()) })?;

      // Spawn pre-parse task for ready promise. Always signal ready, even on error (per W3C
      // spec behavior). Like Chrome, a rejected metadata closes the decoder in a JS task of its
      // own, so a decode() made before that task is still pending. A PNG or a WebP sets
      // `tracks.ready` sooner, at its header, before its frames are drawn (`layered_frames`);
      // decode() still waits for this task, and so for the frames.
      let parse_inner = inner.clone();
      let ready_inner = inner.clone();
      let ready_promise = env.spawn_future_with_callback(
        async move {
          let _ = spawn_blocking(move || {
            cache_decoded_frames(&parse_inner, FrameCall::Probe, true, false)
          })
          .await;
          Ok(())
        },
        move |_, ()| {
          close_if_metadata_failed(&ready_inner);
          signal_tracks_ready(&ready_inner);
          Ok(())
        },
      )?;

      // Store both promises as non-enumerable properties
      this.define_properties(&[
        Property::new()
          .with_utf8_name(COMPLETED_PROMISE)?
          .with_value(&completed_promise)
          .with_property_attributes(PropertyAttributes::default()),
        Property::new()
          .with_utf8_name(READY_PROMISE)?
          .with_value(&ready_promise)
          .with_property_attributes(PropertyAttributes::default()),
      ])?;
    } else if let Ok(stream) = unsafe { init.data.cast::<ReadableStream<Uint8ArrayCopy>>() } {
      if let Some(transfer) = init.transfer {
        transfer.detach(env)?;
      }
      // Each chunk is copied on the JS thread when its read() settles, before
      // the bytes cross to the decode task: the producer may detach or reuse
      // a chunk's buffer right after enqueueing it.
      // Stream data: append chunks incrementally and probe at geometrically
      // increasing byte thresholds. This avoids O(n^2) reparsing while letting
      // `tracks.ready` and decode() resolve before a delayed stream close.
      let (reader, handle) = if codec_id == Some(AVCodecID::Mjpeg) {
        let stream = unsafe { init.data.cast::<Object>() }?;
        let reader = JpegChunkReader::start(env, stream, &inner)?;
        let handle = StreamHandle::Jpeg(Arc::downgrade(&reader.refs));
        (ChunkReader::Jpeg(reader), handle)
      } else {
        let reader = stream.read()?;
        let handle = StreamHandle::Any(reader.cancel_handle());
        (ChunkReader::Any(reader), handle)
      };
      stream_handle = Some(handle.clone());
      if let Ok(mut inner_guard) = inner.lock() {
        inner_guard.data = ImageDecoderData::Vec(Vec::new());
      }

      let collect = collect(reader, inner.clone(), codec_id);
      let (deferred, completed) = create_call_promise(env)?;
      let completed = PromiseRaw::<()>::new(env.raw(), completed);
      push_completed(id, deferred);
      let end_inner = inner.clone();
      let collection = env.spawn_future_with_callback(
        async move { Ok(collect.await) },
        move |env, end: Result<StreamEnd>| {
          let aborted = match end {
            Ok(StreamEnd::Aborted(aborted)) => Ok(aborted),
            Ok(StreamEnd::FrameFailure(error)) => {
              match (end_with_frame_failure(&end_inner), error) {
                (false, Some(error)) => Err(error),
                (aborted, _) => Ok(aborted),
              }
            }
            Err(error) => Err(error),
          };
          match aborted {
            Ok(false) => settle_completed(env, id, Ok(())),
            Ok(true) => {
              settle_completed(env, id, Err(abort_value(env, "Aborted by close.")));
              handle.cancel(env);
            }
            Err(error) => settle_completed(env, id, Err(error_value(env, error))),
          }
          handle.release();
          Ok(())
        },
      )?;
      // The collector's own promise rejects only when its callback never ran (a panic).
      collection.catch(move |ctx: CallbackContext<Unknown>| {
        if let Some(deferred) = take_completed(id) {
          settle_call(&ctx.env, deferred, Err(ctx.value.raw()));
        }
        Ok(())
      })?;
      // Like Chrome, never report a rejection of `completed` as unhandled.
      completed.catch(|_: CallbackContext<Unknown>| Ok(()))?;

      let ready_flag = ready.clone();
      let ready_notifier = ready_notify.clone();
      let ready_promise = env.spawn_future(async move {
        wait_for_flag(&ready_flag, &ready_notifier).await;
        Ok(())
      })?;

      // completed tracks stream EOF; ready tracks the first decodable frame.
      this.define_properties(&[
        Property::new()
          .with_utf8_name(COMPLETED_PROMISE)?
          .with_value(&completed)
          .with_property_attributes(PropertyAttributes::default()),
        Property::new()
          .with_utf8_name(READY_PROMISE)?
          .with_value(&ready_promise)
          .with_property_attributes(PropertyAttributes::default()),
      ])?;
    } else {
      return Err(Error::new(Status::InvalidArg, "Invalid data type"));
    }

    Ok(Self {
      inner,
      id,
      stream: stream_handle,
    })
  }

  /// Whether the data is fully buffered
  #[napi(getter)]
  pub fn complete(&self) -> Result<bool> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.complete.load(Ordering::Relaxed))
  }

  /// Promise that resolves when data is fully loaded (per WebCodecs spec)
  /// Returns a new promise chained from the stored promise (allows multiple accesses)
  #[napi(getter)]
  pub fn completed(&self, this: This) -> Result<PromiseRaw<'_, ()>> {
    // Get stored promise from this and chain a new promise for this access. Like Chrome, also
    // once the decoder is closed, and never report its rejection as unhandled.
    let promise: PromiseRaw<()> = this.get_named_property(COMPLETED_PROMISE)?;
    let completed = promise.then(|_| Ok(()))?;
    completed.catch(|_: CallbackContext<Unknown>| Ok(()))?;
    Ok(completed)
  }

  /// Get the MIME type
  #[napi(getter, js_name = "type")]
  pub fn get_type(&self) -> Result<String> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.mime_type.clone())
  }

  /// Get the track list
  #[napi(getter)]
  pub fn tracks(&self) -> Result<ImageTrackList> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.tracks.clone())
  }

  /// Decode the image (or a specific frame)
  #[napi(ts_args_type = "this: this, options?: ImageDecodeOptions | undefined | null")]
  pub fn decode<'env>(
    &self,
    env: &'env Env,
    this: This,
    options: Unknown,
  ) -> Result<PromiseRaw<'env, ImageDecodeResult>> {
    promise(env, || {
      self.start_decode(env, this, ImageDecodeOptions::convert(options)?)
    })
  }

  pub(super) fn start_decode<'env>(
    &self,
    env: &'env Env,
    this: This,
    options: ImageDecodeOptions,
  ) -> Result<PromiseRaw<'env, ImageDecodeResult>> {
    // Get ready promise synchronously (before entering async context)
    let ready_promise: Promise<()> = {
      let promise_raw: PromiseRaw<()> = this.get_named_property(READY_PROMISE)?;
      promise_raw.into_sendable_promise()?
    };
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
    let call = inner.lock().map_err(|_| ()).map(|mut guard| {
      // Like Chrome, a call made on a closed decoder rejects at once, after the calls that close()
      // rejected (see `ImageDecoder::close`). Not while calls made before it wait: this one then
      // waits for its turn. Those are calls made before a failure closed the decoder, which reject
      // on their turns (`closed_error`), and a call whose rejection is being made (page code can
      // run there, see the work's callback below).
      if guard.closed && !has_calls(id) {
        return None;
      }
      let jpeg_request =
        frame_index == 0 && !guard.closed && guard.codec_id == Some(AVCodecID::Mjpeg);
      // Like Chrome, a decode() made while the stream is open tries the data read so far: after
      // what the stream gave before the decode(), before what it gives after (see
      // `queue_jpeg_post`).
      let post = jpeg_request && guard.jpeg_items.is_some() && !guard.stream_ended;
      if jpeg_request {
        guard.jpeg_requests += 1;
      }
      if post {
        guard.jpeg_unposted += 1;
      }
      // Every call takes a ticket, also one made on a closed decoder (see `DecodeTurn`)
      let ticket = guard.next_decode;
      guard.next_decode += 1;
      Some((
        ticket,
        guard.closed,
        guard.cache_epoch,
        jpeg_request,
        post.then_some(guard.stream_reads),
      ))
    });
    let Ok(call) = call else {
      let error = Error::new(Status::GenericFailure, "Lock poisoned");
      settle_call(env, deferred, Err(error_value(env, error)));
      return Ok(promise);
    };
    let Some((ticket, closed, epoch, jpeg_request, post)) = call else {
      let error = decode_rejection(env, invalid_state_error("ImageDecoder is closed"));
      settle_call(env, deferred, Err(error));
      return Ok(promise);
    };
    push_call(id, ticket, deferred);
    if let Some(reads) = post {
      let post = JpegPost {
        epoch,
        decode_reads: reads,
        reads,
        first: true,
      };
      queue_jpeg_post(env, &inner, post);
    }
    let request_inner = inner.clone();
    let settle_inner = inner.clone();

    // Keep the Rust error as the resolved future value so the completion
    // callback can construct the precise native JavaScript exception class.
    let turn_inner = inner.clone();
    let decode = async move {
      // Made on a decoder that a failure closed while calls made before it were pending: like
      // Chrome, it rejects with InvalidStateError, after those calls, which reject on their turns.
      if closed {
        wait_for_turn(&inner, ticket).await?;
        return Err(invalid_state_error("ImageDecoder is closed"));
      }

      // Wait for ready promise (ensures initial pre-parsing is complete: for a buffer, its whole
      // probe, also the frames of a PNG or a WebP drawn after `tracks.ready`). A reset() or a
      // close() rejects the call at once and stops this wait (`reset_or_closed`): the work goes
      // on to its turn, and ends there.
      if let Either::Left((ready, _)) = select(
        ready_promise,
        std::pin::pin!(reset_or_closed(&inner, epoch)),
      )
      .await
      {
        ready?;
      }

      let update_notify = {
        let guard = inner
          .lock()
          .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
        guard.decode_notify.clone()
      };

      // A streamed animated image can establish its tracks before the requested
      // frame has arrived. Keep the decode pending until a later incremental
      // probe finds that frame or EOF proves that the index is infeasible.
      loop {
        // Register before inspecting the cache so a probe cannot notify in the
        // narrow interval between the state check and awaiting the signal.
        let mut notified = std::pin::pin!(update_notify.notified());
        // Constructing Notified does not register it with Notify. Register it
        // before the blocking cache check so notify_waiters() reaches every
        // concurrent decode, rather than relying on a single stored permit.
        notified.as_mut().enable();
        let turn = inner
          .lock()
          .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?
          .decode_turn;
        if turn == ticket {
          // Only on its turn: every result, this error too, gives the turn to the next call.
          abort_if_reset(&inner, epoch)?;
          let decode_inner = inner.clone();
          let result =
            spawn_blocking(move || decode_cached_frame(&decode_inner, frame_index, epoch))
              .await
              .map_err(|join_error| {
                Error::new(
                  Status::GenericFailure,
                  format!("Decode task failed: {}", join_error),
                )
              })?;
          // A reset() that came while it ran: what it found is dropped.
          abort_if_reset(&inner, epoch)?;

          if let Some(result) = result? {
            return Ok(result);
          }
        }

        notified.await;
      }
    };
    // The decode() no longer waits (see `jpeg_requests`).
    let decode = async move {
      let result = decode.await;
      if jpeg_request
        && let Ok(mut guard) = request_inner.lock()
        && guard.cache_epoch == epoch
      {
        guard.jpeg_requests = guard.jpeg_requests.saturating_sub(1);
      }
      result
    };

    let turn = DecodeTurn(turn_inner);
    let work =
      env.spawn_future_with_callback(async move { Ok(decode.await) }, move |env, result| {
        // A frame failure counts first (`apply_frame_failure`), then the next decode() call's
        // turn (see `DecodeTurn`)
        let result =
          result.map_err(|error| apply_frame_failure(&settle_inner, epoch, frame_index, error));
        drop(turn);
        // The call's promise, unless a reset() or a close() rejected it first: like Chrome, which
        // drops the result of a decode in flight, the result is dropped here, with its frame
        // (never given to JS)
        if !has_call(id, ticket) {
          return Ok(());
        }
        let value = match result {
          // SAFETY: on the JS thread, with its env
          Ok(result) => unsafe { ImageDecodeResult::to_napi_value(env.raw(), result) }
            .map_err(|error| decode_rejection(env, error)),
          Err(error) => Err(decode_rejection(env, error)),
        };
        settle_listed_call(env, id, ticket, value);
        Ok(())
      });
    let work = match work {
      Ok(work) => work,
      // No work: the callback is dropped, and with it the turn
      Err(error) => {
        let value = Err(decode_rejection(env, error));
        settle_listed_call(env, id, ticket, value);
        return Ok(promise);
      }
    };
    // The work's own promise rejects only when its callback never ran (a panic in the work): the
    // call then rejects with that reason, as before this promise was the call's. Never reported
    // as unhandled.
    let caught = work.catch(move |ctx: CallbackContext<Unknown>| {
      if let Some(deferred) = take_call(id, ticket) {
        settle_call(&ctx.env, deferred, Err(ctx.value.raw()));
      }
      Ok(())
    });
    if caught.is_err() {
      clear_pending_exception(env);
    }
    Ok(promise)
  }

  /// Reset the decoder
  /// Clears cached frames - next decode() will re-decode from stored data
  #[napi]
  pub fn reset(&self, env: Env) -> Result<()> {
    let (closed, made) = {
      let mut inner = self
        .inner
        .lock()
        .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
      if !inner.closed {
        inner.reset();
      }
      (inner.closed, inner.next_decode)
    };
    // JS errors only once the lock is let go: page code can run there (a replaced global
    // DOMException) and call the decoder
    if closed {
      return throw_invalid_state_error(&env, "ImageDecoder is closed");
    }
    // Like Chrome (ImageDecoderExternal::reset), every decode() call not settled yet rejects
    // now, in call order: one that waits for the tracks (they stay pending), for data, for its
    // frame work, or whose frame waits to be delivered. Its work ends on its turn
    // (`abort_if_reset`).
    reject_calls(&env, self.id, made, "Aborted by reset.");
    Ok(())
  }

  /// Close the decoder: what is pending rejects with AbortError, and a ReadableStream that has not
  /// ended is cancelled.
  #[napi]
  pub fn close(&self, env: Env) -> Result<()> {
    // Like Chrome (ImageDecoderExternal::close), `completed` and then every decode() call not
    // settled yet reject now, in call order. Not when a failure closed the decoder first: those
    // calls reject with EncodingError on their turns (`closed_error`).
    if close_decoder(&self.inner)? {
      let (complete, made) = {
        let inner = self
          .inner
          .lock()
          .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
        (inner.complete.load(Ordering::Acquire), inner.next_decode)
      };
      if !complete {
        settle_completed(&env, self.id, Err(abort_value(&env, ABORTED_BY_CLOSE)));
      }
      reject_calls(&env, self.id, made, ABORTED_BY_CLOSE);
      // Last, as it runs page code
      if let Some(stream) = &self.stream {
        stream.cancel(&env);
      }
    }
    Ok(())
  }

  /// Whether this ImageDecoder has been closed (W3C WebCodecs spec)
  #[napi(getter)]
  pub fn closed(&self) -> Result<bool> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.closed)
  }

  /// Check if a MIME type is supported
  #[napi(ts_args_type = "mimeType: string")]
  pub fn is_type_supported<'env>(
    env: &'env Env,
    mime_type: Unknown,
  ) -> Result<PromiseRaw<'env, bool>> {
    promise(env, || {
      PromiseRaw::resolve(env, parse_mime_type(&string(mime_type)?).is_ok())
    })
  }
}
