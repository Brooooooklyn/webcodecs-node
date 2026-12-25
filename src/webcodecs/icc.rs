//! What the ICC profile of an image says about its colours, as far as WebCodecs has names for them.
//! The profiles and the tolerances are those of Chrome (skcms_Parse, SkColorSpace::Make and
//! gfx::ColorSpace), with one difference: where Chrome converts the pixels, because it cannot name the
//! curves of the profile, they stay as they are here, and what has no name is left out.

use crate::ffi::zlib::{Z_BUF_ERROR, Z_OK, uncompress};
use crate::ffi::{AVColorPrimaries, AVColorTransferCharacteristic};
use std::ffi::c_ulong;

/// The primaries and the transfer function. Unspecified: without a name
pub(crate) type Colors = (AVColorPrimaries, AVColorTransferCharacteristic);

/// The colours of a file that says nothing about them
pub(crate) const SRGB: Colors = (
  AVColorPrimaries::Bt709,
  AVColorTransferCharacteristic::Iec61966_2_1,
);

/// The colours of red, green and blue in the profile connection space, D50: columns of X, Y and Z
type Matrix = [[f32; 3]; 3];

const PRIMARIES: [(AVColorPrimaries, Matrix); 5] = [
  (AVColorPrimaries::Bt709, BT709),
  (
    AVColorPrimaries::Bt470bg,
    [
      [0.4552, 0.2323, 0.0145],
      [0.3676, 0.7078, 0.1049],
      [0.1414, 0.0599, 0.7055],
    ],
  ),
  (
    AVColorPrimaries::Smpte170m,
    [
      [0.4163, 0.2217, 0.0136],
      [0.3932, 0.7033, 0.0913],
      [0.1547, 0.0750, 0.7199],
    ],
  ),
  (
    AVColorPrimaries::Bt2020,
    [
      [0.6735, 0.2790, -0.0019],
      [0.1657, 0.6753, 0.0300],
      [0.1250, 0.0456, 0.7969],
    ],
  ),
  (
    AVColorPrimaries::Smpte432,
    [
      [0.5151, 0.2412, -0.0011],
      [0.2920, 0.6922, 0.0419],
      [0.1571, 0.0666, 0.7841],
    ],
  ),
];

const BT709: Matrix = [
  [0.4360, 0.2225, 0.0139],
  [0.3851, 0.7169, 0.0971],
  [0.1431, 0.0606, 0.7141],
];

const HEADER: usize = 128;

/// The colours that the profile of an image gives it. `gray`: the image has no other colours, so that
/// it can have a profile for gray. Like in Chrome, one that is damaged or not for such an image
/// counts for nothing: the image is sRGB.
pub(crate) fn colors(profile: Option<&[u8]>, gray: bool) -> Colors {
  profile
    .and_then(|profile| read(profile, gray))
    .unwrap_or(SRGB)
}

fn read(profile: &[u8], gray: bool) -> Option<Colors> {
  let profile = Profile::new(profile)?;
  match profile.field(16)? {
    b"RGB " => profile.rgb(),
    b"GRAY" if gray => {
      let curve = Curve::new(profile.tag(b"kTRC")?)?;
      Some((AVColorPrimaries::Unspecified, transfer([curve; 3])))
    }
    _ => None,
  }
}

/// A profile whose header and tags are inside its data
struct Profile<'a> {
  data: &'a [u8],
}

impl<'a> Profile<'a> {
  fn new(data: &'a [u8]) -> Option<Self> {
    let size = be32(data, 0)? as usize;
    let profile = Self {
      data: data.get(..size)?,
    };
    // Its version is 4 at most, and its colours are those under D50
    let illuminant = xyz(profile.data.get(68..80)?)?;
    let is_d50 = [(0.9642, 0.01), (1.0, 0.01), (0.8249, 0.01)]
      .iter()
      .zip(illuminant)
      .all(|((d50, tolerance), value)| (value - d50).abs() <= *tolerance);
    let valid = profile.field(36)? == b"acsp"
      && *profile.data.get(8)? <= 4
      && is_d50
      && profile.tags()?.all(|tag| profile.contents(tag).is_some());
    valid.then_some(profile)
  }

  fn field(&self, at: usize) -> Option<&'a [u8; 4]> {
    self.data.get(at..)?.first_chunk()
  }

  /// The entries of the tag table: name, offset and size
  fn tags(&self) -> Option<impl Iterator<Item = &'a [u8; 12]>> {
    let count = be32(self.data, HEADER)? as usize;
    let table = &self.data[HEADER + 4..];
    Some(table.as_chunks().0.get(..count)?.iter())
  }

  fn contents(&self, tag: &[u8]) -> Option<&'a [u8]> {
    let (offset, size) = (be32(tag, 4)? as usize, be32(tag, 8)? as usize);
    let contents = self.data.get(offset..offset.checked_add(size)?)?;
    (size >= 4).then_some(contents)
  }

  fn tag(&self, name: &[u8; 4]) -> Option<&'a [u8]> {
    let tag = self.tags()?.find(|tag| tag.starts_with(name))?;
    self.contents(tag)
  }

  fn rgb(&self) -> Option<Colors> {
    if let Some(colors) = self.tag(b"cicp").and_then(cicp) {
      return Some(colors);
    }
    let columns = [b"rXYZ", b"gXYZ", b"bXYZ"].map(|name| {
      let tag = self.tag(name)?;
      xyz(tag.strip_prefix(b"XYZ ")?.get(4..16)?)
    });
    let curves = [b"rTRC", b"gTRC", b"bTRC"].map(|name| self.tag(name).and_then(Curve::new));
    let ([Some(r), Some(g), Some(b)], [Some(red), Some(green), Some(blue)]) = (columns, curves)
    else {
      // Only tables for whole colours, which have no name
      let has_tables = self.tag(b"A2B0").or_else(|| self.tag(b"A2B1")).is_some();
      return has_tables.then_some((
        AVColorPrimaries::Unspecified,
        AVColorTransferCharacteristic::Unspecified,
      ));
    };
    let (matrix, transfer) = ([r, g, b], transfer([red, green, blue]));
    if transfer == SRGB.1 && gives_about_srgb(&matrix) {
      return Some(SRGB);
    }
    let is_close = |(_, named): &&(_, Matrix)| {
      let mut values = named.as_flattened().iter().zip(matrix.as_flattened());
      values.all(|(named, value)| (named - value).abs() <= 0.0015)
    };
    let primaries = PRIMARIES.iter().find(is_close);
    let primaries = primaries.map_or(AVColorPrimaries::Unspecified, |(name, _)| *name);
    Some((primaries, transfer))
  }
}

/// Whether no colour is further from its sRGB one than 8 bits show (skcms_ApproximatelyEqualProfiles)
fn gives_about_srgb(matrix: &Matrix) -> bool {
  (0..3).all(|row| {
    let differences = [0, 1, 2].map(|column| matrix[column][row] - BT709[column][row]);
    let most = |sign: f32| differences.iter().map(|d| (d * sign).max(0.0)).sum::<f32>();
    most(1.0).max(most(-1.0)) < 1.5 / 255.0
  })
}

/// The codes of H.273. They are for RGB in the full range.
fn cicp(tag: &[u8]) -> Option<Colors> {
  let [primaries, transfer, 0, 1] = *tag.strip_prefix(b"cicp")?.get(4..)?.first_chunk()? else {
    return None;
  };
  let colors = (
    AVColorPrimaries::from_code(primaries.into()),
    AVColorTransferCharacteristic::from_code(transfer.into()),
  );
  let has_names = colors.0 != AVColorPrimaries::Unspecified
    && colors.1 != AVColorTransferCharacteristic::Unspecified;
  has_names.then_some(colors)
}

/// The name of the function that all three curves are
fn transfer(curves: [Curve; 3]) -> AVColorTransferCharacteristic {
  let largest_error = |named: fn(f32) -> f32| {
    let mut largest = 0.0;
    for curve in &curves {
      for i in 0..=255 {
        let x = i as f32 / 255.0;
        let error = (named(curve.at(x)) - x).abs();
        // `max()` would leave out what is not a number
        if error.is_nan() || error > largest {
          largest = error;
        }
      }
    }
    largest
  };
  if largest_error(srgb_from_linear) < 1.0 / 512.0 {
    AVColorTransferCharacteristic::Iec61966_2_1
  } else if largest_error(|linear| linear) < 1.0 / 1024.0 {
    AVColorTransferCharacteristic::Linear
  } else {
    AVColorTransferCharacteristic::Unspecified
  }
}

fn srgb_from_linear(linear: f32) -> f32 {
  if linear <= 0.003_130_8 {
    linear * 12.92
  } else {
    1.055 * linear.powf(1.0 / 2.4) - 0.055
  }
}

/// A 'curv' or 'para' tag: linear light from a sample
#[derive(Clone, Copy)]
enum Curve<'a> {
  /// g, a, b, c, d, e, f: (ax + b)^g + e from d on, cx + f below
  Function([f32; 7]),
  /// Samples of 16 bits, at least two
  Table(&'a [u8]),
}

impl<'a> Curve<'a> {
  fn new(tag: &'a [u8]) -> Option<Self> {
    let values = tag.get(12..)?;
    let power = |g| Self::Function([g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    match tag.first_chunk()? {
      b"curv" => match be32(tag, 8)? as usize {
        0 => Some(power(1.0)),
        1 => Some(power(f32::from(be16(values, 0)?) / 256.0)),
        count => Some(Self::Table(values.get(..count.checked_mul(2)?)?)),
      },
      b"para" => {
        let kind = be16(tag, 8)?;
        let count = *[1, 3, 4, 5, 7].get(usize::from(kind))?;
        let mut p = [0.0; 7];
        for (i, value) in p[..count].iter_mut().enumerate() {
          *value = fixed(values, i * 4)?;
        }
        let [g, a, b, c, d, e, f] = p;
        Some(Self::Function(match kind {
          0 => [g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
          1 => [g, a, b, 0.0, -b / a, 0.0, 0.0],
          2 => [g, a, b, 0.0, -b / a, c, c],
          3 => [g, a, b, c, d, 0.0, 0.0],
          _ => [g, a, b, c, d, e, f],
        }))
      }
      _ => None,
    }
  }

  fn at(&self, x: f32) -> f32 {
    match self {
      &Self::Function([g, a, b, c, d, e, f]) => {
        if x >= d {
          (a * x + b).powf(g) + e
        } else {
          c * x + f
        }
      }
      Self::Table(samples) => {
        let last = samples.len() / 2 - 1;
        let at = x * last as f32;
        let low = (at as usize).min(last);
        let sample = |i: usize| {
          let i = i.min(last) * 2;
          f32::from(u16::from_be_bytes([samples[i], samples[i + 1]])) / 65535.0
        };
        let (low_value, high_value) = (sample(low), sample(low + 1));
        low_value + (high_value - low_value) * (at - low as f32)
      }
    }
  }
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
  data
    .get(at..)?
    .first_chunk()
    .map(|bytes| u16::from_be_bytes(*bytes))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
  data
    .get(at..)?
    .first_chunk()
    .map(|bytes| u32::from_be_bytes(*bytes))
}

/// s15Fixed16Number
fn fixed(data: &[u8], at: usize) -> Option<f32> {
  be32(data, at).map(|bits| bits as i32 as f32 / 65536.0)
}

fn xyz(data: &[u8]) -> Option<[f32; 3]> {
  Some([fixed(data, 0)?, fixed(data, 4)?, fixed(data, 8)?])
}

/// The profile in the data of a PNG's iCCP chunk: a name, the method of the compression (0, there is
/// no other), and a zlib stream. None: damaged, or larger than any profile of an RGB image.
pub(crate) fn from_iccp(chunk: &[u8]) -> Option<Vec<u8>> {
  const MOST: usize = 4 << 20;
  let name = chunk.iter().take(80).position(|&byte| byte == 0)?;
  let (0, compressed) = chunk[name + 1..].split_first()? else {
    return None;
  };
  // Most profiles have less than 4 KiB
  let mut room = 16 << 10;
  while room <= MOST {
    let mut profile = Vec::new();
    profile.try_reserve_exact(room).ok()?;
    let mut size = room as c_ulong;
    // SAFETY: `profile` has room for `size` bytes, and `compressed` holds as many as it says
    let status = unsafe {
      uncompress(
        profile.as_mut_ptr(),
        &mut size,
        compressed.as_ptr(),
        compressed.len() as c_ulong,
      )
    };
    match status {
      Z_OK => {
        // SAFETY: zlib wrote `size` bytes, no more than there is room for
        unsafe { profile.set_len(size as usize) };
        return Some(profile);
      }
      Z_BUF_ERROR => room *= 4,
      _ => return None,
    }
  }
  None
}

/// The colours of a JPEG. One of CMYK can only have a profile for CMYK, which is not read.
pub(crate) fn jpeg_colors(data: &[u8]) -> Colors {
  let mut header = JpegHeader::default();
  // One that is cut short does not decode
  let _ = header.read(data);
  match (header.profile(), header.components) {
    (Some(profile), 1 | 3) => colors(Some(&profile), header.components == 1),
    _ => SRGB,
  }
}

/// What the segments before the image data of a JPEG say
#[derive(Default)]
struct JpegHeader<'a> {
  components: u8,
  /// The APP2 segments with a profile: the number of the part from 1, how many there are, and the part
  parts: Vec<(u8, u8, &'a [u8])>,
}

impl<'a> JpegHeader<'a> {
  fn read(&mut self, mut data: &'a [u8]) -> Option<()> {
    loop {
      // A marker is one or more 0xFF and a code. Like libjpeg, skip what is not one.
      data = &data[data.iter().position(|&byte| byte == 0xFF)?..];
      data = &data[data.iter().position(|&byte| byte != 0xFF)?..];
      let code = data[0];
      data = &data[1..];
      match code {
        // No marker, and those without data
        0x00 | 0x01 | 0xD0..=0xD8 => continue,
        // The end, and the image data
        0xD9 | 0xDA => return Some(()),
        _ => {}
      }
      let length = usize::from(be16(data, 0)?);
      let segment = data.get(2..length)?;
      data = &data[length..];
      match code {
        // DHT, JPG and DAC are no frame headers
        0xC0..=0xCF if !matches!(code, 0xC4 | 0xC8 | 0xCC) => self.components = *segment.get(5)?,
        0xE2 => {
          if let Some([number, count, part @ ..]) = segment.strip_prefix(b"ICC_PROFILE\0") {
            self.parts.push((*number, *count, part));
          }
        }
        _ => {}
      }
    }
  }

  /// jpeg_read_icc_profile: every part has to be there once
  fn profile(&self) -> Option<Vec<u8>> {
    let (_, count, _) = *self.parts.first()?;
    if self.parts.len() != usize::from(count) || self.parts.iter().any(|part| part.1 != count) {
      return None;
    }
    let mut profile = Vec::new();
    for number in 1..=count {
      let (.., part) = self.parts.iter().find(|part| part.0 == number)?;
      profile.extend_from_slice(part);
    }
    Some(profile)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Display P3 with one curve for all colours. `__test__/image-decoder-color.spec.ts` has more.
  fn p3(curve: &[u8]) -> Vec<u8> {
    let (_, matrix) = PRIMARIES[4];
    let columns = matrix.map(|column| {
      let values = column.map(|value| ((value * 65536.0) as i32).to_be_bytes());
      [b"XYZ \0\0\0\0", values.as_flattened()].concat()
    });
    let mut tags: Vec<(&[u8; 4], &[u8])> =
      vec![(b"rTRC", curve), (b"gTRC", curve), (b"bTRC", curve)];
    tags.extend(
      [b"rXYZ", b"gXYZ", b"bXYZ"]
        .into_iter()
        .zip(columns.iter().map(|c| &c[..])),
    );
    let mut profile = vec![0; HEADER];
    profile[8] = 4;
    profile[16..20].copy_from_slice(b"RGB ");
    profile[36..40].copy_from_slice(b"acsp");
    for (at, value) in [(68, 0.9642), (72, 1.0), (76, 0.8249)] {
      profile[at..at + 4].copy_from_slice(&((value * 65536.0) as i32).to_be_bytes());
    }
    profile.extend((tags.len() as u32).to_be_bytes());
    let mut offset = profile.len() + tags.len() * 12;
    for (name, data) in &tags {
      profile.extend(*name);
      profile.extend((offset as u32).to_be_bytes());
      profile.extend((data.len() as u32).to_be_bytes());
      offset += data.len();
    }
    profile.extend(tags.iter().flat_map(|(_, data)| *data));
    let size = (profile.len() as u32).to_be_bytes();
    profile[..4].copy_from_slice(&size);
    profile
  }

  const GAMMA_1: &[u8] = b"curv\0\0\0\0\0\0\0\x01\x01\x00";
  const TABLE: &[u8] = b"curv\0\0\0\0\0\0\0\x03\x00\x00\x80\x00\xff\xff";
  const POWER: &[u8] = b"para\0\0\0\0\0\x01\0\0\0\x01\0\0\0\0\0\0\0\0\0\0";

  #[test]
  fn no_damage_to_a_profile_makes_it_panic() {
    let linear = (
      AVColorPrimaries::Smpte432,
      AVColorTransferCharacteristic::Linear,
    );
    let unnamed = AVColorTransferCharacteristic::Unspecified;
    for (curve, expected) in [(GAMMA_1, linear.1), (TABLE, linear.1), (POWER, unnamed)] {
      let profile = p3(curve);
      assert_eq!(colors(Some(&profile), false), (linear.0, expected));
      for end in 0..profile.len() {
        assert_eq!(colors(Some(&profile[..end]), false), SRGB);
      }
      for at in 0..profile.len() {
        for value in [0, 1, 0x7f, 0x80, 0xff] {
          let mut damaged = profile.clone();
          damaged[at] = value;
          colors(Some(&damaged), true);
        }
      }
    }
    assert_eq!(colors(None, false), SRGB);
  }

  #[test]
  fn an_iccp_chunk_that_is_no_profile_is_none() {
    // "abc" in a block that is not compressed
    let stream = b"\x78\x01\x01\x03\x00\xfc\xffabc\x02\x4d\x01\x27";
    let chunk = [b"name\0\0", &stream[..]].concat();
    assert_eq!(from_iccp(&chunk).as_deref(), Some(&b"abc"[..]));
    for end in 0..chunk.len() {
      assert_eq!(from_iccp(&chunk[..end]), None, "{end}");
    }
    // A name of 80 bytes, and another compression
    let long = [&[b'x'; 80][..], b"\0\0", stream].concat();
    assert_eq!(from_iccp(&long), None);
    assert_eq!(from_iccp(&[b"name\0\x01", &stream[..]].concat()), None);
  }

  #[test]
  fn the_parts_of_a_jpeg_profile_have_to_be_complete() {
    let part = |number: u8, count: u8, data: &[u8]| {
      let length = (data.len() as u16 + 16).to_be_bytes();
      [
        &[0xFF, 0xE2][..],
        &length,
        b"ICC_PROFILE\0",
        &[number, count],
        data,
      ]
      .concat()
    };
    let frame: &[u8] = &[0xFF, 0xC0, 0, 8, 8, 0, 1, 0, 1, 3];
    let profile = |parts: &[Vec<u8>]| {
      // A fill byte before a marker, and an end of the image data that does not count
      let data = [
        &[0xFF, 0xD8, 0xFF][..],
        &parts.concat(),
        frame,
        &[0xFF, 0xDA, 0xFF],
      ]
      .concat();
      let mut header = JpegHeader::default();
      assert_eq!(header.read(&data), Some(()));
      assert_eq!(header.components, 3);
      header.profile()
    };
    assert_eq!(
      profile(&[part(2, 2, b"cd"), part(1, 2, b"ab")]).as_deref(),
      Some(&b"abcd"[..])
    );
    for parts in [
      vec![],
      vec![part(1, 2, b"ab")],
      vec![part(1, 2, b"ab"), part(1, 2, b"cd")],
      vec![part(1, 2, b"ab"), part(2, 3, b"cd")],
      vec![part(0, 1, b"ab")],
      vec![part(1, 1, b"ab"), part(2, 1, b"cd")],
      vec![part(0, 0, b"ab")],
    ] {
      assert_eq!(profile(&parts), None);
    }
    for data in [
      &[][..],
      &[0xFF],
      &[0xFF, 0xE2],
      &[0xFF, 0xE2, 0, 1],
      &[0xFF, 0xC0, 0, 2, 0xFF, 0xDA],
    ] {
      assert_eq!(jpeg_colors(data), SRGB);
    }
  }
}
