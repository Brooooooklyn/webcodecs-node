//! ImageTrackList and ImageTrack, and when the tracks are ready

use super::promises::ABORTED_BY_CLOSE;
use super::state::ImageDecoderInner;
use crate::ffi::AVCodecID;
use crate::webcodecs::error::{DOMExceptionName, native_dom_exception_error};
use crate::webcodecs::webidl::illegal_constructor;
use napi::bindgen_prelude::*;
use napi::tokio::sync::Notify;
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Internal track data (shared between ImageTrack instances)
#[derive(Debug, Clone)]
pub(super) struct ImageTrackData {
  /// Whether this track is animated
  pub(super) animated: bool,
  /// Number of frames in this track
  pub(super) frame_count: u32,
  /// Number of times the animation repeats (Infinity for infinite)
  pub(super) repetition_count: f64,
}

impl ImageTrackData {
  /// What Chrome reports for a track: animated when it has more than one frame or a repetition
  /// (ImageTrack), and its repetition count
  pub(super) fn new(frame_count: usize, repetition: Option<f64>) -> Self {
    Self {
      animated: frame_count > 1 || repetition.is_some(),
      frame_count: frame_count as u32,
      repetition_count: repetition.unwrap_or(0.0),
    }
  }

  /// The track before its metadata is known
  pub(super) fn initial(codec_id: Option<AVCodecID>) -> Self {
    // Determine if this is an animated format
    let animated = matches!(
      codec_id,
      Some(AVCodecID::Gif)
        | Some(AVCodecID::Webp)
        | Some(AVCodecID::Jpegxl)
        | Some(AVCodecID::JpegxlAnim)
    );
    ImageTrackData {
      animated,
      // For static images, there's one frame; for animated, we'll detect later
      frame_count: if animated { 0 } else { 1 },
      repetition_count: if animated { f64::INFINITY } else { 0.0 },
    }
  }
}

/// Internal state for ImageTrackList (shared with ImageTrack instances)
#[derive(Debug)]
pub(super) struct ImageTrackListInner {
  pub(super) tracks: Vec<ImageTrackData>,
  pub(super) selected_index: Option<usize>,
}

/// Image track information (W3C spec - class with writable selected property)
#[napi]
pub struct ImageTrack {
  /// Reference to the parent track list's inner state
  pub(super) track_list_inner: Arc<Mutex<ImageTrackListInner>>,
  /// Index of this track in the parent list
  pub(super) index: usize,
}

#[napi]
impl ImageTrack {
  #[napi(catch_unwind, constructor, skip_typescript)]
  pub fn new(env: Env) -> Result<Self> {
    Err(illegal_constructor(&env))
  }

  /// Whether this track is animated
  #[napi(catch_unwind, getter)]
  pub fn animated(&self) -> Result<bool> {
    let inner = self
      .track_list_inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(
      inner
        .tracks
        .get(self.index)
        .map(|t| t.animated)
        .unwrap_or(false),
    )
  }

  /// Number of frames in this track
  #[napi(catch_unwind, getter)]
  pub fn frame_count(&self) -> Result<u32> {
    let inner = self
      .track_list_inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(
      inner
        .tracks
        .get(self.index)
        .map(|t| t.frame_count)
        .unwrap_or(0),
    )
  }

  /// Number of times the animation repeats (Infinity for infinite)
  #[napi(catch_unwind, getter)]
  pub fn repetition_count(&self) -> Result<f64> {
    let inner = self
      .track_list_inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(
      inner
        .tracks
        .get(self.index)
        .map(|t| t.repetition_count)
        .unwrap_or(0.0),
    )
  }

  /// Whether this track is currently selected (W3C spec - writable)
  #[napi(catch_unwind, getter)]
  pub fn selected(&self) -> Result<bool> {
    let inner = self
      .track_list_inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.selected_index == Some(self.index))
  }

  /// Set whether this track is selected (W3C spec - writable)
  /// Setting to true deselects all other tracks
  #[napi(catch_unwind, setter)]
  pub fn set_selected(&self, value: bool) -> Result<()> {
    let mut inner = self
      .track_list_inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    if value {
      // Select this track (deselects others implicitly)
      inner.selected_index = Some(self.index);
    } else {
      // Only deselect if this track is currently selected
      if inner.selected_index == Some(self.index) {
        inner.selected_index = None;
      }
    }
    Ok(())
  }
}

/// Image track list (W3C spec)
#[napi]
pub struct ImageTrackList {
  pub(super) inner: Arc<Mutex<ImageTrackListInner>>,
  /// Whether track metadata is ready (established)
  pub(super) ready: Arc<AtomicBool>,
  /// Whether the metadata was rejected: `ready` then rejects (set before `ready`)
  pub(super) failed: Arc<AtomicBool>,
  /// Whether close() came before `ready`, which then rejects as well (set before `ready`)
  pub(super) aborted: Arc<AtomicBool>,
  /// Notifier for when ready becomes true
  pub(super) ready_notify: Arc<Notify>,
}

impl Clone for ImageTrackList {
  fn clone(&self) -> Self {
    ImageTrackList {
      inner: self.inner.clone(),
      ready: self.ready.clone(),
      failed: self.failed.clone(),
      aborted: self.aborted.clone(),
      ready_notify: self.ready_notify.clone(),
    }
  }
}

#[napi]
impl ImageTrackList {
  #[napi(catch_unwind, constructor, skip_typescript)]
  pub fn new(env: Env) -> Result<Self> {
    Err(illegal_constructor(&env))
  }

  /// Get the number of tracks
  #[napi(catch_unwind, getter)]
  pub fn length(&self) -> Result<u32> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.tracks.len() as u32)
  }

  /// Get the currently selected track (if any)
  #[napi(catch_unwind, getter)]
  pub fn selected_track(&self) -> Result<Option<ImageTrack>> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    match inner.selected_index {
      Some(idx) if idx < inner.tracks.len() => Ok(Some(ImageTrack {
        track_list_inner: self.inner.clone(),
        index: idx,
      })),
      _ => Ok(None),
    }
  }

  /// Get the selected track index (W3C spec: returns -1 if no track selected)
  #[napi(catch_unwind, getter)]
  pub fn selected_index(&self) -> Result<i32> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;
    Ok(inner.selected_index.map(|i| i as i32).unwrap_or(-1))
  }

  /// Promise that resolves when track metadata is available (W3C spec)
  #[napi(catch_unwind, getter, ts_return_type = "Promise<void>")]
  pub fn ready<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, ()>> {
    let tracks = self.clone();
    let wait = async move {
      wait_for_flag(&tracks.ready, &tracks.ready_notify).await;
      Ok(if tracks.failed.load(Ordering::Acquire) {
        Some((
          DOMExceptionName::InvalidStateError,
          "Failed to retrieve track metadata.",
        ))
      } else if tracks.aborted.load(Ordering::Acquire) {
        Some((DOMExceptionName::AbortError, ABORTED_BY_CLOSE))
      } else {
        None
      })
    };
    let ready = env.spawn_future_with_callback(wait, |env, failure| match failure {
      Some((name, message)) => Err(native_dom_exception_error(env, name, message)?),
      None => Ok(()),
    })?;
    // Like Chrome, never report a rejection of `ready` as unhandled.
    ready.catch(|_: CallbackContext<Unknown>| Ok(()))?;
    Ok(ready)
  }

  /// Get track at specified index (W3C spec)
  #[napi(catch_unwind)]
  pub fn item(&self, index: u32) -> Result<Option<ImageTrack>> {
    let inner = self
      .inner
      .lock()
      .map_err(|_| Error::new(Status::GenericFailure, "Lock poisoned"))?;

    if (index as usize) < inner.tracks.len() {
      Ok(Some(ImageTrack {
        track_list_inner: self.inner.clone(),
        index: index as usize,
      }))
    } else {
      Ok(None)
    }
  }
}

/// Wait until `flag` (`tracks.ready`) is set. `notify` is woken once it is set
/// (`signal_tracks_ready`, `ImageDecoderInner::close`); the flag is read again after each wake.
pub(super) async fn wait_for_flag(flag: &AtomicBool, notify: &Notify) {
  loop {
    // Registered before the check, so a notify_waiters() in between still wakes it
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    if flag.load(Ordering::Acquire) {
      return;
    }
    notified.await;
  }
}

pub(super) fn signal_tracks_ready(inner: &Arc<Mutex<ImageDecoderInner>>) {
  if let Ok(inner) = inner.lock() {
    inner.tracks.ready.store(true, Ordering::Release);
    // notify_waiters wakes listeners that are already registered, while
    // notify_one stores a permit for the narrow interval between the atomic
    // recheck and the first poll of a Notified future.
    inner.tracks.ready_notify.notify_waiters();
    inner.tracks.ready_notify.notify_one();
    // The decode() calls that wait for data or a frame look again
    inner.decode_notify.notify_waiters();
  }
}
