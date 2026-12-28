//! ImageTrackList and ImageTrack
//!
//! Like in Chrome, a decoder has one list, which is empty until `ready` resolves and once the decoder
//! closes, and one object per track. The objects are held by hidden properties: the decoder's of the
//! list, the list's of the tracks. A strong reference from here to any of them would keep them, and
//! all that they lead to, alive for ever.

use super::promises::{Promised, clear_pending_exception, rejection_value, settle_promise};
use super::state::{ImageDecoderInner, ModuleOps, update_loop};
use crate::webcodecs::js_ref::JsRef;
use crate::webcodecs::webidl::{UnsignedLong, boolean, illegal_constructor};
use napi::bindgen_prelude::*;
use napi::{check_status, sys};
use napi_derive::napi;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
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
  /// How many indexed JS properties (`"0"`, `"1"`, ...) are currently defined on the list object
  js_listed: usize,
  /// `(owning_env, list_id)` in `TRACK_LISTS` of the module copy that created the list
  list: Option<(usize, u64)>,
}

static NEXT_LIST_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
  /// Weak references to each env's `ImageTrackList` objects, keyed by `(napi_env, list_id)`.
  /// Cleaned up before the env ends (`cleanup_track_lists`), so late finalizers or cross-env calls
  /// never touch a freed or foreign `napi_env`. `process.exit()` runs no cleanup hooks, so
  /// `ManuallyDrop` avoids calling `napi_delete_reference` during process exit.
  static TRACK_LISTS: ManuallyDrop<RefCell<HashMap<usize, HashMap<u64, JsRef>>>> =
    ManuallyDrop::default();
}

fn register_track_list(env: &Env, list_id: u64, weak: JsRef) -> Result<()> {
  let key = env.raw() as usize;
  TRACK_LISTS.with(|all| {
    let mut all = all.borrow_mut();
    let lists = match all.entry(key) {
      std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
      std::collections::hash_map::Entry::Vacant(entry) => {
        // SAFETY: on the env's JS thread; the hook's data is the env pointer, used only as the key
        let status = unsafe {
          sys::napi_add_env_cleanup_hook(env.raw(), Some(cleanup_track_lists), env.raw().cast())
        };
        check_status!(status)?;
        entry.insert(HashMap::new())
      }
    };
    lists.insert(list_id, weak);
    Ok(())
  })
}

unsafe extern "C" fn cleanup_track_lists(env: *mut std::ffi::c_void) {
  let removed = TRACK_LISTS.with(|all| {
    let mut all = all.borrow_mut();
    let removed = all.remove(&(env as usize));
    all.shrink_to_fit();
    removed
  });
  drop(removed);
}

fn remove_track_list(env: usize, list_id: u64) {
  let removed = TRACK_LISTS.with(|all| {
    let mut all = all.borrow_mut();
    all.get_mut(&env)?.remove(&list_id)
  });
  drop(removed);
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
    // Like Chrome, whose decoder starts anew (ImageDecoderExternal::UpdateSelectedTrack)
    if let Some((decoder, id, made, ops)) =
      select_track(&self.tracks, &self.decoder, self.index, selected)
    {
      (ops.0.reject_calls)(env.raw(), &decoder, id, made, "Aborted by track change");
      update_loop(&decoder);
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

/// Update `selected` on track `index`, locking `decoder` before `tracks` to match the lock order
/// and close-race invariant. Returns the decoder info needed to reject pending decode() calls only
/// when the decoder is still open and the tracks are still listed.
fn select_track(
  tracks: &Arc<Mutex<Tracks>>,
  decoder: &Weak<Mutex<ImageDecoderInner>>,
  index: usize,
  selected: bool,
) -> Option<(Arc<Mutex<ImageDecoderInner>>, u64, u64, ModuleOps)> {
  let Some(decoder) = decoder.upgrade() else {
    let mut tracks = tracks.lock();
    if tracks.tracks[index].selected != selected {
      if tracks.listed {
        for track in &mut tracks.tracks {
          track.selected = false;
        }
      }
      tracks.tracks[index].selected = selected;
    }
    return None;
  };
  let mut guard = decoder.lock();
  let mut tracks = tracks.lock();
  if tracks.tracks[index].selected == selected {
    return None;
  }
  if guard.closed || !tracks.listed {
    // Once the decoder is closed (even before hide_tracks runs on the JS thread) or the tracks are
    // no longer listed, the track is on its own: update only its own selected flag without touching
    // other tracks or the decoder.
    tracks.tracks[index].selected = selected;
    return None;
  }
  for track in &mut tracks.tracks {
    track.selected = false;
  }
  tracks.tracks[index].selected = selected;
  drop(tracks);
  guard.change_track();
  let (id, made, ops) = (guard.id, guard.next_decode, guard.ops);
  drop(guard);
  Some((decoder, id, made, ops))
}

/// The tracks of an image. Empty until `ready` resolves, and once the decoder is closed.
#[napi]
pub struct ImageTrackList {
  tracks: Arc<Mutex<Tracks>>,
  env: usize,
  list_id: u64,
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
    self.tracks.lock().list = None;
    remove_track_list(self.env, self.list_id);
  }
}

/// The list of a new decoder, whose `ready` is this promise
pub(super) fn new_list<'env>(
  env: &'env Env,
  tracks: &Arc<Mutex<Tracks>>,
  ready: sys::napi_value,
) -> Result<Object<'env>> {
  let list_id = NEXT_LIST_ID.fetch_add(1, Ordering::Relaxed);
  let env_key = env.raw() as usize;
  let list = ImageTrackList {
    tracks: tracks.clone(),
    env: env_key,
    list_id,
  };
  let list = list.into_instance(env)?.as_object(env);
  define(env, &list, READY, ready, PropertyAttributes::Default)?;
  let weak = JsRef::weak(env, list.raw())?;
  register_track_list(env, list_id, weak)?;
  tracks.lock().list = Some((env_key, list_id));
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
    let ready = if guard.env == 0 || guard.env == env.raw() as usize {
      guard.settle_ready()
    } else {
      None
    };
    (guard.id, guard.tracks.clone(), ready, guard.closed)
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
  // JS has no list (or this is not the list's owning env), and so no decoder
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
    tracks.lock().js_listed = index + 1;
  }
  Ok(())
}

pub(super) fn hide_tracks(env: &Env, tracks: &Arc<Mutex<Tracks>>) {
  let env_key = env.raw() as usize;
  let count = {
    let mut tracks = tracks.lock();
    tracks.listed = false;
    if tracks
      .list
      .is_none_or(|(owner_env, _)| owner_env != env_key)
    {
      return;
    }
    std::mem::take(&mut tracks.js_listed)
  };
  if count == 0 {
    return;
  }
  if let Some(mut list) = list_object(env, tracks) {
    for index in 0..count {
      if list.delete_element(index as u32).is_err() {
        clear_pending_exception(env);
      }
    }
  }
}

fn list_object<'env>(env: &'env Env, tracks: &Arc<Mutex<Tracks>>) -> Option<Object<'env>> {
  let (owner_env, list_id) = tracks.lock().list?;
  if owner_env != env.raw() as usize {
    return None;
  }
  let list = TRACK_LISTS.with(|all| all.borrow().get(&owner_env)?.get(&list_id)?.get())?;
  Some(Object::from_raw(env.raw(), list))
}

#[cfg(test)]
mod tests {
  use super::super::testing::decoder;
  use super::{ImageTrackData, select_track};
  use crate::ffi::AVCodecID;
  use std::sync::{Arc, Weak};

  #[test]
  fn set_selected_after_background_close_does_not_mutate_other_tracks_or_decoder() {
    let inner = decoder(b"", AVCodecID::Av1, "image/avif");
    let tracks = {
      let mut guard = inner.lock();
      let mut tracks = guard.tracks.lock();
      tracks.update(
        vec![ImageTrackData::new(1, None), ImageTrackData::new(2, None)],
        0,
      );
      tracks.listed = true;
      drop(tracks);
      guard.frame_failed = Some(0);
      guard.frames_failed = true;
      guard.failed_frames.insert(0);
      guard.tracks.clone()
    };
    // Background close sets `closed = true` before `hide_tracks` runs on the JS thread (`listed`
    // is still `true`).
    inner.lock().close();
    let epoch_after_close = inner.lock().cache_epoch;
    let weak = Arc::downgrade(&inner);
    assert!(select_track(&tracks, &weak, 1, true).is_none());
    {
      let tracks = tracks.lock();
      // Other track's `selected` was NOT mutated; only track 1 updated its own value.
      assert!(tracks.tracks[0].selected);
      assert!(tracks.tracks[1].selected);
    }
    // `decoder.change_track()` did NOT run, so failure state and epoch stay intact.
    let guard = inner.lock();
    assert_eq!(guard.cache_epoch, epoch_after_close);
    assert_eq!(guard.frame_failed, Some(0));
    assert!(guard.frames_failed);
    assert!(guard.failed_frames.contains(&0));
  }

  #[test]
  fn set_selected_on_open_decoder_switches_track_and_changes_decoder() {
    let inner = decoder(b"", AVCodecID::Av1, "image/avif");
    let tracks = {
      let guard = inner.lock();
      let mut tracks = guard.tracks.lock();
      tracks.update(
        vec![ImageTrackData::new(1, None), ImageTrackData::new(2, None)],
        0,
      );
      tracks.listed = true;
      drop(tracks);
      guard.tracks.clone()
    };
    let weak = Arc::downgrade(&inner);
    assert!(select_track(&tracks, &weak, 1, true).is_some());
    {
      let tracks = tracks.lock();
      assert!(!tracks.tracks[0].selected);
      assert!(tracks.tracks[1].selected);
    }
    assert_eq!(inner.lock().cache_epoch, 1);

    // If the decoder is gone, `listed` still governs track updates cleanly.
    assert!(select_track(&tracks, &Weak::new(), 0, true).is_none());
    let tracks = tracks.lock();
    assert!(tracks.tracks[0].selected);
    assert!(!tracks.tracks[1].selected);
  }
}
