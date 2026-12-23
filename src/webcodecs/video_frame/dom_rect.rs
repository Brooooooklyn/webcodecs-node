//! DOMRectReadOnly and DOMRectInit of the Geometry Interfaces.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, check_new, dictionary_arguments, unrestricted_double,
};

/// DOMRectReadOnly - W3C WebCodecs spec compliant rect class
/// Used for codedRect and visibleRect properties
#[napi(js_name = "DOMRectReadOnly")]
#[derive(Debug, Clone)]
pub struct DOMRectReadOnly {
  pub(super) x: f64,
  pub(super) y: f64,
  pub(super) width: f64,
  pub(super) height: f64,
}

/// NaN-safe (min, max) of `origin` and `origin + extent` (Geometry Interfaces spec).
///
/// Uses plain comparisons instead of `f64::min`/`f64::max`: those return the
/// non-NaN operand, and their choice between -0.0 and +0.0 differs per CPU.
/// Ties keep `origin`, matching Chromium.
fn rect_edges(origin: f64, extent: f64) -> (f64, f64) {
  let end = origin + extent;
  // `end` is NaN whenever `origin` or `extent` is NaN, or for Infinity + -Infinity.
  if end.is_nan() {
    return (f64::NAN, f64::NAN);
  }
  let min = if end < origin { end } else { origin };
  let max = if origin < end { end } else { origin };
  (min, max)
}

/// Result of DOMRectReadOnly.toJSON()
#[napi(object, js_name = "DOMRectJSON")]
pub struct DOMRectJSON {
  pub x: f64,
  pub y: f64,
  pub width: f64,
  pub height: f64,
  pub top: f64,
  pub right: f64,
  pub bottom: f64,
  pub left: f64,
}

/// IDL order of the DOMRectReadOnly prototype members (napi-derive defines them alphabetically).
const DOM_RECT_READ_ONLY_MEMBERS: [&str; 10] = [
  "x",
  "y",
  "width",
  "height",
  "top",
  "right",
  "bottom",
  "left",
  "toJSON",
  "constructor",
];

/// Gives the exported DOMRectReadOnly class the shape Chrome's has: prototype members in IDL
/// order (what `for...in` and `Object.getOwnPropertyNames` list) and a `Symbol.toStringTag`
/// of "DOMRectReadOnly".
fn install_dom_rect_read_only_shape(env: &Env, exports: &Object) -> Result<()> {
  // The class is a function, which `get_named_property::<Object>` rejects.
  let class = exports
    .get_named_property::<Unknown>("DOMRectReadOnly")?
    .coerce_to_object()?;
  let prototype: Object = class.get_named_property("prototype")?;
  let global = env.get_global()?;
  let reflect: Object = global.get_named_property("Reflect")?;
  let get_descriptor: Function<FnArgs<(Object, &str)>, Unknown> =
    reflect.get_named_property("getOwnPropertyDescriptor")?;
  let delete_property: Function<FnArgs<(Object, &str)>, bool> =
    reflect.get_named_property("deleteProperty")?;
  let define_property: Function<FnArgs<(Object, Unknown, Unknown)>, bool> =
    reflect.get_named_property("defineProperty")?;
  // Delete and redefine each member in IDL order, so every member moves to the end in turn.
  for name in DOM_RECT_READ_ONLY_MEMBERS {
    let descriptor = get_descriptor.call((prototype, name).into())?;
    if descriptor.get_type()? == ValueType::Undefined {
      return Err(Error::new(
        Status::GenericFailure,
        format!("DOMRectReadOnly.prototype.{} is missing", name),
      ));
    }
    delete_property.call((prototype, name).into())?;
    let key = env.create_string(name)?.to_unknown();
    define_property.call((prototype, key, descriptor).into())?;
  }
  let to_string_tag: Unknown = global
    .get_named_property::<Unknown>("Symbol")?
    .coerce_to_object()?
    .get_named_property("toStringTag")?;
  let mut tag = Object::new(env)?;
  tag.set_named_property("value", "DOMRectReadOnly")?;
  tag.set_named_property("configurable", true)?;
  define_property.call((prototype, to_string_tag, tag.to_unknown()).into())?;
  Ok(())
}

/// [`install_dom_rect_read_only_shape`] for the load hook: a failure is logged and cleared, so
/// it does not make the module fail to load.
pub(crate) fn try_install_dom_rect_read_only_shape(env: &Env, exports: &Object) {
  if let Err(error) = install_dom_rect_read_only_shape(env, exports) {
    tracing::warn!(target: "webcodecs", error = %error, "DOMRectReadOnly shape not installed");
    let mut exception = std::ptr::null_mut();
    unsafe { napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception) };
  }
}

#[napi]
impl DOMRectReadOnly {
  /// Create a new DOMRectReadOnly
  ///
  /// Arguments convert like WebIDL `unrestricted double` (ToNumber), as in browsers.
  #[napi(
    catch_unwind,
    constructor,
    ts_args_type = "x?: number | undefined | null, y?: number | undefined | null, width?: number | undefined | null, height?: number | undefined | null"
  )]
  pub fn new(
    env: Env,
    this: This,
    x: Unknown,
    y: Unknown,
    width: Unknown,
    height: Unknown,
  ) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    let number = |value: Unknown| match value.get_type()? {
      ValueType::Undefined => Ok(0.0),
      _ => unrestricted_double(value),
    };
    Ok(DOMRectReadOnly {
      x: number(x)?,
      y: number(y)?,
      width: number(width)?,
      height: number(height)?,
    })
  }

  /// Create a DOMRectReadOnly from a DOMRectInit dictionary (Geometry Interfaces `fromRect`)
  #[napi(
    catch_unwind,
    js_name = "fromRect",
    ts_args_type = "other?: DOMRectInit"
  )]
  pub fn from_rect(other: DOMRectInit) -> DOMRectReadOnly {
    let (x, y, width, height) = other.values();
    DOMRectReadOnly {
      x,
      y,
      width,
      height,
    }
  }

  /// X coordinate
  #[napi(catch_unwind, getter)]
  pub fn x(&self) -> f64 {
    self.x
  }

  /// Y coordinate
  #[napi(catch_unwind, getter)]
  pub fn y(&self) -> f64 {
    self.y
  }

  /// Width
  #[napi(catch_unwind, getter)]
  pub fn width(&self) -> f64 {
    self.width
  }

  /// Height
  #[napi(catch_unwind, getter)]
  pub fn height(&self) -> f64 {
    self.height
  }

  /// Top edge: min(y, y + height), NaN if either is NaN
  #[napi(catch_unwind, getter)]
  pub fn top(&self) -> f64 {
    rect_edges(self.y, self.height).0
  }

  /// Right edge: max(x, x + width), NaN if either is NaN
  #[napi(catch_unwind, getter)]
  pub fn right(&self) -> f64 {
    rect_edges(self.x, self.width).1
  }

  /// Bottom edge: max(y, y + height), NaN if either is NaN
  #[napi(catch_unwind, getter)]
  pub fn bottom(&self) -> f64 {
    rect_edges(self.y, self.height).1
  }

  /// Left edge: min(x, x + width), NaN if either is NaN
  #[napi(catch_unwind, getter)]
  pub fn left(&self) -> f64 {
    rect_edges(self.x, self.width).0
  }

  /// Convert to JSON (W3C spec uses toJSON)
  #[napi(catch_unwind, js_name = "toJSON")]
  pub fn to_json(&self) -> DOMRectJSON {
    DOMRectJSON {
      x: self.x,
      y: self.y,
      width: self.width,
      height: self.height,
      top: self.top(),
      right: self.right(),
      bottom: self.bottom(),
      left: self.left(),
    }
  }
}

/// DOMRectInit for specifying regions
#[napi(object, object_from_js = false, js_name = "DOMRectInit")]
#[derive(Debug, Clone)]
pub struct DOMRectInit {
  pub x: Option<f64>,
  pub y: Option<f64>,
  pub width: Option<f64>,
  pub height: Option<f64>,
}

impl DOMRectInit {
  /// (x, y, width, height). A missing member is 0.
  pub(super) fn values(&self) -> (f64, f64, f64, f64) {
    let [x, y, width, height] =
      [self.x, self.y, self.width, self.height].map(Option::unwrap_or_default);
    (x, y, width, height)
  }
}

impl FromDictionary<'_> for DOMRectInit {
  const NAME: &'static str = "DOMRectInit";

  fn read(rect: &Dictionary) -> Result<Self> {
    let height = rect.get("height", unrestricted_double)?;
    let width = rect.get("width", unrestricted_double)?;
    let x = rect.get("x", unrestricted_double)?;
    let y = rect.get("y", unrestricted_double)?;
    Ok(Self {
      x,
      y,
      width,
      height,
    })
  }
}

dictionary_arguments!(DOMRectInit);

/// Rectangle for specifying a region
#[napi(object)]
#[expect(dead_code, reason = "only a type for index.d.ts")]
pub struct VideoFrameRect {
  pub x: u32,
  pub y: u32,
  pub width: u32,
  pub height: u32,
}
