//! Reading JavaScript `BufferSource` values (ArrayBuffer, SharedArrayBuffer,
//! TypedArray, DataView) without trusting them or keeping them.
//!
//! Three rules keep native code memory safe here:
//!
//! - A view's bytes are located with engine calls (`napi_get_typedarray_info`,
//!   `napi_get_dataview_info`, `napi_get_arraybuffer_info`), never with the
//!   `buffer` / `byteOffset` / `byteLength` properties: JS can override those
//!   (own properties, getters, proxies), and reading them runs JS.
//! - A pointer into a non-shared JS buffer is only used until JS runs again.
//!   A later getter, callback, or return to the event loop can detach, shrink
//!   or rewrite the buffer, so inputs are copied into native memory right away
//!   and outputs are written before control goes back to JS.
//! - Shared memory is copied with the captured intrinsic TypedArray.set on
//!   fresh Uint8Array views. The engine handles mixed-width worker accesses;
//!   Rust never dereferences a shared-memory pointer.
//!
//! New buffers for JS come from here too, see [`new_uint8_array`].

use std::ops::Range;
use std::ptr;

use napi::bindgen_prelude::*;
use napi::{check_status, sys};

use super::error::{failed, native_range_error, throw_type_error, type_error, undefined};
use super::intrinsics::{self, Intrinsic};
use super::webidl::sequence;
use crate::codec::packet::MAX_DATA_SIZE;

/// What kind of `BufferSource` a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferSourceKind {
  /// A `Uint8Array` (this includes Node.js `Buffer`).
  Uint8Array,
  Uint16Array,
  /// Any other TypedArray.
  OtherTypedArray,
  DataView,
  /// An `ArrayBuffer` or `SharedArrayBuffer` passed directly.
  ArrayBuffer,
}

/// The bytes of a `BufferSource` as the engine reports them.
///
/// The pointer is for non-shared buffers and is only valid until JS runs again.
/// Shared buffers use `buffer` and `byte_offset` for engine-mediated copies.
pub(crate) struct RawBufferSource {
  env: sys::napi_env,
  data: *mut u8,
  len: usize,
  byte_offset: usize,
  /// The underlying ArrayBuffer (or SharedArrayBuffer).
  buffer: sys::napi_value,
  kind: BufferSourceKind,
  shared: bool,
}

impl RawBufferSource {
  pub(crate) fn kind(&self) -> BufferSourceKind {
    self.kind
  }

  pub(crate) fn len(&self) -> usize {
    self.len
  }

  pub(crate) fn is_shared(&self) -> bool {
    self.shared
  }

  /// The ArrayBuffer or SharedArrayBuffer that holds the bytes.
  pub(crate) fn buffer(&self) -> sys::napi_value {
    self.buffer
  }

  /// Whether the ArrayBuffer is detached. A SharedArrayBuffer cannot be.
  pub(crate) fn is_detached(&self) -> Result<bool> {
    is_detached_array_buffer(self.env, self.buffer)
  }

  /// Copies the bytes into native memory, or fails with a `RangeError` when there is none, like the
  /// engine. Rust would end the process.
  pub(crate) fn to_vec(&self) -> Result<Vec<u8>> {
    self.read(|bytes| {
      let mut copy = Vec::new();
      copy.try_reserve_exact(bytes.len()).map_err(|_| {
        let message = format!("No memory for a copy of {} bytes", bytes.len());
        native_range_error(&Env::from_raw(self.env), &message)
      })?;
      copy.extend_from_slice(bytes);
      Ok(copy)
    })
  }

  /// Calls `read` with the bytes: in place for an ordinary buffer, a copy for
  /// shared memory. `read` must not run JS.
  pub(crate) fn read<T>(&self, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    if self.len == 0 || self.data.is_null() {
      return read(&[]);
    }
    if self.shared {
      return self.read_shared(read);
    }
    // SAFETY: the engine reported `len` readable bytes at `data`. No worker can
    // access an ordinary buffer, and no JS runs until `read` returns.
    read(unsafe { std::slice::from_raw_parts(self.data, self.len) })
  }

  fn read_shared<T>(&self, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    let source = create_uint8_view(self.env, self.buffer, self.byte_offset, self.len)?;
    let copy = new_uint8_array(self.env, self.len)?;
    typed_array_set(self.env, copy.value, source)?;
    let copy = locate_array(self.env, copy.value, self.len)?
      .ok_or_else(|| failed("Shared buffer copy destination was detached"))?;
    // SAFETY: the array has `len` bytes there, and no JS runs until `read` returns.
    read(unsafe { std::slice::from_raw_parts(copy.data, self.len) })
  }

  /// Copies native bytes into the destination without writing past them.
  pub(crate) fn write_from_slice(&self, source: &[u8]) -> Result<()> {
    assert!(source.len() <= self.len);
    if source.is_empty() {
      return Ok(());
    }
    if self.shared {
      let copy = new_uint8_array(self.env, source.len())?;
      // SAFETY: the new array has source.len() bytes, and JS does not know it.
      unsafe { ptr::copy_nonoverlapping(source.as_ptr(), copy.data, source.len()) };
      let target = create_uint8_view(self.env, self.buffer, self.byte_offset, source.len())?;
      return typed_array_set(self.env, target, copy.value);
    }
    // SAFETY: the destination is valid until JS runs again, and all callers
    // provide native source storage that does not overlap the destination.
    unsafe { ptr::copy_nonoverlapping(source.as_ptr(), self.data, source.len()) };
    Ok(())
  }

  /// Lets `write` edit the first `len` bytes in place, which only an ordinary
  /// buffer allows.
  pub(crate) fn write_with(
    &self,
    len: usize,
    write: impl FnOnce(&mut [u8]) -> Result<()>,
  ) -> Result<()> {
    assert!(len <= self.len);
    if self.shared {
      return Err(Error::from_reason(
        "shared destinations require a deferred write",
      ));
    }
    if len == 0 || self.data.is_null() {
      return write(&mut []);
    }
    // SAFETY: this buffer is not shared, and callers do not run JS until the
    // closure returns. The slice covers only the established copy boundary.
    let destination = unsafe { std::slice::from_raw_parts_mut(self.data, len) };
    write(destination)
  }

  /// Lets `write` fill the first `len` bytes of the destination, of which it
  /// writes exactly `ranges`. For shared memory it fills a native temporary,
  /// and the engine then copies `ranges` and nothing between them: a worker may
  /// be writing there.
  pub(crate) fn write_ranges<R: IntoIterator<Item = Range<usize>>>(
    &self,
    len: usize,
    ranges: impl FnOnce() -> R,
    write: impl FnOnce(&mut [u8]) -> Result<()>,
  ) -> Result<()> {
    if !self.shared {
      return self.write_with(len, write);
    }
    if len == 0 {
      return write(&mut []);
    }
    assert!(len <= self.len);
    let temporary = new_uint8_array(self.env, len)?;
    // SAFETY: the new array has `len` zeroed bytes, and no JS runs until `write` returns.
    write(unsafe { std::slice::from_raw_parts_mut(temporary.data, len) })?;
    for range in ranges() {
      // Open a short-lived handle scope per range so copying strided 4K/8K frames into a
      // SharedArrayBuffer uses O(1) V8 handles instead of O(height).
      let _scope = HandleScope::open(self.env)?;
      let source = create_uint8_view(self.env, temporary.buffer, range.start, range.len())?;
      let offset = self.byte_offset + range.start;
      let target = create_uint8_view(self.env, self.buffer, offset, range.len())?;
      typed_array_set(self.env, target, source)?;
    }
    Ok(())
  }
}

struct HandleScope {
  env: sys::napi_env,
  scope: sys::napi_handle_scope,
}

impl HandleScope {
  fn open(env: sys::napi_env) -> Result<Self> {
    let mut scope = ptr::null_mut();
    check_status!(unsafe { sys::napi_open_handle_scope(env, &mut scope) })?;
    Ok(Self { env, scope })
  }
}

impl Drop for HandleScope {
  fn drop(&mut self) {
    // SAFETY: `self.scope` was opened on `self.env` and is closed in LIFO order.
    unsafe { sys::napi_close_handle_scope(self.env, self.scope) };
  }
}

/// The `transfer` member of an init dictionary: ArrayBuffers that the object
/// takes over. The object always copies its data, but the buffers are detached
/// as the spec asks, so that code does not rely on them staying usable.
///
/// Holds handles of the native call that read it.
pub(crate) struct TransferList(Vec<sys::napi_value>);

impl TransferList {
  pub(crate) fn convert(value: Unknown) -> Result<Self> {
    let buffers = sequence(value, |entry| match entry.is_arraybuffer()? {
      true => Ok(entry.raw()),
      false => Err(type_error("The provided value is not an ArrayBuffer.")),
    })?;
    Ok(Self(buffers))
  }

  /// Detaches every buffer, or throws a DataCloneError and detaches none: for a
  /// duplicate, a detached buffer, or one that Node.js does not let go of, such
  /// as the pool that small `Buffer`s share. Node-API can detach that pool, so
  /// this asks `structuredClone`, which knows better.
  ///
  /// Runs JS. Call it last, once the data is copied and nothing else can fail.
  pub(crate) fn detach(self, env: &Env) -> Result<()> {
    if self.0.is_empty() {
      return Ok(());
    }
    let raw_env = env.raw();
    let mut list = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_array_with_length(raw_env, self.0.len(), &mut list) })?;
    for (index, buffer) in self.0.iter().enumerate() {
      let key = env.create_string(index.to_string())?.raw();
      define_property(raw_env, list, key, *buffer)?;
    }
    let mut options = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_object(raw_env, &mut options) })?;
    let transfer_key = env.create_string("transfer")?.raw();
    define_property(raw_env, options, transfer_key, list)?;

    let clone = match intrinsics::get(raw_env, Intrinsic::StructuredClone) {
      Some(clone) => clone,
      None => {
        let clone: Unknown = env.get_global()?.get_named_property("structuredClone")?;
        if clone.get_type()? != ValueType::Function {
          return Err(failed("structuredClone is unavailable"));
        }
        clone.raw()
      }
    };
    let receiver = undefined(env);
    let args = [receiver, options];
    let mut result = ptr::null_mut();
    // Leaves any JS exception (such as DataCloneError) pending, so that env termination stays one.
    check_status!(unsafe {
      sys::napi_call_function(
        raw_env,
        receiver,
        clone,
        args.len(),
        args.as_ptr(),
        &mut result,
      )
    })?;
    Ok(())
  }
}

/// Defines an own data property without invoking setters on `Object.prototype` or `Array.prototype`.
fn define_property(
  env: sys::napi_env,
  object: sys::napi_value,
  key: sys::napi_value,
  value: sys::napi_value,
) -> Result<()> {
  let property = sys::napi_property_descriptor {
    utf8name: ptr::null(),
    name: key,
    method: None,
    getter: None,
    setter: None,
    value,
    attributes: sys::PropertyAttributes::writable
      | sys::PropertyAttributes::enumerable
      | sys::PropertyAttributes::configurable,
    data: ptr::null_mut(),
  };
  check_status!(unsafe { sys::napi_define_properties(env, object, 1, &property) })
}

fn create_uint8_view(
  env: sys::napi_env,
  buffer: sys::napi_value,
  byte_offset: usize,
  len: usize,
) -> Result<sys::napi_value> {
  construct_uint8_array(env, &[buffer, number(env, byte_offset)?, number(env, len)?])
}

fn number(env: sys::napi_env, value: usize) -> Result<sys::napi_value> {
  let mut number = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_double(env, value as f64, &mut number) })?;
  Ok(number)
}

/// Calls the constructor that was there at the load. That runs no code of the page, unless the page
/// had replaced it by then.
fn construct_uint8_array(
  env: sys::napi_env,
  arguments: &[sys::napi_value],
) -> Result<sys::napi_value> {
  let constructor = intrinsics::get(env, Intrinsic::Uint8Array)
    .ok_or_else(|| Error::from_reason("Uint8Array constructor intrinsic is unavailable"))?;
  let mut array = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_new_instance(
      env,
      constructor,
      arguments.len(),
      arguments.as_ptr(),
      &mut array,
    )
  })?;
  Ok(array)
}

/// Captures Uint8Array.prototype.set before page code can use the module.
/// Replacing the prototype property later cannot change the stored reference.
pub(crate) fn capture_typed_array_set(env: &Env) -> Result<()> {
  let raw_env = env.raw();
  let mut global = ptr::null_mut();
  check_status!(unsafe { sys::napi_get_global(raw_env, &mut global) })?;
  let mut constructor = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_get_named_property(raw_env, global, c"Uint8Array".as_ptr(), &mut constructor)
  })?;
  let mut prototype = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_get_named_property(raw_env, constructor, c"prototype".as_ptr(), &mut prototype)
  })?;
  let mut function = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_get_named_property(raw_env, prototype, c"set".as_ptr(), &mut function)
  })?;
  let mut value_type = 0;
  check_status!(unsafe { sys::napi_typeof(raw_env, function, &mut value_type) })?;
  if value_type != sys::ValueType::napi_function {
    return Err(Error::from_reason(
      "Uint8Array.prototype.set is not a function",
    ));
  }
  intrinsics::keep(env, Intrinsic::TypedArraySet, function)?;
  intrinsics::keep(env, Intrinsic::Uint8Array, constructor)
}

fn typed_array_set(
  env: sys::napi_env,
  target: sys::napi_value,
  source: sys::napi_value,
) -> Result<()> {
  let function = intrinsics::get(env, Intrinsic::TypedArraySet)
    .ok_or_else(|| Error::from_reason("TypedArray.set intrinsic is unavailable"))?;
  let mut result = ptr::null_mut();
  // Both arguments are fresh Uint8Arrays. The engine's function runs no code of the page for these,
  // but one that the page put in its place before the package was loaded can do anything with them.
  check_status!(unsafe {
    sys::napi_call_function(env, target, function, 1, &source, &mut result)
  })?;
  Ok(())
}

/// Bytes per element for a `napi_typedarray_type` (values fixed by the Node-API ABI).
///
/// `None` for a type this table does not know, including
/// [`TYPED_ARRAY_TYPE_NOT_REPORTED`].
fn typed_array_element_size(kind: sys::napi_typedarray_type) -> Option<usize> {
  Some(match kind {
    // Int8Array, Uint8Array, Uint8ClampedArray
    0..=2 => 1,
    // Int16Array, Uint16Array
    3 | 4 => 2,
    // Int32Array, Uint32Array, Float32Array
    5..=7 => 4,
    // Float64Array, BigInt64Array, BigUint64Array
    8..=10 => 8,
    // Float16Array, on engines that report it
    11 => 2,
    _ => return None,
  })
}

/// Starting value for the type out-parameter of `napi_get_typedarray_info`.
///
/// Runtimes older than the Node-API type of a TypedArray leave the
/// out-parameter untouched: Node.js before 24.13 for a `Float16Array` (and
/// Node.js 22 with `--js-float16array`). A starting value that is a real type
/// would then give the wrong element size, and so the wrong byte length.
const TYPED_ARRAY_TYPE_NOT_REPORTED: sys::napi_typedarray_type = -1;

const UNSUPPORTED_TYPED_ARRAY: &str =
  "Unsupported TypedArray type on this runtime; pass a Uint8Array or DataView over the same bytes";

/// Locates the bytes of `value` with engine calls.
///
/// Returns `Ok(None)` when `value` is not an ArrayBuffer, SharedArrayBuffer,
/// TypedArray or DataView. Never runs JS.
///
/// Throws a TypeError for a TypedArray whose type the runtime does not report
/// (see [`TYPED_ARRAY_TYPE_NOT_REPORTED`]): its byte length is unknown.
///
/// # Safety
///
/// `env` and `value` must be valid handles for the current native call.
pub(crate) unsafe fn inspect(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Result<Option<RawBufferSource>> {
  let mut is = false;
  check_status!(unsafe { sys::napi_is_typedarray(env, value, &mut is) })?;
  if is {
    let mut kind = TYPED_ARRAY_TYPE_NOT_REPORTED;
    let mut length = 0usize;
    let mut data = ptr::null_mut();
    let mut buffer = ptr::null_mut();
    let mut byte_offset = 0usize;
    // `data` already points at the first element (it includes byteOffset).
    check_status!(unsafe {
      sys::napi_get_typedarray_info(
        env,
        value,
        &mut kind,
        &mut length,
        &mut data,
        &mut buffer,
        &mut byte_offset,
      )
    })?;
    let Some(element_size) = typed_array_element_size(kind) else {
      return throw_type_error(&Env::from_raw(env), UNSUPPORTED_TYPED_ARRAY);
    };
    let len = length
      .checked_mul(element_size)
      .ok_or_else(|| Error::new(Status::InvalidArg, "TypedArray is too large"))?;
    return Ok(Some(RawBufferSource {
      env,
      data: data.cast(),
      len,
      byte_offset,
      buffer,
      kind: match kind {
        sys::TypedarrayType::uint8_array => BufferSourceKind::Uint8Array,
        sys::TypedarrayType::uint16_array => BufferSourceKind::Uint16Array,
        _ => BufferSourceKind::OtherTypedArray,
      },
      shared: is_shared_buffer(env, buffer)?,
    }));
  }

  check_status!(unsafe { sys::napi_is_dataview(env, value, &mut is) })?;
  if is {
    let mut len = 0usize;
    let mut data = ptr::null_mut();
    let mut buffer = ptr::null_mut();
    let mut byte_offset = 0usize;
    // Like the TypedArray case, `data` already includes byteOffset.
    check_status!(unsafe {
      sys::napi_get_dataview_info(
        env,
        value,
        &mut len,
        &mut data,
        &mut buffer,
        &mut byte_offset,
      )
    })?;
    return Ok(Some(RawBufferSource {
      env,
      data: data.cast(),
      len,
      byte_offset,
      buffer,
      kind: BufferSourceKind::DataView,
      shared: is_shared_buffer(env, buffer)?,
    }));
  }

  let mut value_type = 0;
  check_status!(unsafe { sys::napi_typeof(env, value, &mut value_type) })?;
  if value_type != sys::ValueType::napi_object {
    return Ok(None);
  }
  // An ArrayBuffer, or a SharedArrayBuffer on runtimes whose
  // napi_get_arraybuffer_info accepts one. Anything else fails the call
  // without running JS.
  let mut data = ptr::null_mut();
  let mut len = 0usize;
  let status = unsafe { sys::napi_get_arraybuffer_info(env, value, &mut data, &mut len) };
  if status != sys::Status::napi_ok {
    return Ok(None);
  }
  Ok(Some(RawBufferSource {
    env,
    data: data.cast(),
    len,
    byte_offset: 0,
    buffer: value,
    kind: BufferSourceKind::ArrayBuffer,
    shared: is_shared_buffer(env, value)?,
  }))
}

/// Node-API distinguishes SharedArrayBuffer from ArrayBuffer without running JS.
fn is_shared_buffer(env: sys::napi_env, buffer: sys::napi_value) -> Result<bool> {
  let mut is_array = false;
  check_status!(unsafe { sys::napi_is_arraybuffer(env, buffer, &mut is_array) })?;
  Ok(!is_array)
}

/// Whether `value` is a detached ArrayBuffer. False for anything else,
/// including a SharedArrayBuffer (which cannot be detached).
fn is_detached_array_buffer(env: sys::napi_env, value: sys::napi_value) -> Result<bool> {
  let mut detached = false;
  check_status!(unsafe { sys::napi_is_detached_arraybuffer(env, value, &mut detached) })?;
  Ok(detached)
}

/// Message for a value that is not an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView.
pub(crate) const NOT_A_BUFFER_SOURCE: &str =
  "must be an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView";

/// A `BufferSource` member. Only a handle: the getters of later members can change its bytes, so
/// `Dictionary` members are read first and copied after, as Chrome does it.
pub(crate) struct BufferSource<'env>(Unknown<'env>);

impl<'env> BufferSource<'env> {
  pub(crate) fn convert(value: Unknown<'env>) -> Result<Self> {
    let source = Self(value);
    source.locate()?;
    Ok(source)
  }

  /// The bytes, none when the buffer is detached.
  pub(crate) fn copy(&self) -> Result<Vec<u8>> {
    self.locate()?.to_vec()
  }

  /// The bytes of an encoded chunk, which must fit in a packet.
  pub(crate) fn copy_chunk(&self) -> Result<Vec<u8>> {
    let source = self.locate()?;
    if source.len() > MAX_DATA_SIZE {
      return Err(type_error(&format!(
        "data has {} bytes, a chunk can have {MAX_DATA_SIZE} at most",
        source.len()
      )));
    }
    source.to_vec()
  }

  /// The bytes of a config's description, which must not be detached.
  pub(crate) fn copy_description(&self) -> Result<Vec<u8>> {
    let source = self.locate()?;
    if source.is_detached()? {
      return Err(type_error("Invalid config, description is detached."));
    }
    source.to_vec()
  }

  /// Where the bytes are, until JS runs again.
  pub(crate) fn locate(&self) -> Result<RawBufferSource> {
    let source = unsafe { inspect(self.0.value().env, self.0.raw())? };
    source.ok_or_else(|| type_error(&format!("The provided value {NOT_A_BUFFER_SOURCE}")))
  }
}

/// Locates the destination of a `copyTo()` call with engine calls.
///
/// Throws a TypeError when it is not a BufferSource. The returned value must
/// be consumed before control returns to JS.
pub(crate) fn copy_to_destination(
  env: sys::napi_env,
  destination: &Unknown,
) -> Result<RawBufferSource> {
  match unsafe { inspect(env, destination.raw())? } {
    Some(raw) => Ok(raw),
    None => throw_type_error(
      &Env::from_raw(env),
      &format!("destination {NOT_A_BUFFER_SOURCE}"),
    ),
  }
}

/// `copyTo()` of an encoded chunk
pub(crate) fn copy_chunk_to(env: sys::napi_env, destination: &Unknown, data: &[u8]) -> Result<()> {
  let destination = copy_to_destination(env, destination)?;
  if destination.len() < data.len() {
    let message = format!(
      "destination is too small: need {} bytes, got {}",
      data.len(),
      destination.len()
    );
    return throw_type_error(&Env::from_raw(env), &message);
  }
  destination.write_from_slice(data)
}

/// Like [`inspect`], but accepts only a `Uint8Array` (this includes Node.js
/// `Buffer`) and fails with "Expected a Uint8Array" for anything else.
///
/// # Safety
///
/// `env` and `value` must be valid handles for the current native call.
pub(crate) unsafe fn inspect_uint8_array(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Result<RawBufferSource> {
  match unsafe { inspect(env, value)? } {
    Some(raw) if raw.kind() == BufferSourceKind::Uint8Array => Ok(raw),
    _ => Err(Error::new(Status::InvalidArg, "Expected a Uint8Array")),
  }
}

/// Like [`inspect`], but only for a `Uint16Array`. Its length is that of its bytes.
///
/// # Safety
///
/// `env` and `value` must be valid handles for the current native call.
pub(crate) unsafe fn inspect_uint16_array(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Result<RawBufferSource> {
  match unsafe { inspect(env, value)? } {
    Some(raw) if raw.kind() == BufferSourceKind::Uint16Array => Ok(raw),
    _ => Err(type_error("Expected a Uint16Array")),
  }
}

/// A `Uint8Array` argument or field whose bytes are copied into native
/// memory while the argument is converted, before any later getter or
/// callback can run. Use it instead of `Uint8Array` for any input that native
/// code reads after JS can run again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Uint8ArrayCopy(Vec<u8>);

#[cfg(test)]
impl From<Vec<u8>> for Uint8ArrayCopy {
  fn from(bytes: Vec<u8>) -> Self {
    Self(bytes)
  }
}

impl std::ops::Deref for Uint8ArrayCopy {
  type Target = [u8];

  fn deref(&self) -> &[u8] {
    &self.0
  }
}

impl TypeName for Uint8ArrayCopy {
  fn type_name() -> &'static str {
    "Uint8Array"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl ValidateNapiValue for Uint8ArrayCopy {}

impl FromNapiValue for Uint8ArrayCopy {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    Ok(Self(unsafe { inspect_uint8_array(env, value)? }.to_vec()?))
  }
}

impl ToNapiValue for Uint8ArrayCopy {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { NewUint8Array::to_napi_value(env, NewUint8Array::from(val.0)) }
  }
}

/// Bytes that JS gets as a `Uint8Array` of its own (see [`new_uint8_array`]).
#[derive(Debug, Clone, Default)]
pub struct NewUint8Array(Vec<u8>);

impl<T: Into<Vec<u8>>> From<T> for NewUint8Array {
  fn from(bytes: T) -> Self {
    Self(bytes.into())
  }
}

impl ToNapiValue for NewUint8Array {
  unsafe fn to_napi_value(env: sys::napi_env, Self(bytes): Self) -> Result<sys::napi_value> {
    let env = Env::from_raw(env);
    let array = uint8_array_of(&env, bytes.len(), |array| {
      array.copy_from_slice(&bytes);
      Ok(())
    });
    array.map(|array| array.raw())
  }
}

/// A `Uint8Array` of `length` bytes that `write` fills. `write` must not run JS. Code of the page can
/// run before that, so the caller holds no lock.
pub(crate) fn uint8_array_of(
  env: &Env,
  length: usize,
  write: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<Unknown<'_>> {
  let array = new_uint8_array(env.raw(), length)?;
  if length > 0 {
    // SAFETY: the new array has `length` zeroed bytes, and JS does not know it.
    write(unsafe { std::slice::from_raw_parts_mut(array.data, length) })?;
  }
  // SAFETY: a value of the current handle scope
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), array.value) })
}

/// A `Uint16Array` with a copy of `samples`, in V8 memory (see [`new_uint8_array`]).
pub(crate) fn uint16_array_of<'env>(env: &'env Env, samples: &[u16]) -> Result<Unknown<'env>> {
  let byte_len = samples
    .len()
    .checked_mul(2)
    .ok_or_else(|| native_range_error(env, "Uint16Array is too large"))?;
  // SAFETY: `u16` has no padding, `u8` has alignment 1, and `byte_len == samples.len() * 2`.
  let bytes = unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), byte_len) };
  let buffer = new_array_buffer(env.raw(), bytes)?;
  let mut array = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_create_typedarray(
      env.raw(),
      sys::TypedarrayType::uint16_array,
      samples.len(),
      buffer,
      0,
      &mut array,
    )
  })?;
  // SAFETY: a value of the current handle scope
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), array) })
}

/// An `ArrayBuffer` with a copy of `bytes` (see [`new_uint8_array`]).
pub(crate) fn new_array_buffer(env: sys::napi_env, bytes: &[u8]) -> Result<sys::napi_value> {
  let array = new_uint8_array(env, bytes.len())?;
  if !bytes.is_empty() {
    // SAFETY: the new array has as many bytes, and JS does not know it.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), array.data, bytes.len()) };
  }
  Ok(array.buffer)
}

struct NewArray {
  value: sys::napi_value,
  /// All of its `ArrayBuffer`
  buffer: sys::napi_value,
  /// Where its zeros are, until JS gets the array. Can be null for an empty one
  data: *mut u8,
}

/// Does `new Uint8Array(length)`, so its memory is that of V8. When there is none, V8 collects garbage
/// and tries again, and else throws a `RangeError`. It ends the process if it is to make an
/// `ArrayBuffer` through Node-API.
///
/// The memory cannot be ours, as in a `Uint8Array` or `ArrayBuffer` that napi-rs makes: Node.js
/// frees that when the env ends, but `ArrayBuffer.prototype.transfer()` and byte streams can move it
/// to a buffer of another thread before. napi-rs also loses it when Node-API does not take it, as
/// after `worker.terminate()`.
fn new_uint8_array(env: sys::napi_env, length: usize) -> Result<NewArray> {
  let value = construct_uint8_array(env, &[number(env, length)?])?;
  locate_array(env, value, length)?
    .ok_or_else(|| failed(format!("new Uint8Array({length}) did not make one")))
}

/// Where an array that we made is. None if it is no `Uint8Array` owning a non-shared `ArrayBuffer`
/// of `length` bytes at offset 0 (e.g. after functions that the page replaced).
fn locate_array(
  env: sys::napi_env,
  value: sys::napi_value,
  length: usize,
) -> Result<Option<NewArray>> {
  let (mut kind, mut found, mut byte_offset) = (TYPED_ARRAY_TYPE_NOT_REPORTED, 0, 0);
  let (mut data, mut buffer) = (ptr::null_mut(), ptr::null_mut());
  let status = unsafe {
    sys::napi_get_typedarray_info(
      env,
      value,
      &mut kind,
      &mut found,
      &mut data,
      &mut buffer,
      &mut byte_offset,
    )
  };
  if status != sys::Status::napi_ok
    || kind != sys::TypedarrayType::uint8_array
    || found != length
    || byte_offset != 0
    || (length > 0 && data.is_null())
  {
    return Ok(None);
  }
  if is_shared_buffer(env, buffer)? {
    return Ok(None);
  }
  let mut buffer_data = ptr::null_mut();
  let mut buffer_length = 0usize;
  let ab_status =
    unsafe { sys::napi_get_arraybuffer_info(env, buffer, &mut buffer_data, &mut buffer_length) };
  if ab_status != sys::Status::napi_ok || buffer_length != length {
    return Ok(None);
  }
  Ok(Some(NewArray {
    value,
    buffer,
    data: data.cast(),
  }))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn element_size_is_unknown_for_an_unreported_type() {
    // The sentinel must not be a real type, or an unreported TypedArray would
    // get that type's element size.
    assert_eq!(
      typed_array_element_size(TYPED_ARRAY_TYPE_NOT_REPORTED),
      None
    );
    assert_eq!(
      typed_array_element_size(sys::TypedarrayType::uint8_array),
      Some(1)
    );
    assert_eq!(typed_array_element_size(11), Some(2));
    assert_eq!(typed_array_element_size(12), None);
  }
}
