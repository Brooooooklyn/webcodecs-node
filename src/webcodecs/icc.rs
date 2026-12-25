// Skia's notice, for the checks of `Profile::new` and the tolerances of `Profile::colors`, which
// follow its modules/skcms/skcms.cc and src/core/SkColorSpace.cpp:
// Copyright 2018 Google Inc.
// Copyright 2016 Google Inc.
// Use of this source code is governed by a BSD-style license that can be found in
// licenses/skia-LICENSE.txt.

//! What the ICC profile of an image says about its colours, as far as WebCodecs has names for them.
//! The rules are those of Chrome: skcms_Parse, for which one bad tag spoils the profile, then
//! SkColorSpace::Make and gfx::ColorSpace. With one difference: where Chrome converts the pixels,
//! because it cannot name the curves of the profile, they stay as they are here, and what has no name
//! is left out.

use crate::ffi::zlib::{Z_BUF_ERROR, Z_OK, uncompress};
use crate::ffi::{AVColorPrimaries, AVColorTransferCharacteristic};
use std::array::from_fn;
use std::ffi::c_ulong;

/// The primaries and the transfer function. Unspecified: without a name
pub(crate) type Colors = (AVColorPrimaries, AVColorTransferCharacteristic);

/// The colours of a file that says nothing about them
pub(crate) const SRGB: Colors = (
  AVColorPrimaries::Bt709,
  AVColorTransferCharacteristic::Iec61966_2_1,
);

const UNNAMED: Colors = (
  AVColorPrimaries::Unspecified,
  AVColorTransferCharacteristic::Unspecified,
);

/// The colours of red, green and blue in the profile connection space, D50: columns of X, Y and Z
type Matrix = [[f32; 3]; 3];

const PRIMARIES: [(AVColorPrimaries, Matrix); 5] = [
  (AVColorPrimaries::Bt709, BT709),
  (
    AVColorPrimaries::Bt470bg,
    [
      [0.45523, 0.23228, 0.01454],
      [0.36758, 0.70781, 0.1049],
      [0.1414, 0.05991, 0.70577],
    ],
  ),
  (
    AVColorPrimaries::Smpte170m,
    [
      [0.41628, 0.22167, 0.01365],
      [0.39318, 0.70327, 0.09135],
      [0.15476, 0.07506, 0.72021],
    ],
  ),
  (
    AVColorPrimaries::Bt2020,
    [
      [0.67346, 0.27903, -0.00193],
      [0.16566, 0.67534, 0.02998],
      [0.1251, 0.04563, 0.79716],
    ],
  ),
  (
    AVColorPrimaries::Smpte432,
    [
      [0.5151, 0.24118, -0.00105],
      [0.29197, 0.69224, 0.04188],
      [0.15715, 0.06658, 0.78438],
    ],
  ),
];

const BT709: Matrix = [
  [0.43607, 0.22249, 0.01392],
  [0.38515, 0.71687, 0.09708],
  [0.14307, 0.06061, 0.7141],
];

/// The white of the connection space
const WHITE: [f32; 3] = [0.9642, 1.0, 0.8249];

/// See `Curve::Function`
const SRGB_FUNCTION: [f32; 7] = [
  2.4,
  1.0 / 1.055,
  0.055 / 1.055,
  1.0 / 12.92,
  0.04045,
  0.0,
  0.0,
];

const HEADER: usize = 128;

/// The colours that its profile gives an image, or None for a damaged one. `takes`: the kinds of
/// colours ("RGB ", "GRAY", "CMYK", ...) that the profile of such an image can be for. Like in
/// Chrome, one for others leaves the image at sRGB.
pub(crate) fn read(profile: &[u8], takes: impl Fn(&[u8; 4]) -> bool) -> Option<Colors> {
  let profile = Profile::new(profile)?;
  Some(if takes(profile.space) {
    profile.colors()
  } else {
    SRGB
  })
}

/// `read` for an image that is sRGB without a profile, and with a damaged one
pub(crate) fn colors(profile: Option<&[u8]>, takes: impl Fn(&[u8; 4]) -> bool) -> Colors {
  let colors = profile.and_then(|profile| read(profile, takes));
  colors.unwrap_or(SRGB)
}

/// The kinds of profiles that a JPEG or an AVIF takes. `gray`: it has no other colours
pub(crate) fn rgb_or_gray(gray: bool) -> impl Fn(&[u8; 4]) -> bool {
  move |space| space == b"RGB " || (gray && space == b"GRAY")
}

/// The data of a profile, and the entries of its tag table: name, offset and size
struct Tags<'a> {
  data: &'a [u8],
  table: &'a [[u8; 12]],
}

impl<'a> Tags<'a> {
  /// None when some of it is not inside the data
  fn new(data: &'a [u8]) -> Option<Self> {
    let data = data.get(..be32(data, 0)? as usize)?;
    let count = be32(data, HEADER)? as usize;
    let table = data[HEADER + 4..].as_chunks().0.get(..count)?;
    let tags = Self { data, table };
    let whole = table.iter().all(|tag| tags.contents(tag).is_some());
    whole.then_some(tags)
  }

  fn contents(&self, tag: &[u8]) -> Option<&'a [u8]> {
    let (offset, size) = (be32(tag, 4)? as usize, be32(tag, 8)? as usize);
    let contents = self.data.get(offset..offset.checked_add(size)?)?;
    (size >= 4).then_some(contents)
  }

  fn find(&self, name: &[u8; 4]) -> Option<&'a [u8]> {
    let tag = self.table.iter().find(|tag| tag.starts_with(name))?;
    self.contents(tag)
  }

  /// The first of the two that is there
  fn first(&self, [a, b]: [&[u8; 4]; 2]) -> Option<&'a [u8]> {
    self.find(a).or_else(|| self.find(b))
  }

  /// All three, for red, green and blue
  fn three(&self, names: [&[u8; 4]; 3]) -> Option<[&'a [u8]; 3]> {
    all(names.map(|name| self.find(name)))
  }
}

fn all<T>([a, b, c]: [Option<T>; 3]) -> Option<[T; 3]> {
  Some([a?, b?, c?])
}

/// The outer None: there is a tag, and it is bad
fn whole<T, U>(tag: Option<T>, read: impl FnOnce(T) -> Option<U>) -> Option<Option<U>> {
  tag.map_or(Some(None), |tag| read(tag).map(Some))
}

/// What says the colours of a profile
struct Profile<'a> {
  /// What it is for
  space: &'a [u8; 4],
  curves: Option<[Curve<'a>; 3]>,
  matrix: Option<Matrix>,
  /// The codes of H.273 for primaries, transfer function, matrix and range
  codes: Option<[u8; 4]>,
}

impl<'a> Profile<'a> {
  /// None where skcms_Parse fails
  fn new(data: &'a [u8]) -> Option<Self> {
    let tags = Tags::new(data)?;
    let [space, connection, signature] =
      all([16, 20, 36].map(|at| data.get(at..)?.first_chunk::<4>()))?;
    let is_xyz = connection == b"XYZ ";
    let mut white = WHITE.iter().zip(xyz(data.get(68..)?)?);
    if signature != b"acsp"
      || *data.get(8)? > 4
      || !(is_xyz || connection == b"Lab ")
      || white.any(|(white, value)| (value - white).abs() > 0.01)
    {
      return None;
    }
    let (curves, matrix) = if space == b"GRAY" {
      let column = |i| from_fn(|row| if row == i { WHITE[i] } else { 0.0 });
      let curve = whole(tags.find(b"kTRC"), Curve::new)?;
      (
        curve.map(|curve| [curve; 3]),
        is_xyz.then(|| from_fn(column)),
      )
    } else {
      let column = |tag: &[u8]| xyz(tag.strip_prefix(b"XYZ ")?.get(4..)?);
      let curves = tags.three([b"rTRC", b"gTRC", b"bTRC"]);
      let columns = tags.three([b"rXYZ", b"gXYZ", b"bXYZ"]);
      (
        whole(curves, |tags| all(tags.map(Curve::new)))?,
        whole(columns, |tags| all(tags.map(column)))?,
      )
    };
    let table = whole(tags.first([b"A2B0", b"A2B1"]), |tag| check_table(tag, true))?;
    whole(tags.first([b"B2A0", b"B2A1"]), |tag| {
      check_table(tag, false)
    })?;
    let codes = whole(tags.find(b"cicp"), |tag| {
      tag.strip_prefix(b"cicp")?.get(4..)?.first_chunk().copied()
    })?;
    let usable = table.is_some() || (curves.is_some() && matrix.is_some());
    usable.then_some(Self {
      space,
      curves,
      matrix,
      codes,
    })
  }

  /// SkColorSpace::Make, and the names of gfx::ColorSpace
  fn colors(&self) -> Colors {
    let measured = self.measured();
    let Some([primaries, transfer, matrix, range]) = self.codes else {
      return measured;
    };
    // The code 2 leaves it to the rest of the profile
    let known = |code| if code == 2 { 1 } else { code };
    let Some(named) = cicp([known(primaries), known(transfer), matrix, range]) else {
      return measured;
    };
    (
      if primaries == 2 { measured.0 } else { named.0 },
      if transfer == 2 { measured.1 } else { named.1 },
    )
  }

  /// What the matrix and the curves say
  fn measured(&self) -> Colors {
    let (Some(curves), Some(matrix)) = (&self.curves, &self.matrix) else {
      // Only tables for whole colours
      return UNNAMED;
    };
    let is_close = |named: &Matrix, tolerance: f32| {
      let mut values = named.as_flattened().iter().zip(matrix.as_flattened());
      values.all(|(named, value)| (named - value).abs() < tolerance)
    };
    let transfer = transfer(curves);
    if (transfer == SRGB.1 && is_close(&BT709, 0.01)) || gives_about_srgb(curves, matrix) {
      return SRGB;
    }
    let primaries = PRIMARIES.iter().find(|(_, named)| is_close(named, 0.001));
    (primaries.map_or(UNNAMED.0, |(name, _)| *name), transfer)
  }
}

/// Whether 8 bits of linear light show at most a step between the colours and those of sRGB. Chrome
/// tries 84 colours (skcms_ApproximatelyEqualProfiles).
fn gives_about_srgb(curves: &[Curve; 3], matrix: &Matrix) -> bool {
  const LEVELS: usize = 6;
  let srgb = [Curve::Function(SRGB_FUNCTION); 3];
  (0..LEVELS.pow(3)).all(|i| {
    let color = [i, i / LEVELS, i / LEVELS.pow(2)];
    let color = color.map(|i| (i % LEVELS) as f32 / (LEVELS - 1) as f32);
    (0..3).all(|row| {
      let light = |curves: &[Curve; 3], matrix: &Matrix| {
        let parts = [0, 1, 2].map(|i| matrix[i][row] * curves[i].at(color[i]));
        (parts.iter().sum::<f32>() * 255.0).round()
      };
      (light(curves, matrix) - light(&srgb, &BT709)).abs() <= 1.0
    })
  })
}

/// The colours of the codes of H.273 for primaries, transfer function, matrix and range. None for
/// those that Chrome does not know, and those that are not for RGB in the full range.
pub(crate) fn cicp(codes: [u8; 4]) -> Option<Colors> {
  let [
    primaries @ (1 | 4..=12 | 22),
    transfer @ (1 | 4..=8 | 11 | 13..=18),
    0,
    1,
  ] = codes
  else {
    return None;
  };
  // 6 and 7 are the same primaries, and WebCodecs has a name for 6
  let primaries = if primaries == 7 { 6 } else { primaries };
  Some((
    AVColorPrimaries::from_code(primaries.into()),
    AVColorTransferCharacteristic::from_code(transfer.into()),
  ))
}

/// None for a table for whole colours that skcms cannot use. `to_light`: it leads to the colours of
/// the connection space (read_a2b), and not from them (read_b2a).
fn check_table(tag: &[u8], to_light: bool) -> Option<()> {
  let check = |ok: bool| ok.then_some(());
  let [inputs, outputs, grid] = *tag.get(8..)?.first_chunk()?;
  let (light, colors, least) = if to_light {
    (outputs, inputs, 1)
  } else {
    (inputs, outputs, 3)
  };
  check(light == 3 && (least..=4).contains(&colors))?;
  let (inputs, outputs) = (usize::from(inputs), usize::from(outputs));
  // Whether the data has a colour for every point of the grid, and `more` values. `width`: the bytes
  // of a value.
  let has_grid = |data: &[u8], grid: &[u8], more: u64, width: u64| {
    let points: u64 = grid.iter().map(|&size| u64::from(size)).product();
    let values = points * outputs as u64 + more;
    grid.iter().all(|&size| size >= 2) && data.len() as u64 >= values * width
  };
  // The same with the tables of the curves before and after it, which have as many entries
  let has_all = |start: usize, width: u64, [before, after]: [u16; 2]| {
    let curves = inputs as u64 * u64::from(before) + outputs as u64 * u64::from(after);
    let data = tag.get(start..)?;
    check(
      [before, after].iter().all(|n| (2..=4096).contains(n))
        && has_grid(data, &[grid; 4][..inputs], curves, width),
    )
  };
  match (tag.first_chunk()?, to_light) {
    (b"mft1", _) => has_all(48, 1, [256; 2]),
    (b"mft2", _) => has_all(52, 2, [be16(tag, 48)?, be16(tag, 50)?]),
    (b"mAB ", true) | (b"mBA ", false) => {
      let check_curves = |start: usize, count: usize| {
        let mut data = tag.get(start..)?;
        for _ in 0..count {
          let (_, size) = Curve::read(data)?;
          data = data.get(size.next_multiple_of(4)..).unwrap_or_default();
        }
        Some(())
      };
      // 0: there is none
      let [light_curves, matrix, matrix_curves, table, color_curves] =
        from_fn(|i| be32(tag, 12 + i * 4).map_or(0, |at| at as usize));
      check(tag.len() >= 32)?;
      check_curves(light_curves, 3)?;
      if matrix != 0 || matrix_curves != 0 {
        check(matrix != 0 && tag.get(matrix..)?.len() >= 48)?;
        check_curves(matrix_curves, 3)?;
      }
      if table == 0 && color_curves == 0 {
        return check(inputs == outputs);
      }
      check(table != 0)?;
      let (sizes, data) = tag.get(table..)?.split_first_chunk::<20>()?;
      let width = sizes[16];
      check(matches!(width, 1 | 2) && has_grid(data, &sizes[..inputs], 0, width.into()))?;
      check_curves(color_curves, colors.into())
    }
    _ => None,
  }
}

/// The name of the function that all three curves are. Skia compares the parameters of one function,
/// and else the light that the curves give.
fn transfer(curves: &[Curve; 3]) -> AVColorTransferCharacteristic {
  let function = match curves {
    [Curve::Function(r), Curve::Function(g), Curve::Function(b)] if r == g && g == b => Some(r),
    _ => None,
  };
  let is = |named: fn(f32) -> f32, parameters: [f32; 7], most: f32| {
    if let Some(function) = function {
      let mut pairs = function.iter().zip(parameters);
      return pairs.all(|(value, named)| (value - named).abs() < 0.001);
    }
    // The comparison is also false for what is not a number
    curves.iter().all(|curve| {
      let mut levels = (0..=255).map(|i| i as f32 / 255.0);
      levels.all(|x| (named(curve.at(x)) - x).abs() < most)
    })
  };
  if is(srgb_from_linear, SRGB_FUNCTION, 1.0 / 512.0) {
    AVColorTransferCharacteristic::Iec61966_2_1
  } else if is(|linear| linear, power(1.0), 1.0 / 1024.0) {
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

/// The parameters of a `Curve::Function`
fn power(g: f32) -> [f32; 7] {
  [g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

impl<'a> Curve<'a> {
  fn new(tag: &'a [u8]) -> Option<Self> {
    Some(Self::read(tag)?.0)
  }

  /// The curve at the start of the data, and how much of it is the curve. None where skcms cannot use
  /// it.
  fn read(data: &'a [u8]) -> Option<(Self, usize)> {
    let values = data.get(12..)?;
    match data.first_chunk()? {
      b"curv" => {
        let size = (be32(data, 8)? as usize).checked_mul(2)?;
        let samples = values.get(..size)?;
        let curve = match size {
          0 => Self::Function(power(1.0)),
          2 => Self::Function(power(f32::from(be16(samples, 0)?) / 256.0)),
          _ => Self::Table(samples),
        };
        Some((curve, 12 + size))
      }
      b"para" => {
        let kind = be16(data, 8)?;
        let count = *[1, 3, 4, 5, 7].get(usize::from(kind))?;
        let mut p = [0.0; 7];
        for (i, value) in p[..count].iter_mut().enumerate() {
          *value = fixed(values, i * 4)?;
        }
        let [g, a, b, c, d, e, f] = p;
        let p = match kind {
          0 => power(g),
          1 => [g, a, b, 0.0, -b / a, 0.0, 0.0],
          2 => [g, a, b, 0.0, -b / a, c, c],
          _ => [g, a, b, c, d, e, f],
        };
        // The light gets no smaller, and no root is taken of what is below zero. Only a division by
        // zero makes a `d` that is not finite.
        let [g, a, b, c, d, ..] = p;
        let is_usable = d.is_finite() && [g, a, c, d, a * d + b].iter().all(|&value| value >= 0.0);
        is_usable.then_some((Self::Function(p), 12 + count * 4))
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
/// no other), and a zlib stream. None: damaged, or larger than Chrome reads.
pub(crate) fn from_iccp(chunk: &[u8]) -> Option<Vec<u8>> {
  const MOST: usize = (64 << 20) - 1;
  let name = chunk.iter().take(81).position(|&byte| byte == 0);
  let name = name.filter(|&length| length > 0)?;
  let (0, compressed) = chunk[name + 1..].split_first()? else {
    return None;
  };
  // Most profiles have less than 4 KiB
  let mut room = 16 << 10;
  loop {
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
      Z_BUF_ERROR if room < MOST => room = MOST.min(room * 4),
      _ => return None,
    }
  }
}

/// The colours of a JPEG. One of CMYK can only have a profile for CMYK, which is not read.
pub(crate) fn jpeg_colors(data: &[u8]) -> Colors {
  let mut header = JpegHeader::default();
  // One that is cut short does not decode
  let _ = header.read(data);
  match (header.profile(), header.components) {
    (Some(profile), 1 | 3) => colors(Some(&profile), rgb_or_gray(header.components == 1)),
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

  /// Display P3 with one curve for all colours, and with a table for whole colours.
  /// `__test__/image-decoder-color.spec.ts` has more.
  fn p3(curve: &[u8], table: &[u8]) -> Vec<u8> {
    let (_, matrix) = PRIMARIES[4];
    let columns = matrix.map(|column| {
      let values = column.map(|value| ((value * 65536.0) as i32).to_be_bytes());
      [b"XYZ \0\0\0\0", values.as_flattened()].concat()
    });
    let mut tags: Vec<(&[u8; 4], &[u8])> = vec![
      (b"rTRC", curve),
      (b"gTRC", curve),
      (b"bTRC", curve),
      (b"A2B0", table),
    ];
    tags.extend(
      [b"rXYZ", b"gXYZ", b"bXYZ"]
        .into_iter()
        .zip(columns.iter().map(|c| &c[..])),
    );
    let mut profile = vec![0; HEADER];
    profile[8] = 4;
    profile[16..24].copy_from_slice(b"RGB XYZ ");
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

  fn is_rgb(space: &[u8; 4]) -> bool {
    space == b"RGB "
  }

  const GAMMA_1: &[u8] = b"curv\0\0\0\0\0\0\0\x01\x01\x00";
  const TABLE: &[u8] = b"curv\0\0\0\0\0\0\0\x03\x00\x00\x80\x00\xff\xff";
  const POWER: &[u8] = b"para\0\0\0\0\0\x01\0\0\0\x02\0\0\0\x01\0\0\0\0\0\0";
  /// Its slope is zero
  const FLAT: &[u8] = b"para\0\0\0\0\0\x01\0\0\0\x02\0\0\0\0\0\0\0\0\0\0";

  /// An 'mAB ' tag with all its parts, which follow the header
  fn color_table() -> Vec<u8> {
    let curves = b"curv\0\0\0\0\0\0\0\0".repeat(3);
    let grid = [&[2, 2, 2][..], &[0; 13], &[1, 0, 0, 0], &[0; 2 * 2 * 2 * 3]].concat();
    let mut tag = b"mAB \0\0\0\0\x03\x03\0\0".to_vec();
    let mut offset = 32u32;
    let parts = [&curves, &vec![0; 48], &curves, &grid, &curves];
    for part in parts {
      tag.extend(offset.to_be_bytes());
      offset += part.len() as u32;
    }
    tag.extend(parts.into_iter().flatten());
    tag
  }

  #[test]
  fn no_damage_to_a_profile_makes_it_panic() {
    let linear = (
      AVColorPrimaries::Smpte432,
      AVColorTransferCharacteristic::Linear,
    );
    let unnamed = AVColorTransferCharacteristic::Unspecified;
    for (curve, expected) in [(GAMMA_1, linear.1), (TABLE, linear.1), (POWER, unnamed)] {
      let profile = p3(curve, &color_table());
      assert_eq!(colors(Some(&profile), is_rgb), (linear.0, expected));
      for end in 0..profile.len() {
        assert_eq!(colors(Some(&profile[..end]), is_rgb), SRGB);
      }
      for at in 0..profile.len() {
        for value in [0, 1, 0x7f, 0x80, 0xff] {
          let mut damaged = profile.clone();
          damaged[at] = value;
          colors(Some(&damaged), |_| true);
        }
      }
    }
    assert_eq!(colors(None, is_rgb), SRGB);
    assert_eq!(colors(Some(&p3(FLAT, &color_table())), is_rgb), SRGB);
    let table = color_table();
    for end in 0..table.len() {
      assert_eq!(colors(Some(&p3(TABLE, &table[..end])), is_rgb), SRGB);
    }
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
    // No name, one of 81 bytes, and another compression
    let named = |length: usize| [&[b'x'; 81][..length], b"\0\0", stream].concat();
    assert_eq!(from_iccp(&named(80)).as_deref(), Some(&b"abc"[..]));
    assert_eq!(from_iccp(&named(81)), None);
    assert_eq!(from_iccp(&named(0)), None);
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
