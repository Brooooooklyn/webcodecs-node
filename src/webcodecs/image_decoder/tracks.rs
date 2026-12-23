//! ImageTrackList and ImageTrack
//!
//! Like in Chrome, a decoder has one list, which is empty until `ready` resolves and once the decoder
//! closes, and one object per track. The objects are held by hidden properties: the decoder's of the
//! list, the list's of the tracks. A strong reference from here to any of them would keep them, and
//! all that they lead to, alive for ever.

use super::promises::{
  Promised, clear_pending_exception, reject_calls, rejection_value, settle_promise,
};
use super::state::{ImageDecoderInner, update_loop};
use crate::webcodecs::webidl::{UnsignedLong, boolean, illegal_constructor, iterator_symbol};
use napi::bindgen_prelude::*;
use napi::{check_status, sys};
use napi_derive::napi;
use parking_lot::Mutex;
use std::ptr;
use std::sync::{Arc, Weak};

/// The property of a list with its `ready`
const READY: &str = "[[ready]]";

/// The property of a list with a track. It stays when the decoder closes, unlike the one that JS sees.
fn track_property(index: usize) -> String {
  format!("[[track {index}]]")
}

/// What a read finds out about a track
#[derive(Debug, Clone, Default)]
pub(super) struct ImageTrackData {
  pub(super) animated: bool,
  pub(super) frame_count: u32,
  /// Infinity: it repeats for ever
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
}

struct Track {
  data: ImageTrackData,
  selected: bool,
}

/// The tracks of a decoder. Its lock is taken inside the decoder's, never the other way round.
#[derive(Default)]
pub(super) struct Tracks {
  tracks: Vec<Track>,
  /// Whether JS sees them in the list. Once they no longer are, a track is on its own: its values
  /// stay, and selecting it does nothing.
  listed: bool,
  /// The list: a weak reference that only the JS thread uses, as a number to be Send
  list: Option<usize>,
}

impl Tracks {
  /// What a read found. Later reads find the same tracks, maybe with more frames.
  pub(super) fn update(&mut self, found: Vec<ImageTrackData>, selected: usize) {
    if self.tracks.is_empty() {
      let track = |(i, data)| Track {
        data,
        selected: i == selected,
      };
      self.tracks = found.into_iter().enumerate().map(track).collect();
    } else {
      for (track, data) in self.tracks.iter_mut().zip(found) {
        track.data = data;
      }
    }
  }

  pub(super) fn selected(&self) -> Option<usize> {
    self.tracks.iter().position(|track| track.selected)
  }

  /// Whether JS made it so that no track is selected
  pub(super) fn none_selected(&self) -> bool {
    self.listed && self.selected().is_none()
  }

  pub(super) fn is_empty(&self) -> bool {
    self.tracks.is_empty()
  }

  #[cfg(test)]
  pub(super) fn selected_data(&self) -> ImageTrackData {
    self.tracks[self.selected().unwrap()].data.clone()
  }

  fn listed(&self) -> &[Track] {
    if self.listed { &self.tracks } else { &[] }
  }
}

/// A track of an image: a still picture, or an animation
#[napi]
pub struct ImageTrack {
  tracks: Arc<Mutex<Tracks>>,
  index: usize,
  decoder: Weak<Mutex<ImageDecoderInner>>,
}

#[napi]
impl ImageTrack {
  #[napi(catch_unwind, constructor, skip_typescript)]
  pub fn new(env: Env) -> Result<Self> {
    Err(illegal_constructor(&env))
  }

  /// Whether this track is animated
  #[napi(catch_unwind, getter)]
  pub fn animated(&self) -> bool {
    self.read(|track| track.data.animated)
  }

  /// Number of frames in this track. Grows while the data of an animation arrives.
  #[napi(catch_unwind, getter)]
  pub fn frame_count(&self) -> u32 {
    self.read(|track| track.data.frame_count)
  }

  /// Number of times the animation repeats (Infinity for infinite)
  #[napi(catch_unwind, getter)]
  pub fn repetition_count(&self) -> f64 {
    self.read(|track| track.data.repetition_count)
  }

  /// Whether decode() decodes this track
  #[napi(catch_unwind, getter)]
  pub fn selected(&self) -> bool {
    self.read(|track| track.selected)
  }

  /// Select this track, or none. Pending decode() calls then reject with an AbortError.
  #[napi(catch_unwind, setter, ts_args_type = "selected: boolean")]
  pub fn set_selected(&self, env: Env, selected: Unknown) -> Result<()> {
    let selected = boolean(selected)?;
    {
      let mut tracks = self.tracks.lock();
      let listed = tracks.listed;
      if self.track(&mut tracks).selected == selected {
        return Ok(());
      }
      if listed {
        for track in &mut tracks.tracks {
          track.selected = false;
        }
      }
      self.track(&mut tracks).selected = selected;
      if !listed {
        return Ok(());
      }
    }
    // Like Chrome, whose decoder starts anew (ImageDecoderExternal::UpdateSelectedTrack)
    if let Some(decoder) = self.decoder.upgrade() {
      let (id, made) = {
        let mut decoder = decoder.lock();
        decoder.change_track();
        (decoder.id, decoder.next_decode)
      };
      reject_calls(&env, id, made, "Aborted by track change");
      update_loop(&env, &decoder);
    }
    Ok(())
  }

  fn read<T>(&self, read: impl FnOnce(&Track) -> T) -> T {
    read(self.track(&mut self.tracks.lock()))
  }

  fn track<'a>(&self, tracks: &'a mut Tracks) -> &'a mut Track {
    &mut tracks.tracks[self.index]
  }
}

/// The tracks of an image. Empty until `ready` resolves, and once the decoder is closed.
#[napi]
pub struct ImageTrackList {
  env: sys::napi_env,
  tracks: Arc<Mutex<Tracks>>,
}

#[napi]
impl ImageTrackList {
  #[napi(catch_unwind, constructor, skip_typescript)]
  pub fn new(env: Env) -> Result<Self> {
    Err(illegal_constructor(&env))
  }

  /// Number of tracks
  #[napi(catch_unwind, getter)]
  pub fn length(&self) -> u32 {
    self.tracks.lock().listed().len() as u32
  }

  /// The track that decode() decodes, if any
  #[napi(catch_unwind, getter, ts_return_type = "ImageTrack | null")]
  pub fn selected_track<'env>(&self, this: This<'env>) -> Result<Option<Unknown<'env>>> {
    let selected = self.tracks.lock().selected();
    selected.map_or(Ok(None), |index| self.track(&this, index))
  }

  /// The index of the selected track, or -1
  #[napi(catch_unwind, getter)]
  pub fn selected_index(&self) -> i32 {
    let tracks = self.tracks.lock();
    let selected = tracks.listed().iter().position(|track| track.selected);
    selected.map_or(-1, |index| index as i32)
  }

  /// Resolves when the tracks are known
  #[napi(catch_unwind, getter, ts_return_type = "Promise<void>")]
  pub fn ready<'env>(&self, this: This<'env>) -> Result<Unknown<'env>> {
    this.get_named_property(READY)
  }

  /// The same as `tracks[index]`, but null for an index without a track. An extension: neither the
  /// specification nor Chrome has it.
  #[napi(
    catch_unwind,
    ts_args_type = "index: number",
    ts_return_type = "ImageTrack | null"
  )]
  pub fn item<'env>(&self, this: This<'env>, index: UnsignedLong) -> Result<Option<Unknown<'env>>> {
    self.track(&this, index.0 as usize)
  }

  fn track<'env>(&self, this: &This<'env>, index: usize) -> Result<Option<Unknown<'env>>> {
    if index >= self.tracks.lock().listed().len() {
      return Ok(None);
    }
    this.get_named_property(&track_property(index)).map(Some)
  }
}

impl Drop for ImageTrackList {
  fn drop(&mut self) {
    if let Some(list) = self.tracks.lock().list.take() {
      // SAFETY: on the JS thread, in the finalizer of the list
      unsafe { sys::napi_delete_reference(self.env, list as sys::napi_ref) };
    }
  }
}

/// As in browsers, a list is iterated with the function of arrays. When the module is loaded.
pub(in crate::webcodecs) fn install_track_iterator(env: &Env, exports: &Object) -> Result<()> {
  // The class is a function, which `get_named_property::<Object>` rejects.
  let array: Unknown = env.get_global()?.get_named_property("Array")?;
  let arrays: Object = array.coerce_to_object()?.get_named_property("prototype")?;
  let values: Unknown = arrays.get_named_property("values")?;
  let class: Unknown = exports.get_named_property("ImageTrackList")?;
  let list: Object = class.coerce_to_object()?.get_named_property("prototype")?;
  let attributes = PropertyAttributes::Writable | PropertyAttributes::Configurable;
  define(
    env,
    &list,
    iterator_symbol(env.raw())?,
    values.raw(),
    attributes,
  )
}

/// The list of a new decoder, whose `ready` is this promise
pub(super) fn new_list<'env>(
  env: &'env Env,
  tracks: &Arc<Mutex<Tracks>>,
  ready: sys::napi_value,
) -> Result<Object<'env>> {
  let list = ImageTrackList {
    env: env.raw(),
    tracks: tracks.clone(),
  };
  let list = list.into_instance(env)?.as_object(env);
  let mut weak = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_reference(env.raw(), list.raw(), 0, &mut weak) })?;
  tracks.lock().list = Some(weak as usize);
  define(env, &list, READY, ready, PropertyAttributes::Default)?;
  Ok(list)
}

/// A property as `Object.defineProperty()` makes it, which runs no code of the page
pub(super) fn define(
  env: &Env,
  object: &Object,
  name: impl ToNapiValue,
  value: sys::napi_value,
  attributes: PropertyAttributes,
) -> Result<()> {
  // SAFETY: on the JS thread, with values of its env
  let key = unsafe { ToNapiValue::to_napi_value(env.raw(), name) }?;
  let property = sys::napi_property_descriptor {
    utf8name: ptr::null(),
    name: key,
    method: None,
    getter: None,
    setter: None,
    value,
    attributes: attributes.bits(),
    data: ptr::null_mut(),
  };
  check_status!(unsafe { sys::napi_define_properties(env.raw(), object.raw(), 1, &property) })
}

/// On the JS thread: settle `ready` once the metadata is known, and give the list its tracks. Take
/// them again once the decoder is closed.
pub(super) fn update_list(env: &Env, inner: &Arc<Mutex<ImageDecoderInner>>) {
  let (id, tracks, ready, closed) = {
    let mut guard = inner.lock();
    (
      guard.id,
      guard.tracks.clone(),
      guard.settle_ready(),
      guard.closed,
    )
  };
  if let Some(ready) = ready {
    if ready.is_ok()
      && let Err(error) = show_tracks(env, inner, &tracks)
    {
      clear_pending_exception(env);
      tracing::warn!(target: "webcodecs", error = %error, "no ImageTrack objects");
    }
    let ready = ready.map_err(|error| rejection_value(env, error));
    settle_promise(env, id, Promised::Ready, ready);
  }
  if closed {
    hide_tracks(env, &tracks);
  }
}

fn show_tracks(
  env: &Env,
  inner: &Arc<Mutex<ImageDecoderInner>>,
  tracks: &Arc<Mutex<Tracks>>,
) -> Result<()> {
  let count = {
    let mut tracks = tracks.lock();
    tracks.listed = true;
    tracks.tracks.len()
  };
  // JS has no list, and so no decoder
  let Some(list) = list_object(env, tracks) else {
    return Ok(());
  };
  for index in 0..count {
    let track = ImageTrack {
      tracks: tracks.clone(),
      index,
      decoder: Arc::downgrade(inner),
    };
    let track = track.into_instance(env)?.as_object(env).raw();
    define(
      env,
      &list,
      track_property(index),
      track,
      PropertyAttributes::Default,
    )?;
    let seen = PropertyAttributes::Enumerable | PropertyAttributes::Configurable;
    define(env, &list, index.to_string(), track, seen)?;
  }
  Ok(())
}

fn hide_tracks(env: &Env, tracks: &Arc<Mutex<Tracks>>) {
  let count = {
    let mut tracks = tracks.lock();
    if !std::mem::replace(&mut tracks.listed, false) {
      return;
    }
    tracks.tracks.len()
  };
  if let Some(mut list) = list_object(env, tracks) {
    for index in 0..count {
      if list.delete_element(index as u32).is_err() {
        clear_pending_exception(env);
      }
    }
  }
}

fn list_object<'env>(env: &'env Env, tracks: &Arc<Mutex<Tracks>>) -> Option<Object<'env>> {
  let list = tracks.lock().list?;
  let mut value = ptr::null_mut();
  // SAFETY: on the JS thread; the reference is there until the list is finalized, which takes it
  let status =
    unsafe { sys::napi_get_reference_value(env.raw(), list as sys::napi_ref, &mut value) };
  (status == sys::Status::napi_ok && !value.is_null()).then(|| Object::from_raw(env.raw(), value))
}
