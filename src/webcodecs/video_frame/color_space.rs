//! VideoColorSpace, and the tags of FFmpeg behind it.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::codec::Frame;
use crate::ffi::{AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic};
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, dictionary_arguments, enumeration, nullable,
};

/// Video color primaries (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoColorPrimaries {
  /// BT.709 / sRGB primaries
  #[napi(value = "bt709")]
  Bt709,
  /// BT.470 BG (PAL)
  #[napi(value = "bt470bg")]
  Bt470bg,
  /// SMPTE 170M (NTSC)
  #[napi(value = "smpte170m")]
  Smpte170m,
  /// BT.2020 (UHD)
  #[napi(value = "bt2020")]
  Bt2020,
  /// SMPTE 432 (DCI-P3)
  #[napi(value = "smpte432")]
  Smpte432,
}

/// Video transfer characteristics (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTransferCharacteristics {
  /// BT.709 transfer
  #[napi(value = "bt709")]
  Bt709,
  /// SMPTE 170M transfer
  #[napi(value = "smpte170m")]
  Smpte170m,
  /// IEC 61966-2-1 (sRGB) - technical name
  #[napi(value = "iec61966-2-1")]
  Iec6196621,
  /// sRGB transfer (alias for iec61966-2-1)
  #[napi(value = "srgb")]
  Srgb,
  /// Linear transfer
  #[napi(value = "linear")]
  Linear,
  /// Perceptual Quantizer (HDR)
  #[napi(value = "pq")]
  Pq,
  /// Hybrid Log-Gamma (HDR)
  #[napi(value = "hlg")]
  Hlg,
}

/// Video matrix coefficients (W3C WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoMatrixCoefficients {
  /// RGB (identity matrix)
  #[napi(value = "rgb")]
  Rgb,
  /// BT.709
  #[napi(value = "bt709")]
  Bt709,
  /// BT.470 BG
  #[napi(value = "bt470bg")]
  Bt470bg,
  /// SMPTE 170M
  #[napi(value = "smpte170m")]
  Smpte170m,
  /// BT.2020 non-constant luminance
  #[napi(value = "bt2020-ncl")]
  Bt2020Ncl,
}

/// VideoColorSpaceInit for constructing VideoColorSpace
#[derive(Debug, Clone, Default)]
pub struct VideoColorSpaceInit {
  /// Color primaries
  pub primaries: Option<VideoColorPrimaries>,
  /// Transfer characteristics
  pub transfer: Option<VideoTransferCharacteristics>,
  /// Matrix coefficients
  pub matrix: Option<VideoMatrixCoefficients>,
  /// Full range flag
  pub full_range: Option<bool>,
}

impl FromDictionary<'_> for VideoColorSpaceInit {
  const NAME: &'static str = "VideoColorSpaceInit";

  fn read(init: &Dictionary) -> Result<Self> {
    let full_range = init.get("fullRange", nullable(boolean))?.flatten();
    let matrix = init.get("matrix", nullable(enumeration))?.flatten();
    let primaries = init.get("primaries", nullable(enumeration))?.flatten();
    let transfer = init.get("transfer", nullable(enumeration))?.flatten();
    Ok(Self {
      primaries,
      transfer,
      matrix,
      full_range,
    })
  }
}

dictionary_arguments!(VideoColorSpaceInit);

impl ToNapiValue for VideoColorSpaceInit {
  unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
    use napi::sys;

    // Create empty object
    let mut raw_obj: sys::napi_value = std::ptr::null_mut();
    let status = unsafe { sys::napi_create_object(env, &mut raw_obj) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(
        Status::GenericFailure,
        "Failed to create object",
      ));
    }

    let mut obj = unsafe { Object::from_napi_value(env, raw_obj)? };

    // The members of the WebIDL dictionary default to null, so an unknown one is null, not absent.
    obj.set("primaries", val.primaries)?;
    obj.set("transfer", val.transfer)?;
    obj.set("matrix", val.matrix)?;
    obj.set("fullRange", val.full_range)?;

    Ok(raw_obj)
  }
}

/// Video color space parameters (WebCodecs spec) - as a class per spec
#[napi]
#[derive(Debug, Clone, Default)]
pub struct VideoColorSpace {
  primaries: Option<VideoColorPrimaries>,
  transfer: Option<VideoTransferCharacteristics>,
  matrix: Option<VideoMatrixCoefficients>,
  full_range: Option<bool>,
}

#[napi]
impl VideoColorSpace {
  /// Create a new VideoColorSpace
  #[napi(constructor)]
  pub fn new(init: Option<VideoColorSpaceInit>) -> Self {
    match init {
      Some(init) => VideoColorSpace {
        primaries: init.primaries,
        transfer: init.transfer,
        matrix: init.matrix,
        full_range: init.full_range,
      },
      None => VideoColorSpace::default(),
    }
  }

  /// Create VideoColorSpace from individual components (internal use)
  pub fn from_components(
    primaries: Option<VideoColorPrimaries>,
    transfer: Option<VideoTransferCharacteristics>,
    matrix: Option<VideoMatrixCoefficients>,
    full_range: Option<bool>,
  ) -> Self {
    Self {
      primaries,
      transfer,
      matrix,
      full_range,
    }
  }

  /// https://w3c.github.io/webcodecs/#srgb-color-space
  pub(super) fn srgb() -> Self {
    Self::from_components(
      Some(VideoColorPrimaries::Bt709),
      Some(VideoTransferCharacteristics::Iec6196621),
      Some(VideoMatrixCoefficients::Rgb),
      Some(true),
    )
  }

  /// https://w3c.github.io/webcodecs/#rec709-color-space
  pub(super) fn rec709() -> Self {
    Self::from_components(
      Some(VideoColorPrimaries::Bt709),
      Some(VideoTransferCharacteristics::Bt709),
      Some(VideoMatrixCoefficients::Bt709),
      Some(false),
    )
  }

  /// Get color primaries
  #[napi(getter)]
  pub fn primaries(&self) -> Option<VideoColorPrimaries> {
    self.primaries
  }

  /// Get transfer characteristics
  #[napi(getter)]
  pub fn transfer(&self) -> Option<VideoTransferCharacteristics> {
    self.transfer
  }

  /// Get matrix coefficients
  #[napi(getter)]
  pub fn matrix(&self) -> Option<VideoMatrixCoefficients> {
    self.matrix
  }

  /// Get full range flag
  #[napi(getter)]
  pub fn full_range(&self) -> Option<bool> {
    self.full_range
  }

  /// Convert to VideoColorSpaceInit (plain object version)
  pub fn to_init(&self) -> VideoColorSpaceInit {
    VideoColorSpaceInit {
      primaries: self.primaries,
      transfer: self.transfer,
      matrix: self.matrix,
      full_range: self.full_range,
    }
  }

  /// Convert to JSON-compatible object (W3C spec uses toJSON)
  ///
  /// Per W3C spec, toJSON() returns explicit null for unset fields.
  #[napi(js_name = "toJSON")]
  pub fn to_json(&self, env: Env) -> Result<Object<'_>> {
    use napi::sys;
    let raw_env = env.raw();

    // Create empty object
    let mut raw_obj: sys::napi_value = std::ptr::null_mut();
    let status = unsafe { sys::napi_create_object(raw_env, &mut raw_obj) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(
        Status::GenericFailure,
        "Failed to create object",
      ));
    }

    // Get null value
    let mut null_val: sys::napi_value = std::ptr::null_mut();
    let status = unsafe { sys::napi_get_null(raw_env, &mut null_val) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(Status::GenericFailure, "Failed to get null"));
    }

    let mut obj = unsafe { Object::from_napi_value(raw_env, raw_obj)? };

    // Set primaries - null if not set
    match &self.primaries {
      Some(p) => obj.set("primaries", *p)?,
      None => unsafe {
        let key = std::ffi::CString::new("primaries").unwrap();
        sys::napi_set_named_property(raw_env, raw_obj, key.as_ptr(), null_val);
      },
    };

    // Set transfer - null if not set
    match &self.transfer {
      Some(t) => obj.set("transfer", *t)?,
      None => unsafe {
        let key = std::ffi::CString::new("transfer").unwrap();
        sys::napi_set_named_property(raw_env, raw_obj, key.as_ptr(), null_val);
      },
    };

    // Set matrix - null if not set
    match &self.matrix {
      Some(m) => obj.set("matrix", *m)?,
      None => unsafe {
        let key = std::ffi::CString::new("matrix").unwrap();
        sys::napi_set_named_property(raw_env, raw_obj, key.as_ptr(), null_val);
      },
    };

    // Set fullRange - null if not set
    match &self.full_range {
      Some(fr) => obj.set("fullRange", *fr)?,
      None => unsafe {
        let key = std::ffi::CString::new("fullRange").unwrap();
        sys::napi_set_named_property(raw_env, raw_obj, key.as_ptr(), null_val);
      },
    };

    Ok(obj)
  }
}

/// Between the names of WebCodecs and FFmpeg's values, which are the ITU-T H.273 codes. WebCodecs
/// has names for some only.
impl VideoColorPrimaries {
  pub(crate) fn from_av(value: AVColorPrimaries) -> Option<Self> {
    Some(match value {
      AVColorPrimaries::Bt709 => Self::Bt709,
      AVColorPrimaries::Bt470bg => Self::Bt470bg,
      AVColorPrimaries::Smpte170m => Self::Smpte170m,
      AVColorPrimaries::Bt2020 => Self::Bt2020,
      AVColorPrimaries::Smpte432 => Self::Smpte432,
      _ => return None,
    })
  }

  pub(crate) fn to_av(self) -> AVColorPrimaries {
    match self {
      Self::Bt709 => AVColorPrimaries::Bt709,
      Self::Bt470bg => AVColorPrimaries::Bt470bg,
      Self::Smpte170m => AVColorPrimaries::Smpte170m,
      Self::Bt2020 => AVColorPrimaries::Bt2020,
      Self::Smpte432 => AVColorPrimaries::Smpte432,
    }
  }
}

impl VideoTransferCharacteristics {
  pub(crate) fn from_av(value: AVColorTransferCharacteristic) -> Option<Self> {
    Some(match value {
      AVColorTransferCharacteristic::Bt709 => Self::Bt709,
      AVColorTransferCharacteristic::Smpte170m => Self::Smpte170m,
      AVColorTransferCharacteristic::Iec61966_2_1 => Self::Iec6196621,
      AVColorTransferCharacteristic::Linear => Self::Linear,
      AVColorTransferCharacteristic::Smpte2084 => Self::Pq,
      AVColorTransferCharacteristic::AribStdB67 => Self::Hlg,
      _ => return None,
    })
  }

  pub(crate) fn to_av(self) -> AVColorTransferCharacteristic {
    match self {
      Self::Bt709 => AVColorTransferCharacteristic::Bt709,
      Self::Smpte170m => AVColorTransferCharacteristic::Smpte170m,
      Self::Iec6196621 | Self::Srgb => AVColorTransferCharacteristic::Iec61966_2_1,
      Self::Linear => AVColorTransferCharacteristic::Linear,
      Self::Pq => AVColorTransferCharacteristic::Smpte2084,
      Self::Hlg => AVColorTransferCharacteristic::AribStdB67,
    }
  }
}

impl VideoMatrixCoefficients {
  pub(crate) fn from_av(value: AVColorSpace) -> Option<Self> {
    Some(match value {
      AVColorSpace::Rgb => Self::Rgb,
      AVColorSpace::Bt709 => Self::Bt709,
      AVColorSpace::Bt470bg => Self::Bt470bg,
      AVColorSpace::Smpte170m => Self::Smpte170m,
      AVColorSpace::Bt2020Ncl => Self::Bt2020Ncl,
      _ => return None,
    })
  }

  pub(crate) fn to_av(self) -> AVColorSpace {
    match self {
      Self::Rgb => AVColorSpace::Rgb,
      Self::Bt709 => AVColorSpace::Bt709,
      Self::Bt470bg => AVColorSpace::Bt470bg,
      Self::Smpte170m => AVColorSpace::Smpte170m,
      Self::Bt2020Ncl => AVColorSpace::Bt2020Ncl,
    }
  }
}

/// The colorSpace.fullRange of a range, and back.
fn full_range_from_av(range: AVColorRange) -> Option<bool> {
  match range {
    AVColorRange::Jpeg => Some(true),
    AVColorRange::Mpeg => Some(false),
    AVColorRange::Unspecified => None,
  }
}

pub(crate) fn color_range(full: bool) -> AVColorRange {
  if full {
    AVColorRange::Jpeg
  } else {
    AVColorRange::Mpeg
  }
}

/// AVCOL_* tags [primaries, trc, matrix, range] for the copyTo RGB path. A member the
/// VideoFrame lacks is -1 ("use the AVFrame's own tag"): decoders set values the
/// VideoColorSpace enums cannot hold (e.g. Display P3). A VideoFrame with no colour space at
/// all (`colorSpace: {}`, ImageDecoder `colorSpaceConversion: "none"`) stays fully unspecified.
pub(super) fn rgb_copy_tags(cs: &VideoColorSpace) -> [i32; 4] {
  if cs.primaries.is_none()
    && cs.transfer.is_none()
    && cs.matrix.is_none()
    && cs.full_range.is_none()
  {
    return [
      AVColorPrimaries::Unspecified as i32,
      AVColorTransferCharacteristic::Unspecified as i32,
      AVColorSpace::Unspecified as i32,
      AVColorRange::Unspecified as i32,
    ];
  }
  [
    cs.primaries.map_or(-1, |value| value.to_av() as i32),
    cs.transfer.map_or(-1, |value| value.to_av() as i32),
    cs.matrix.map_or(-1, |value| value.to_av() as i32),
    cs.full_range.map_or(-1, |full| color_range(full) as i32),
  ]
}

/// The colour space an AVFrame is tagged with. A value WebCodecs has no name for is missing.
pub fn color_space_from_frame(frame: &Frame) -> VideoColorSpace {
  VideoColorSpace::from_components(
    VideoColorPrimaries::from_av(frame.color_primaries()),
    VideoTransferCharacteristics::from_av(frame.color_trc()),
    VideoMatrixCoefficients::from_av(frame.colorspace()),
    full_range_from_av(frame.color_range()),
  )
}
