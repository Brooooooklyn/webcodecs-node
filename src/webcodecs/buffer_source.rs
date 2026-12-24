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
//! New buffers for JS come from here too, see [`new_array_buffer`].

use std::ops::Range;
use std::ptr;

use napi::bindgen_prelude::*;
use napi::{check_status, sys};

use super::error::{native_range_error, throw_type_error, type_error};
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

  /// Copies the bytes into native memory.
  pub(crate) fn to_vec(&self) -> Result<Vec<u8>> {
    self.read(|bytes| Ok(bytes.to_vec()))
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
    let mut native_buffer = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_arraybuffer(self.env, self.len, ptr::null_mut(), &mut native_buffer)
    })?;
    let target = create_uint8_view(self.env, native_buffer, 0, self.len)?;
    typed_array_set(self.env, target, source)?;

    // Locate the ordinary destination only after the engine copy. No worker
    // can access it, and no pointer is live across the intrinsic call.
    let mut data = ptr::null_mut();
    let mut len = 0usize;
    check_status!(unsafe {
      sys::napi_get_arraybuffer_info(self.env, native_buffer, &mut data, &mut len)
    })?;
    if len != self.len || data.is_null() {
      return Err(Error::new(
        Status::InvalidArg,
        "Shared buffer copy destination was detached",
      ));
    }
    // SAFETY: this is the ordinary ArrayBuffer created above, `len` is its
    // engine-reported size, and no JS runs until `read` returns.
    read(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) })
  }

  /// Copies native bytes into the destination without writing past them.
  pub(crate) fn write_from_slice(&self, source: &[u8]) -> Result<()> {
    assert!(source.len() <= self.len);
    if source.is_empty() {
      return Ok(());
    }
    if self.shared {
      let mut native_buffer = ptr::null_mut();
      let mut data = ptr::null_mut();
      check_status!(unsafe {
        sys::napi_create_arraybuffer(self.env, source.len(), &mut data, &mut native_buffer)
      })?;
      // SAFETY: the new ordinary ArrayBuffer has source.len() bytes, and no
      // JS runs between obtaining its pointer and initializing them.
      unsafe { ptr::copy_nonoverlapping(source.as_ptr(), data.cast::<u8>(), source.len()) };
      let native_source = create_uint8_view(self.env, native_buffer, 0, source.len())?;
      let target = create_uint8_view(self.env, self.buffer, self.byte_offset, source.len())?;
      return typed_array_set(self.env, target, native_source);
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
    let mut data = ptr::null_mut();
    let mut temporary = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_arraybuffer(self.env, len, &mut data, &mut temporary)
    })?;
    // SAFETY: a new ArrayBuffer holds `len` zeroed bytes, and no JS runs until
    // `write` returns.
    write(unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), len) })?;
    for range in ranges() {
      let source = create_uint8_view(self.env, temporary, range.start, range.len())?;
      let offset = self.byte_offset + range.start;
      let target = create_uint8_view(self.env, self.buffer, offset, range.len())?;
      typed_array_set(self.env, target, source)?;
    }
    Ok(())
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
    let mut list = env.create_array(self.0.len() as u32)?;
    for (index, buffer) in self.0.iter().enumerate() {
      list.set(index as u32, unsafe {
        Unknown::from_raw_unchecked(env.raw(), *buffer)
      })?;
    }
    let mut options = Object::new(env)?;
    options.set("transfer", list)?;
    let clone: Function<FnArgs<((), Object)>, Unknown> =
      env.get_global()?.get_named_property("structuredClone")?;
    // Unlike call(), apply() leaves an exception pending, so that the end of the env stays one.
    clone.apply((), ((), options).into()).map(drop)
  }
}

fn create_uint8_view(
  env: sys::napi_env,
  buffer: sys::napi_value,
  byte_offset: usize,
  len: usize,
) -> Result<sys::napi_value> {
  let constructor = intrinsics::get(env, Intrinsic::Uint8Array)
    .ok_or_else(|| Error::from_reason("Uint8Array constructor intrinsic is unavailable"))?;
  let mut offset = ptr::null_mut();
  let mut length = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_double(env, byte_offset as f64, &mut offset) })?;
  check_status!(unsafe { sys::napi_create_double(env, len as f64, &mut length) })?;
  let args = [buffer, offset, length];
  let mut view = ptr::null_mut();
  check_status!(unsafe {
    sys::napi_new_instance(env, constructor, args.len(), args.as_ptr(), &mut view)
  })?;
  Ok(view)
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
  // Both arguments are fresh Uint8Arrays. The intrinsic's typed-array source
  // path uses internal slots and does not read user properties or run user code.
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

/// Bytes that JS gets as a `Uint8Array` of its own (see [`new_array_buffer`]).
#[derive(Debug, Clone, Default)]
pub struct NewUint8Array(Vec<Vec<u8>>);

impl NewUint8Array {
  /// The bytes of all blocks, one after the other
  pub(crate) fn from_blocks(blocks: Vec<Vec<u8>>) -> Self {
    Self(blocks)
  }
}

impl<T: Into<Vec<u8>>> From<T> for NewUint8Array {
  fn from(bytes: T) -> Self {
    Self(vec![bytes.into()])
  }
}

impl ToNapiValue for NewUint8Array {
  unsafe fn to_napi_value(env: sys::napi_env, Self(blocks): Self) -> Result<sys::napi_value> {
    let length = blocks.iter().map(Vec::len).sum();
    let buffer = new_array_buffer(env, blocks)?;
    let mut array = ptr::null_mut();
    let kind = sys::TypedarrayType::uint8_array;
    check_status!(unsafe {
      sys::napi_create_typedarray(env, kind, length, buffer, 0, &mut array)
    })?;
    Ok(array)
  }
}

/// An `ArrayBuffer` with a copy of the bytes of all blocks, in memory of V8. Each block is freed as
/// soon as it is copied.
///
/// It cannot be memory of ours, as in a `Uint8Array` or `ArrayBuffer` that napi-rs makes: Node.js
/// frees that when the env ends, but `ArrayBuffer.prototype.transfer()` and byte streams can move it
/// to a buffer of another thread before. napi-rs also loses it when Node-API does not take it, as
/// after `worker.terminate()`.
pub(crate) fn new_array_buffer(
  env: sys::napi_env,
  blocks: Vec<Vec<u8>>,
) -> Result<sys::napi_value> {
  let length = blocks.iter().map(Vec::len).sum();
  // V8 ends the process when it does not get the memory, so ask for it first
  let mut memory = Vec::<u8>::new();
  if memory.try_reserve_exact(length).is_err() {
    let message = format!("No memory for {length} bytes");
    return Err(native_range_error(&Env::from_raw(env), &message));
  }
  // `black_box`, so that the compiler does not leave this out
  drop(std::hint::black_box(memory));
  let mut data = ptr::null_mut();
  let mut buffer = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_arraybuffer(env, length, &mut data, &mut buffer) })?;
  let mut data = data.cast::<u8>();
  for block in blocks.into_iter().filter(|block| !block.is_empty()) {
    // SAFETY: the new buffer has room for all blocks, and JS does not know it yet.
    unsafe {
      ptr::copy_nonoverlapping(block.as_ptr(), data, block.len());
      data = data.add(block.len());
    }
  }
  Ok(buffer)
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
