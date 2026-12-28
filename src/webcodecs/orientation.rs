//! How the pictures of an image or a video are to be turned and mirrored for display. Like Chrome,
//! the pixels of a decoded one stay as they are stored, and its VideoFrame says the rest
//! (`rotation`, `flip`).

use crate::webcodecs::video_frame::parse_rotation;

/// A clockwise rotation, then a horizontal flip
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Orientation {
  /// 0, 90, 180 or 270
  pub(crate) rotation: u16,
  pub(crate) flip: bool,
}

impl Orientation {
  /// The members of a VideoDecoderConfig, where `rotation` is rounded as the specification says.
  pub(crate) fn from_config(rotation: Option<f64>, flip: Option<bool>) -> Self {
    Self {
      rotation: parse_rotation(rotation.unwrap_or(0.0)) as u16,
      flip: flip.unwrap_or(false),
    }
  }

  /// The matrix `a b u, c d v, x y w` of a video track, which moves the point (p, q) of a picture
  /// to (ap + cq + x, bp + dq + y), down and to the right of the top left corner. Its scale and
  /// `x` and `y` do not matter here. One that does more than quarter turns and mirroring is no
  /// orientation.
  pub(crate) fn from_display_matrix(matrix: &[i32; 9]) -> Self {
    let [a, b, u, c, d, v, ..] = matrix.map(f64::from);
    // Within half a degree, for files that were made with rounded numbers
    let is_along = |axis: [f64; 2], other: [f64; 2]| {
      let is_small = |main: f64| other.iter().all(|value| value.abs() * 100.0 < main.abs());
      axis.into_iter().all(is_small)
    };
    let (rotation, flip) = if (u, v) != (0.0, 0.0) {
      (0, false)
    } else if is_along([a, d], [b, c]) {
      match (a > 0.0, d > 0.0) {
        (true, true) => (0, false),
        (false, false) => (180, false),
        (false, true) => (0, true),
        (true, false) => (180, true),
      }
    } else if is_along([b, c], [a, d]) {
      match (b > 0.0, c > 0.0) {
        (true, false) => (90, false),
        (false, true) => (270, false),
        (true, true) => (90, true),
        (false, false) => (270, true),
      }
    } else {
      (0, false)
    };
    Self { rotation, flip }
  }

  /// The other way round. `None` for an upright picture.
  pub(crate) fn to_display_matrix(self) -> Option<[i32; 9]> {
    if self == Self::default() {
      return None;
    }
    const ONE: i32 = 1 << 16;
    let (cos, sin) = match self.rotation {
      90 => (0, ONE),
      180 => (-ONE, 0),
      270 => (0, -ONE),
      _ => (ONE, 0),
    };
    // Mirrored last: left and right change places
    let x = if self.flip { -1 } else { 1 };
    Some([x * cos, sin, 0, x * -sin, cos, 0, 0, 0, 1 << 30])
  }

  /// The orientation tag of Exif data, which starts with its TIFF header. Like Chrome (Skia's
  /// SkExif): the first entry of the first directory, or of the Exif directory where that lists
  /// it, that holds one of the eight values. Anything else is no orientation.
  pub(crate) fn from_exif(exif: &[u8]) -> Self {
    let tag = Tiff::new(exif).and_then(|tiff| {
      let main = tiff.offset(4)?;
      tiff.orientation(main, true)
    });
    let (rotation, flip) = match tag {
      Some(2) => (0, true),
      Some(3) => (180, false),
      Some(4) => (180, true),
      Some(5) => (90, true),
      Some(6) => (90, false),
      Some(7) => (270, true),
      Some(8) => (270, false),
      _ => (0, false),
    };
    Self { rotation, flip }
  }

  /// `irot`: quarter turns anticlockwise, 0 to 3. `imir`: 0 swaps top and bottom, 1 left and
  /// right. The result does not depend on their order, as in Chrome.
  pub(crate) fn from_avif(irot: Option<u8>, imir: Option<u8>) -> Self {
    let turns = 4 - u16::from(irot.unwrap_or(0) % 4) + if imir == Some(0) { 2 } else { 0 };
    Self {
      rotation: turns % 4 * 90,
      flip: imir.is_some(),
    }
  }
}

const ORIENTATION: u16 = 0x0112;
const EXIF_DIRECTORY: u16 = 0x8769;
const SHORT: u16 = 3;
const LONG: u16 = 4;

struct Tiff<'a> {
  data: &'a [u8],
  little_endian: bool,
}

impl<'a> Tiff<'a> {
  fn new(data: &'a [u8]) -> Option<Self> {
    let little_endian = match data.get(..2)? {
      b"II" => true,
      b"MM" => false,
      _ => return None,
    };
    let tiff = Self {
      data,
      little_endian,
    };
    (tiff.short(data.get(2..4)?)? == 42).then_some(tiff)
  }

  fn short(&self, bytes: &[u8]) -> Option<u16> {
    let bytes = *bytes.first_chunk()?;
    Some(if self.little_endian {
      u16::from_le_bytes(bytes)
    } else {
      u16::from_be_bytes(bytes)
    })
  }

  fn long(&self, bytes: &[u8]) -> Option<u32> {
    let bytes = *bytes.first_chunk()?;
    Some(if self.little_endian {
      u32::from_le_bytes(bytes)
    } else {
      u32::from_be_bytes(bytes)
    })
  }

  fn offset(&self, at: usize) -> Option<usize> {
    usize::try_from(self.long(self.data.get(at..)?)?).ok()
  }

  /// `main`: whether this is the first directory. Only that one leads to another, and only once:
  /// a file can list the other one 65535 times.
  fn orientation(&self, directory: usize, main: bool) -> Option<u16> {
    let bytes = self.data.get(directory..)?;
    let count = usize::from(self.short(bytes)?);
    let mut exif_directory = main;
    // Entries of tag, type, number of values, and the value or where it is. The data can end
    // before the number of entries does.
    let (entries, _) = bytes[2..].as_chunks::<12>();
    entries.iter().take(count).find_map(|entry| {
      let (tag, kind) = (self.short(entry)?, self.short(&entry[2..])?);
      let value = &entry[8..];
      if self.long(&entry[4..])? != 1 {
        return None;
      }
      match (tag, kind) {
        (ORIENTATION, SHORT) => self.short(value).filter(|value| (1..=8).contains(value)),
        (EXIF_DIRECTORY, LONG) if exif_directory => {
          exif_directory = false;
          self.orientation(self.long(value)? as usize, false)
        }
        _ => None,
      }
    })
  }
}

#[cfg(test)]
mod tests {
  use super::Orientation;

  /// Where a matrix moves the corners of a picture of 3x2, as positions in the result
  fn corners(matrix: &[i32; 9]) -> [(i32, i32); 4] {
    let [a, b, _, c, d, ..] = matrix.map(|value| value >> 16);
    let moved = [(0, 0), (3, 0), (3, 2), (0, 2)].map(|(p, q)| (a * p + c * q, b * p + d * q));
    let left = moved.iter().map(|point| point.0).min().unwrap();
    let top = moved.iter().map(|point| point.1).min().unwrap();
    moved.map(|(x, y)| (x - left, y - top))
  }

  #[test]
  fn display_matrices() {
    // Where the top left, top right, bottom right and bottom left corner are to be seen
    for (rotation, flip, expected) in [
      (0, false, [(0, 0), (3, 0), (3, 2), (0, 2)]),
      (90, false, [(2, 0), (2, 3), (0, 3), (0, 0)]),
      (180, false, [(3, 2), (0, 2), (0, 0), (3, 0)]),
      (270, false, [(0, 3), (0, 0), (2, 0), (2, 3)]),
      (0, true, [(3, 0), (0, 0), (0, 2), (3, 2)]),
      (90, true, [(0, 0), (0, 3), (2, 3), (2, 0)]),
      (180, true, [(0, 2), (3, 2), (3, 0), (0, 0)]),
      (270, true, [(2, 3), (2, 0), (0, 0), (0, 3)]),
    ] {
      let orientation = Orientation { rotation, flip };
      let Some(matrix) = orientation.to_display_matrix() else {
        assert_eq!(orientation, Orientation::default());
        continue;
      };
      assert_eq!(corners(&matrix), expected, "{orientation:?}");
      assert_eq!(Orientation::from_display_matrix(&matrix), orientation);
      // Scaled, not quite at a right angle, and moved
      for (scale, error) in [(1, 0), (20_000, 100), (i32::MAX, -9_999)] {
        let mut other = matrix.map(|value| {
          if value == 0 {
            error
          } else {
            value.signum() * scale
          }
        });
        other[2..]
          .iter_mut()
          .step_by(3)
          .for_each(|value| *value = 0);
        (other[6], other[7]) = (i32::MIN, 1080 << 16);
        assert_eq!(
          Orientation::from_display_matrix(&other),
          orientation,
          "{other:?}"
        );
      }
    }
  }

  #[test]
  fn matrices_that_are_no_orientation() {
    const ONE: i32 = 1 << 16;
    for matrix in [
      [0; 9],
      [i32::MIN; 9],
      [i32::MAX; 9],
      // 45 degrees, and 10
      [46_341, 46_341, 0, -46_341, 46_341, 0, 0, 0, 1 << 30],
      [64_540, 11_380, 0, -11_380, 64_540, 0, 0, 0, 1 << 30],
      // Sheared, flat, and with a perspective
      [ONE, ONE / 2, 0, 0, ONE, 0, 0, 0, 1 << 30],
      [ONE, 0, 0, 0, 0, 0, 0, 0, 1 << 30],
      [0, ONE, 0, 0, 0, 0, 0, 0, 1 << 30],
      [0, ONE, 1, -ONE, 0, 0, 0, 0, 1 << 30],
    ] {
      let orientation = Orientation::from_display_matrix(&matrix);
      assert_eq!(orientation, Orientation::default(), "{matrix:?}");
    }
  }

  #[test]
  fn config_members_are_rounded() {
    for (rotation, expected) in [
      (None, 0),
      (Some(90.0), 90),
      (Some(-90.0), 270),
      (Some(46.0), 90),
    ] {
      let orientation = Orientation::from_config(rotation, Some(true));
      assert_eq!((orientation.rotation, orientation.flip), (expected, true));
    }
  }

  /// TIFF data with one directory of these entries: tag, type, number of values, value
  fn tiff(little_endian: bool, entries: &[(u16, u16, u32, u32)]) -> Vec<u8> {
    let short = |v: u16| {
      if little_endian {
        v.to_le_bytes()
      } else {
        v.to_be_bytes()
      }
    };
    let long = |v: u32| {
      if little_endian {
        v.to_le_bytes()
      } else {
        v.to_be_bytes()
      }
    };
    let mut data = if little_endian { b"II" } else { b"MM" }.to_vec();
    data.extend(short(42));
    data.extend(long(8));
    data.extend(directory(little_endian, entries));
    data
  }

  fn directory(little_endian: bool, entries: &[(u16, u16, u32, u32)]) -> Vec<u8> {
    let short = |v: u16| {
      if little_endian {
        v.to_le_bytes()
      } else {
        v.to_be_bytes()
      }
    };
    let long = |v: u32| {
      if little_endian {
        v.to_le_bytes()
      } else {
        v.to_be_bytes()
      }
    };
    let mut data = short(entries.len() as u16).to_vec();
    for &(tag, kind, count, value) in entries {
      data.extend(short(tag));
      data.extend(short(kind));
      data.extend(long(count));
      match kind {
        3 => data.extend([short(value as u16), [0, 0]].concat()),
        _ => data.extend(long(value)),
      }
    }
    data
  }

  fn turned(rotation: u16, flip: bool) -> Orientation {
    Orientation { rotation, flip }
  }

  #[test]
  fn exif_values_turn_like_chrome() {
    let expected = [
      turned(0, false),
      turned(0, true),
      turned(180, false),
      turned(180, true),
      turned(90, true),
      turned(90, false),
      turned(270, true),
      turned(270, false),
    ];
    for little_endian in [true, false] {
      for (value, expected) in (1..).zip(expected) {
        let exif = tiff(little_endian, &[(0x10F, 2, 1, 0), (0x112, 3, 1, value)]);
        assert_eq!(Orientation::from_exif(&exif), expected, "{value}");
      }
    }
  }

  #[test]
  fn avif_transforms_turn_like_chrome() {
    for (irot, imir, expected) in [
      (None, None, turned(0, false)),
      (Some(0), None, turned(0, false)),
      (Some(1), None, turned(270, false)),
      (Some(2), None, turned(180, false)),
      (Some(3), None, turned(90, false)),
      (None, Some(0), turned(180, true)),
      (None, Some(1), turned(0, true)),
      (Some(1), Some(0), turned(90, true)),
      (Some(1), Some(1), turned(270, true)),
      (Some(2), Some(0), turned(0, true)),
      (Some(2), Some(1), turned(180, true)),
      (Some(3), Some(0), turned(270, true)),
      (Some(3), Some(1), turned(90, true)),
    ] {
      assert_eq!(
        Orientation::from_avif(irot, imir),
        expected,
        "{irot:?} {imir:?}"
      );
    }
  }

  #[test]
  fn odd_exif_data_reads_like_in_chrome() {
    let none = turned(0, false);
    let six = turned(90, false);
    let exif = |entries: &[_]| Orientation::from_exif(&tiff(true, entries));
    // Entries that hold none of the values do not count
    for bad in [
      (0x112, 3, 1, 0),
      (0x112, 3, 1, 9),
      (0x112, 3, 1, 0x106),
      (0x112, 4, 1, 3),
      (0x112, 3, 0, 3),
      (0x112, 3, 2, 3),
    ] {
      assert_eq!(exif(&[bad]), none, "{bad:?}");
      assert_eq!(exif(&[bad, (0x112, 3, 1, 6)]), six, "{bad:?}");
    }
    // The Exif directory, which counts where it is listed
    let with_exif = |entries: &[_], exif_entries: &[_]| {
      let mut data = tiff(true, entries);
      data.extend(directory(true, exif_entries));
      Orientation::from_exif(&data)
    };
    assert_eq!(with_exif(&[(0x8769, 4, 1, 22)], &[(0x112, 3, 1, 6)]), six);
    assert_eq!(
      with_exif(&[(0x8769, 4, 1, 34), (0x112, 3, 1, 3)], &[(0x112, 3, 1, 6)]),
      six
    );
    // Itself, or past the end
    for at in [8, 0, 34, u32::MAX] {
      assert_eq!(exif(&[(0x8769, 4, 1, at), (0x112, 3, 1, 6)]), six, "{at}");
    }
  }

  #[test]
  fn hostile_exif_data_is_no_orientation() {
    let good = tiff(true, &[(0x112, 3, 1, 6)]);
    for end in 0..good.len() - 2 {
      Orientation::from_exif(&good[..end]);
    }
    assert_eq!(Orientation::from_exif(&good[..21]), turned(0, false));
    // Where the directory is, and how many entries it says
    for (at, bytes) in [
      (4, [0xFF; 4]),
      (4, [good.len() as u8, 0, 0, 0]),
      (4, [good.len() as u8 - 1, 0, 0, 0]),
    ] {
      let mut bad = good.clone();
      bad[at..at + 4].copy_from_slice(&bytes);
      assert_eq!(Orientation::from_exif(&bad), turned(0, false), "{bytes:?}");
    }
    let mut more = good.clone();
    more[8..10].fill(0xFF);
    assert_eq!(Orientation::from_exif(&more), turned(90, false));
    // Each entry of one large directory leads to it again
    let entries = vec![(0x8769, 4, 1, 8); 65535];
    assert_eq!(
      Orientation::from_exif(&tiff(true, &entries)),
      turned(0, false)
    );
    for magic in [&b"IM"[..], b"ii", b"Ex", b"MM"] {
      let mut bad = good.clone();
      bad[..2].copy_from_slice(magic);
      assert_eq!(Orientation::from_exif(&bad), turned(0, false), "{magic:?}");
    }
  }
}
