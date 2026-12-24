//! Conversion of JS values as WebIDL defines it and Chrome does it: every argument and dictionary
//! of the API goes through here.
//!
//! An `Err` of these functions is a pending JS exception, one that a getter or `valueOf` threw, or a
//! reason that starts with "TypeError:". [`argument`] throws it, [`promise`] rejects with it.

use std::cell::RefCell;
use std::collections::HashMap;

use napi::bindgen_prelude::*;

use super::error::{
  dom_exception_for_rejection, native_type_error, take_pending_exception, throw_as_native_error,
  type_error, undefined, unless_env_ends,
};

/// A dictionary argument or member. Chrome reads the members once each and in alphabetical order,
/// so do the same: getters can tell.
pub(crate) struct Dictionary<'env> {
  env: napi::sys::napi_env,
  name: &'static str,
  /// None for undefined and null, which are a dictionary without members
  object: Option<Object<'env>>,
}

impl<'env> Dictionary<'env> {
  pub(crate) fn new(value: Unknown<'env>, name: &'static str) -> Result<Self> {
    let env = value.value().env;
    let object = match value.get_type()? {
      ValueType::Undefined | ValueType::Null => None,
      ValueType::Object | ValueType::Function => Some(Object::from_raw(env, value.raw())),
      _ => {
        return Err(type_error(&format!(
          "The provided value is not of type '{name}'."
        )));
      }
    };
    Ok(Self { env, name, object })
  }

  pub(crate) fn env(&self) -> Env {
    Env::from_raw(self.env)
  }

  /// A member through `convert`, or None when it is undefined.
  pub(crate) fn get<T>(
    &self,
    member: &str,
    convert: impl FnOnce(Unknown<'env>) -> Result<T>,
  ) -> Result<Option<T>> {
    let Some(object) = &self.object else {
      return Ok(None);
    };
    let value: Unknown = object.get_named_property(member)?;
    if value.get_type()? == ValueType::Undefined {
      return Ok(None);
    }
    convert(value)
      .map(Some)
      .map_err(|error| match error.reason.strip_prefix("TypeError: ") {
        Some(message) => self.member_error(member, message),
        None => error,
      })
  }

  /// A required member.
  pub(crate) fn require<T>(
    &self,
    member: &str,
    convert: impl FnOnce(Unknown<'env>) -> Result<T>,
  ) -> Result<T> {
    let value = self.get(member, convert)?;
    value.ok_or_else(|| self.member_error(member, "Required member is undefined."))
  }

  /// In Chrome's words.
  fn member_error(&self, member: &str, message: &str) -> Error {
    type_error(&format!(
      "Failed to read the '{member}' property from '{}': {message}",
      self.name
    ))
  }
}

/// A type that a JS object is converted to.
pub(crate) trait FromDictionary<'env>: Sized {
  const NAME: &'static str;

  fn read(dictionary: &Dictionary<'env>) -> Result<Self>;

  fn convert(value: Unknown<'env>) -> Result<Self> {
    Self::read(&Dictionary::new(value, Self::NAME)?)
  }
}

/// A dictionary argument of a function that napi-rs calls. Throws.
pub(crate) unsafe fn argument<'env, T: FromDictionary<'env>>(
  env: napi::sys::napi_env,
  value: napi::sys::napi_value,
) -> Result<T> {
  let value = unsafe { Unknown::from_raw_unchecked(env, value) };
  T::convert(value).map_err(|error| throw_as_native_error(&Env::from_raw(env), error))
}

/// Lets napi-rs convert the arguments of these types.
macro_rules! dictionary_arguments {
  ($($name:ty),*) => {
    $(impl ::napi::bindgen_prelude::FromNapiValue for $name {
      unsafe fn from_napi_value(
        env: ::napi::sys::napi_env,
        value: ::napi::sys::napi_value,
      ) -> ::napi::Result<Self> {
        unsafe { $crate::webcodecs::webidl::argument(env, value) }
      }
    })*
  };
}
pub(crate) use dictionary_arguments;

/// The type's name without its path
fn class_name<T>() -> &'static str {
  let path = std::any::type_name::<T>();
  path.rsplit("::").next().unwrap_or(path)
}

/// For the constructor of `T`: a TypeError if it was called without `new`, which Node-API allows.
/// With `new`, `this` is an object of `T` or a class that extends it, and has no native part yet.
///
/// Can run JS, which may give the class a `Symbol.hasInstance`. Look up buffers after it.
pub(crate) fn check_new<T: JavaScriptClassExt>(env: &Env, this: &This) -> Result<()> {
  let mut native = std::ptr::null_mut();
  let is_new = unsafe { napi::sys::napi_unwrap(env.raw(), this.raw(), &mut native) }
    != napi::sys::Status::napi_ok;
  if is_new && T::instance_of(env, this)? {
    return Ok(());
  }
  let message = format!(
    "Class constructor {} cannot be invoked without 'new'",
    class_name::<T>()
  );
  Err(throw_as_native_error(env, type_error(&message)))
}

/// For the constructor of a class whose objects only the module makes. (napi-rs throws an Error that
/// is no TypeError for a class without a constructor.)
pub(crate) fn illegal_constructor(env: &Env) -> Error {
  throw_as_native_error(env, type_error("Illegal constructor"))
}

/// An argument that is an object of the class `T`. Another value is a TypeError, where napi-rs
/// throws an Error for `&T`.
pub struct Instance<'env, T: 'env>(pub(super) ClassInstance<'env, T>);

impl<'env, T: MaybeTypeTag> Instance<'env, T> {
  pub(crate) fn convert(value: Unknown<'env>) -> Result<Self> {
    match unsafe { ClassInstance::from_napi_value(value.value().env, value.raw()) } {
      Ok(instance) => Ok(Self(instance)),
      Err(_) => Err(type_error(&format!(
        "The provided value is not of type '{}'.",
        class_name::<T>()
      ))),
    }
  }
}

impl<T: MaybeTypeTag> FromNapiValue for Instance<'_, T> {
  unsafe fn from_napi_value(
    env: napi::sys::napi_env,
    value: napi::sys::napi_value,
  ) -> Result<Self> {
    let value = unsafe { Unknown::from_raw_unchecked(env, value) };
    Self::convert(value).map_err(|error| throw_as_native_error(&Env::from_raw(env), error))
  }
}

impl<T> std::ops::Deref for Instance<'_, T> {
  type Target = T;

  fn deref(&self) -> &T {
    &self.0
  }
}

/// Arguments of a primitive type, for napi-rs to convert: its own numbers are modulo 2^32, and
/// another type is an Error to it.
macro_rules! primitive_arguments {
  ($($(#[$doc:meta])* $name:ident($type:ty) = $convert:expr;)*) => {
    $($(#[$doc])*
    pub struct $name(pub $type);

    impl FromNapiValue for $name {
      unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
      ) -> Result<Self> {
        let value = unsafe { Unknown::from_raw_unchecked(env, value) };
        let converted: Result<$type> = $convert(value);
        converted
          .map(Self)
          .map_err(|error| throw_as_native_error(&Env::from_raw(env), error))
      }
    })*
  };
}

primitive_arguments! {
  /// `[EnforceRange] unsigned long`
  UnsignedLong(u32) = enforced_unsigned_long;
  /// `[EnforceRange] long long`
  LongLong(i64) = enforced_long_long;
  /// `DOMString`
  DomString(String) = string;
  /// A string, and nothing that could be converted to one
  StrictString(String) = |value: Unknown| match value.get_type()? {
    ValueType::String => string(value),
    _ => Err(type_error("The provided value is not a string.")),
  };
}

/// The body of a method that returns a promise. All its errors reject the promise, also those of
/// converting its arguments.
pub(crate) fn promise<'env, T: ToNapiValue>(
  env: &'env Env,
  body: impl FnOnce() -> Result<PromiseRaw<'env, T>>,
) -> Result<PromiseRaw<'env, T>> {
  let promise = body().or_else(|error| rejected(env, error));
  no_promise_when_env_ends(env, promise)
}

/// A method that made no promise because its env ends returns undefined, see [`unless_env_ends`].
pub(crate) fn no_promise_when_env_ends<'env, T>(
  env: &'env Env,
  promise: Result<PromiseRaw<'env, T>>,
) -> Result<PromiseRaw<'env, T>> {
  unless_env_ends(env, promise, || PromiseRaw::new(env.raw(), undefined(env)))
}

fn rejected<T>(env: &Env, error: Error) -> Result<PromiseRaw<'_, T>> {
  let rejection = match take_pending_exception(env)? {
    Some(exception) => exception,
    None => match error.reason.strip_prefix("TypeError:") {
      Some(message) => native_type_error(env, message.trim_start())?,
      // Page code can break the global DOMException; that still rejects, never throws.
      None => dom_exception_for_rejection(env, error)?,
    },
  };
  let promise = PromiseRaw::<Unknown>::reject(env, rejection)?;
  Ok(PromiseRaw::new(env.raw(), promise.raw()))
}

/// Sets a member of a dictionary for JS, which is left out when it has no value.
pub(crate) fn set_member<T: ToNapiValue>(
  dictionary: &mut Object,
  name: &str,
  value: Option<T>,
) -> Result<()> {
  value.map_or(Ok(()), |value| dictionary.set(name, value))
}

/// `T?`: null is a value of its own.
pub(crate) fn nullable<'env, T>(
  convert: impl FnOnce(Unknown<'env>) -> Result<T>,
) -> impl FnOnce(Unknown<'env>) -> Result<Option<T>> {
  |value| match value.get_type()? {
    ValueType::Null => Ok(None),
    _ => convert(value).map(Some),
  }
}

pub(crate) fn boolean(value: Unknown) -> Result<bool> {
  value.coerce_to_bool()
}

/// `DOMString`
pub(crate) fn string(value: Unknown) -> Result<String> {
  value.coerce_to_string()?.into_utf8()?.into_owned()
}

/// An enum, which is a napi `string_enum`.
pub(crate) fn enumeration<T: FromNapiValue>(value: Unknown) -> Result<T> {
  let string = value.coerce_to_string()?;
  match unsafe { T::from_napi_value(string.value().env, string.raw()) } {
    Ok(value) => Ok(value),
    Err(_) => Err(type_error(&format!(
      "The provided value '{}' is not a valid enum value of type {}.",
      string.into_utf8()?.into_owned()?,
      class_name::<T>()
    ))),
  }
}

/// `unrestricted double`
pub(crate) fn unrestricted_double(value: Unknown) -> Result<f64> {
  value.coerce_to_number()?.get_double()
}

/// `double`
pub(crate) fn double(value: Unknown) -> Result<f64> {
  finite(unrestricted_double(value)?)
}

/// `float`
pub(crate) fn float(value: Unknown) -> Result<f64> {
  finite(f64::from(unrestricted_double(value)? as f32))
}

fn finite(value: f64) -> Result<f64> {
  if value.is_finite() {
    Ok(value)
  } else {
    Err(type_error("The provided double value is non-finite."))
  }
}

/// `unsigned long`: any number, modulo 2^32
pub(crate) fn unsigned_long(value: Unknown) -> Result<u32> {
  Ok(to_unsigned_long(unrestricted_double(value)?))
}

/// `unsigned short`: any number, modulo 2^16
pub(crate) fn unsigned_short(value: Unknown) -> Result<u16> {
  Ok(to_unsigned_long(unrestricted_double(value)?) as u16)
}

fn to_unsigned_long(value: f64) -> u32 {
  if !value.is_finite() {
    return 0;
  }
  // Exact: `%` on f64 is exact, and the result is an integer in [0, 2^32).
  value.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// `[EnforceRange] unsigned long`
pub(crate) fn enforced_unsigned_long(value: Unknown) -> Result<u32> {
  let number = unrestricted_double(value)?;
  Ok(enforce_range(number, 0, i64::from(u32::MAX), "unsigned long")? as u32)
}

/// `[EnforceRange] unsigned long long`
pub(crate) fn enforced_unsigned_long_long(value: Unknown) -> Result<i64> {
  let number = unrestricted_double(value)?;
  enforce_range(number, 0, MAX_SAFE_INTEGER, "unsigned long long")
}

/// `[EnforceRange] long long`
pub(crate) fn enforced_long_long(value: Unknown) -> Result<i64> {
  let number = unrestricted_double(value)?;
  enforce_range(number, -MAX_SAFE_INTEGER, MAX_SAFE_INTEGER, "long long")
}

/// The limit of the 64 bit types under `[EnforceRange]`: a larger number may stand for another one.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// Drops the fraction. `min` and `max` are safe integers.
fn enforce_range(value: f64, min: i64, max: i64, name: &str) -> Result<i64> {
  let problem = if value.is_nan() {
    format!("Value is not of type '{name}'.")
  } else if value.is_infinite() {
    format!("Value is infinite and not of type '{name}'.")
  } else if !(min as f64..=max as f64).contains(&value.trunc()) {
    format!("Value is outside the '{name}' value range.")
  } else {
    return Ok(value as i64);
  };
  Err(type_error(&problem))
}

/// `sequence<T>`, converted the way Chrome 155 does it:
/// - A JS Array (not a Proxy) is read by index, and its `length` is read again before each entry.
///   Like Chrome's fast path (WebIDL itself would iterate), its `@@iterator` and the array
///   iterator's `next` are not used, even when page code replaced them.
/// - Any other object goes through its `@@iterator`. Chrome reads each step's `value` before its
///   `done`, converts the entry before the next step, and does not call `return()` when an entry
///   fails.
///
/// A non-object, or an object without a callable `@@iterator`, is a TypeError. An exception from
/// the iterator or from an entry stays pending.
pub(crate) fn sequence<'env, T>(
  value: Unknown<'env>,
  convert: impl Fn(Unknown<'env>) -> Result<T>,
) -> Result<Vec<T>> {
  if !is_js_object(&value)? {
    return Err(type_error(
      "The provided value cannot be converted to a sequence.",
    ));
  }
  let env = value.value().env;
  let object = Object::from_raw(env, value.raw());
  let mut entries = Vec::new();
  if value.is_array()? {
    let mut index = 0;
    while index < object.get_array_length_unchecked()? {
      entries.push(convert(object.get_element::<Unknown>(index)?)?);
      index += 1;
    }
    return Ok(entries);
  }

  let method: Unknown = object.get_property(iterator_symbol(env)?)?;
  match method.get_type()? {
    ValueType::Function => {}
    ValueType::Undefined | ValueType::Null => {
      return Err(type_error(
        "The object must have a callable @@iterator property.",
      ));
    }
    _ => return Err(type_error("@@iterator must be a callable.")),
  }
  let iterator = call_with_no_arguments(env, value.raw(), method.raw())?;
  if !is_js_object(&iterator)? {
    return Err(type_error("Iterator object must be an object."));
  }
  let next: Unknown = Object::from_raw(env, iterator.raw()).get_named_property("next")?;
  if next.get_type()? != ValueType::Function {
    return Err(type_error("Expected next() function on iterator."));
  }
  loop {
    let result = call_with_no_arguments(env, iterator.raw(), next.raw())?;
    if !is_js_object(&result)? {
      return Err(type_error("Expected iterator.next() to return an Object."));
    }
    let result = Object::from_raw(env, result.raw());
    let entry: Unknown = result.get_named_property("value")?;
    let done: Unknown = result.get_named_property("done")?;
    if done.coerce_to_bool()? {
      return Ok(entries);
    }
    entries.push(convert(entry)?);
  }
}

/// Whether a union of a dictionary and a boolean takes `value` as a dictionary.
pub(crate) fn is_dictionary(value: &Unknown) -> Result<bool> {
  let undefined_or_null = matches!(value.get_type()?, ValueType::Undefined | ValueType::Null);
  Ok(undefined_or_null || is_js_object(value)?)
}

/// Whether `value` is an ECMAScript Object (a function is one).
fn is_js_object(value: &Unknown) -> Result<bool> {
  Ok(matches!(
    value.get_type()?,
    ValueType::Object | ValueType::Function
  ))
}

/// `function.call(this)`. A JS exception stays pending.
fn call_with_no_arguments<'env>(
  env: napi::sys::napi_env,
  this: napi::sys::napi_value,
  function: napi::sys::napi_value,
) -> Result<Unknown<'env>> {
  let mut result = std::ptr::null_mut();
  napi::check_status!(unsafe {
    napi::sys::napi_call_function(env, this, function, 0, std::ptr::null(), &mut result)
  })?;
  Ok(unsafe { Unknown::from_raw_unchecked(env, result) })
}

thread_local! {
  // The `Symbol.iterator` refs of the envs on this thread, by env pointer. Each env's one cleanup
  // hook removes its entry before the env goes away, so a reused pointer never finds a stale ref.
  static ITERATOR_SYMBOLS: RefCell<HashMap<usize, napi::sys::napi_ref>> =
    RefCell::new(HashMap::new());
}

/// Captures `Symbol.iterator` of `env`, once per env.
pub(super) fn capture_iterator_symbol(env: &Env) -> Result<()> {
  use napi::sys;
  let key = env.raw() as usize;
  if ITERATOR_SYMBOLS.with(|symbols| symbols.borrow().contains_key(&key)) {
    return Ok(());
  }
  let env = env.raw();
  let mut global = std::ptr::null_mut();
  napi::check_status!(unsafe { sys::napi_get_global(env, &mut global) })?;
  let mut symbol = std::ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_get_named_property(env, global, c"Symbol".as_ptr(), &mut symbol)
  })?;
  let mut kind = 0;
  napi::check_status!(unsafe { sys::napi_typeof(env, symbol, &mut kind) })?;
  let mut reference = std::ptr::null_mut();
  if kind == sys::ValueType::napi_function {
    let mut iterator = std::ptr::null_mut();
    napi::check_status!(unsafe {
      sys::napi_get_named_property(env, symbol, c"iterator".as_ptr(), &mut iterator)
    })?;
    napi::check_status!(unsafe { sys::napi_typeof(env, iterator, &mut kind) })?;
    if kind == sys::ValueType::napi_symbol {
      napi::check_status!(unsafe { sys::napi_create_reference(env, iterator, 1, &mut reference) })?;
    }
  }
  unsafe extern "C" fn forget(env: *mut std::ffi::c_void) {
    let _ = ITERATOR_SYMBOLS.try_with(|symbols| {
      symbols.borrow_mut().remove(&(env as usize));
    });
  }
  // Node deletes the references of an env when it tears the env down.
  if let Err(error) =
    napi::check_status!(unsafe { sys::napi_add_env_cleanup_hook(env, Some(forget), env.cast()) })
  {
    if !reference.is_null() {
      unsafe { sys::napi_delete_reference(env, reference) };
    }
    return Err(error);
  }
  ITERATOR_SYMBOLS.with(|symbols| symbols.borrow_mut().insert(key, reference));
  Ok(())
}

/// The `Symbol.iterator` captured for `env`.
fn iterator_symbol<'env>(env: napi::sys::napi_env) -> Result<Unknown<'env>> {
  let key = env as usize;
  let reference = match ITERATOR_SYMBOLS.with(|symbols| symbols.borrow().get(&key).copied()) {
    Some(reference) => reference,
    // The load hook runs for every env, so this is only a fallback.
    None => {
      capture_iterator_symbol(&Env::from_raw(env))?;
      ITERATOR_SYMBOLS
        .with(|symbols| symbols.borrow().get(&key).copied())
        .ok_or_else(|| Error::from_reason("Symbol.iterator missing"))?
    }
  };
  if reference.is_null() {
    return Err(Error::from_reason(
      "Symbol.iterator was not a symbol when the module loaded",
    ));
  }
  let mut symbol = std::ptr::null_mut();
  napi::check_status!(unsafe { napi::sys::napi_get_reference_value(env, reference, &mut symbol) })?;
  Ok(unsafe { Unknown::from_raw_unchecked(env, symbol) })
}

#[cfg(test)]
mod tests {
  use super::{MAX_SAFE_INTEGER, enforce_range, to_unsigned_long};

  #[test]
  fn enforce_range_truncates_or_rejects() {
    let u32_max = i64::from(u32::MAX);
    for (value, max, expected) in [
      (16.7, u32_max, Some(16)),
      (-0.5, u32_max, Some(0)),
      (4_294_967_295.5, u32_max, Some(4_294_967_295)),
      (-1.0, u32_max, None),
      (4_294_967_296.0, u32_max, None),
      (f64::NAN, u32_max, None),
      (f64::INFINITY, u32_max, None),
      (f64::NEG_INFINITY, u32_max, None),
      (
        9_007_199_254_740_991.0,
        MAX_SAFE_INTEGER,
        Some(MAX_SAFE_INTEGER),
      ),
      (9_007_199_254_740_992.0, MAX_SAFE_INTEGER, None),
    ] {
      assert_eq!(enforce_range(value, 0, max, "").ok(), expected, "{value}");
    }
    let least = enforce_range(-9_007_199_254_740_991.0, -MAX_SAFE_INTEGER, 0, "");
    assert_eq!(least.ok(), Some(-MAX_SAFE_INTEGER));
  }

  #[test]
  fn to_unsigned_long_matches_to_uint32() {
    // [input, ToUint32(input)]; the large values are what Chrome 155 echoes for
    // VideoDecoderConfig.rotation.
    let cases: [(f64, u32); 15] = [
      (0.0, 0),
      (-0.0, 0),
      (90.0, 90),
      (44.9, 44),
      (-0.5, 0),
      (-90.0, 4_294_967_206),
      (-315.0, 4_294_966_981),
      (4_294_967_295.0, 4_294_967_295),
      (4_294_967_296.0 + 90.0, 90),
      (-4_294_967_296.0, 0),
      (1e20, 1_661_992_960),
      (-1e20, 2_632_974_336),
      (f64::NAN, 0),
      (f64::INFINITY, 0),
      (f64::NEG_INFINITY, 0),
    ];
    for (input, expected) in cases {
      assert_eq!(to_unsigned_long(input), expected, "ToUint32({input})");
    }
  }
}
