//! VideoColorSpace, and the tags of FFmpeg behind it.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::codec::Frame;
use crate::ffi::{AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic};
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, boolean, check_new, dictionary_arguments, enumeration, nullable,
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
  /// IEC 61966-2-1 (sRGB)
  #[napi(value = "iec61966-2-1")]
  Iec6196621,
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
    let mut object = Object::new(&Env::from_raw(env))?;
    // The members of the WebIDL dictionary default to null, so an unknown one is null, not absent.
    object.set("fullRange", val.full_range)?;
    object.set("matrix", val.matrix)?;
    object.set("primaries", val.primaries)?;
    object.set("transfer", val.transfer)?;
    Ok(object.raw())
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
  /// True when derived from an AVFrame (`color_space_from_frame`), so unspecified WebCodecs
  /// members still fall back to the AVFrame's own H.273 tags even when every tag falls outside
  /// WebCodecs' enum subset. False for explicit `{}` or `colorSpaceConversion: "none"`.
  from_frame: bool,
}

#[napi]
impl VideoColorSpace {
  /// Create a new VideoColorSpace
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: Option<VideoColorSpaceInit>) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    Ok(Self::from_init(init))
  }

  pub(crate) fn from_init(init: Option<VideoColorSpaceInit>) -> Self {
    match init {
      Some(init) => VideoColorSpace {
        primaries: init.primaries,
        transfer: init.transfer,
        matrix: init.matrix,
        full_range: init.full_range,
        from_frame: false,
      },
      None => VideoColorSpace::default(),
    }
  }

  fn from_components(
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
      from_frame: false,
    }
  }

  /// Whether unspecified WebCodecs members fall back to the underlying `AVFrame`'s own H.273 tags.
  pub(crate) fn uses_frame_tags(&self) -> bool {
    self.from_frame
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
  #[napi(catch_unwind, getter)]
  pub fn primaries(&self) -> Option<VideoColorPrimaries> {
    self.primaries
  }

  /// Get transfer characteristics
  #[napi(catch_unwind, getter)]
  pub fn transfer(&self) -> Option<VideoTransferCharacteristics> {
    self.transfer
  }

  /// Get matrix coefficients
  #[napi(catch_unwind, getter)]
  pub fn matrix(&self) -> Option<VideoMatrixCoefficients> {
    self.matrix
  }

  /// Get full range flag
  #[napi(catch_unwind, getter)]
  pub fn full_range(&self) -> Option<bool> {
    self.full_range
  }

  /// Convert to VideoColorSpaceInit (plain object version)
  pub(crate) fn to_init(&self) -> VideoColorSpaceInit {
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
  #[napi(
    catch_unwind,
    js_name = "toJSON",
    ts_return_type = "VideoColorSpaceInit"
  )]
  pub fn to_json(&self, env: Env) -> Result<Object<'_>> {
    unsafe {
      let object = VideoColorSpaceInit::to_napi_value(env.raw(), self.to_init())?;
      Object::from_napi_value(env.raw(), object)
    }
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
      Self::Iec6196621 => AVColorTransferCharacteristic::Iec61966_2_1,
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

/// AVCOL_* tags [primaries, trc, matrix, range] for the copyTo RGB path. For a VideoColorSpace
/// derived from an AVFrame, a missing member is -1 ("use the AVFrame's own tag"), because decoders
/// can set H.273 values outside WebCodecs' enum subset (even all four at once). A VideoColorSpace
/// constructed explicitly (`colorSpace: {}`, ImageDecoder `colorSpaceConversion: "none"`) keeps
/// missing members unspecified.
pub(super) fn rgb_copy_tags(cs: &VideoColorSpace) -> [i32; 4] {
  if cs.from_frame {
    [
      cs.primaries.map_or(-1, |value| value.to_av() as i32),
      cs.transfer.map_or(-1, |value| value.to_av() as i32),
      cs.matrix.map_or(-1, |value| value.to_av() as i32),
      cs.full_range.map_or(-1, |full| color_range(full) as i32),
    ]
  } else {
    [
      cs.primaries
        .map_or(AVColorPrimaries::Unspecified, VideoColorPrimaries::to_av) as i32,
      cs.transfer.map_or(
        AVColorTransferCharacteristic::Unspecified,
        VideoTransferCharacteristics::to_av,
      ) as i32,
      cs.matrix
        .map_or(AVColorSpace::Unspecified, VideoMatrixCoefficients::to_av) as i32,
      cs.full_range.map_or(AVColorRange::Unspecified, color_range) as i32,
    ]
  }
}

/// The colour space an AVFrame is tagged with. A value WebCodecs has no name for is missing,
/// while `from_frame` stays true so encode and RGB `copyTo` still honour the frame's H.273 tags.
pub fn color_space_from_frame(frame: &Frame) -> VideoColorSpace {
  VideoColorSpace {
    primaries: VideoColorPrimaries::from_av(frame.color_primaries()),
    transfer: VideoTransferCharacteristics::from_av(frame.color_trc()),
    matrix: VideoMatrixCoefficients::from_av(frame.colorspace()),
    full_range: full_range_from_av(frame.color_range()),
    from_frame: true,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::AVPixelFormat;

  #[test]
  fn frame_derived_out_of_enum_tags_are_not_erased_on_rgb_copy() {
    let mut frame = Frame::new_video(4, 4, AVPixelFormat::Yuv420p).unwrap();
    frame.set_color_primaries(AVColorPrimaries::Smpte431);
    frame.set_color_trc(AVColorTransferCharacteristic::Gamma22);
    frame.set_colorspace(AVColorSpace::Fcc);
    frame.set_color_range(AVColorRange::Unspecified);

    let from_frame = color_space_from_frame(&frame);
    assert_eq!(from_frame.primaries(), None);
    assert_eq!(from_frame.transfer(), None);
    assert_eq!(from_frame.matrix(), None);
    assert_eq!(from_frame.full_range(), None);
    assert!(from_frame.uses_frame_tags());
    assert_eq!(rgb_copy_tags(&from_frame), [-1, -1, -1, -1]);

    let empty = VideoColorSpace::from_init(Some(VideoColorSpaceInit::default()));
    assert!(!empty.uses_frame_tags());
    assert_eq!(
      rgb_copy_tags(&empty),
      [
        AVColorPrimaries::Unspecified as i32,
        AVColorTransferCharacteristic::Unspecified as i32,
        AVColorSpace::Unspecified as i32,
        AVColorRange::Unspecified as i32,
      ]
    );
    assert_eq!(
      rgb_copy_tags(&VideoColorSpace::default()),
      rgb_copy_tags(&empty)
    );

    let partial = VideoColorSpace::from_init(Some(VideoColorSpaceInit {
      primaries: Some(VideoColorPrimaries::Bt709),
      ..Default::default()
    }));
    assert_eq!(
      rgb_copy_tags(&partial),
      [
        AVColorPrimaries::Bt709 as i32,
        AVColorTransferCharacteristic::Unspecified as i32,
        AVColorSpace::Unspecified as i32,
        AVColorRange::Unspecified as i32,
      ]
    );
  }
}
