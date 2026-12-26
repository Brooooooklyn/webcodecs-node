//! Packed 8-bit RGB pixels to the 8-bit 4:2:0 planes that video encoders take.
//!
//! A luma sample is the rounded result of the matrix. A chroma sample lies in the middle of 2x2
//! pixels and is the rounded result for their mean, as in libyuv, which Chrome's software encoders
//! use. At the odd edge of a picture the last column or row counts twice.
//! The 16-bit weights move no result by more than 0.02 from that of real numbers.
//!
//! x86_64 (SSE2, AVX2) and aarch64 have SIMD paths; wasm32 runs the scalar code.

use crate::isa::{Isa, Level};

#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "x86_64")]
mod x86;

/// Bits after the binary point of a weight.
const FRACTION: u32 = 15;
/// The same of a weighted sum over 2x2 pixels, which is 4 times their mean.
const CHROMA_FRACTION: u32 = FRACTION + 2;

/// A sample is the sum of the first 3 bytes of a pixel, each with its weight, and `offset`,
/// without the fraction.
#[derive(Clone, Copy, Debug)]
struct Weights {
  bytes: [i16; 3],
  /// The value for black, and a half to round
  offset: i32,
}

impl Weights {
  #[inline(always)]
  fn sum(&self, a: i32, b: i32, c: i32) -> i32 {
    let [wa, wb, wc] = self.bytes;
    i32::from(wa) * a + i32::from(wb) * b + i32::from(wc) * c + self.offset
  }
}

/// The matrix from the pixels of one format to YUV.
#[derive(Clone, Copy, Debug)]
pub struct RgbToYuv {
  y: Weights,
  u: Weights,
  v: Weights,
}

/// Where a row of chroma goes.
#[derive(Debug)]
pub enum ChromaRow<'a> {
  /// U and V, as in I420
  Planar(&'a mut [u8], &'a mut [u8]),
  /// U and V in turn, as in NV12
  Interleaved(&'a mut [u8]),
}

impl RgbToYuv {
  /// For the matrix with these weights of red and blue in luma. The first bytes of a pixel are B, G
  /// and R when `bgr`, else R, G and B; its 4th byte is not read.
  pub fn new(kr: f64, kb: f64, full_range: bool, bgr: bool) -> RgbToYuv {
    let (luma, chroma, black) = if full_range {
      (1.0, 1.0, 0)
    } else {
      (219.0 / 255.0, 224.0 / 255.0, 16)
    };
    let fixed = |weight: f64| (weight * f64::from(1 << FRACTION)).round() as i32;
    // Green takes what the others leave, so that white and gray have exactly their values.
    let weights = |r, b, sum: i32, offset: i32, fraction: u32| {
      let mut bytes = [r, sum - r - b, b].map(|weight| weight as i16);
      if bgr {
        bytes.reverse();
      }
      Weights {
        bytes,
        offset: (offset << fraction) + (1 << (fraction - 1)),
      }
    };
    let half = fixed(chroma / 2.0);
    let u_red = fixed(-chroma / 2.0 * kr / (1.0 - kb));
    let v_blue = fixed(-chroma / 2.0 * kb / (1.0 - kr));
    RgbToYuv {
      y: weights(
        fixed(luma * kr),
        fixed(luma * kb),
        fixed(luma),
        black,
        FRACTION,
      ),
      u: weights(u_red, half, 0, 128, CHROMA_FRACTION),
      v: weights(half, v_blue, 0, 128, CHROMA_FRACTION),
    }
  }

  /// The luma of a row of 4-byte pixels. `y` has the samples, and `rgb` at least as many pixels.
  pub fn luma(&self, rgb: &[u8], y: &mut [u8]) {
    self.luma_with(Isa::best(), rgb, y)
  }

  pub(crate) fn luma_with(&self, isa: Isa, rgb: &[u8], y: &mut [u8]) {
    assert!(rgb.len() / 4 >= y.len(), "luma: short source");
    // SAFETY (every SIMD arm here and below): an `Isa` is only made for a level this CPU runs.
    let done = match isa.level() {
      Level::Scalar => 0,
      #[cfg(target_arch = "x86_64")]
      Level::Sse2 | Level::Ssse3 => unsafe { x86::luma_sse2(&self.y, rgb, y) },
      #[cfg(target_arch = "x86_64")]
      Level::Avx2 => unsafe { x86::luma_avx2(&self.y, rgb, y) },
      #[cfg(target_arch = "aarch64")]
      Level::Neon => unsafe { neon::luma(&self.y, rgb, y) },
      #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
      Level::Simd128 => 0,
    };
    let pixels = rgb.as_chunks::<4>().0;
    for (px, y) in pixels[done..].iter().zip(&mut y[done..]) {
      let [a, b, c, _] = *px;
      *y = (self.y.sum(a.into(), b.into(), c.into()) >> FRACTION) as u8;
    }
  }

  /// The chroma of two rows of `width` 4-byte pixels, which are the same row at the odd end of a
  /// picture: `width` / 2 samples, rounded up, of each U and V.
  pub fn chroma(&self, rows: [&[u8]; 2], width: usize, out: ChromaRow) {
    self.chroma_with(Isa::best(), rows, width, out)
  }

  pub(crate) fn chroma_with(&self, isa: Isa, rows: [&[u8]; 2], width: usize, mut out: ChromaRow) {
    let samples = width.div_ceil(2);
    let room = match &out {
      ChromaRow::Planar(u, v) => u.len().min(v.len()),
      ChromaRow::Interleaved(uv) => uv.len() / 2,
    };
    assert!(room >= samples, "chroma: short destination");
    let rows = rows.map(|row| &row[..4 * width]);
    let done = match isa.level() {
      Level::Scalar => 0,
      #[cfg(target_arch = "x86_64")]
      Level::Sse2 | Level::Ssse3 => unsafe { x86::chroma_sse2(self, rows, &mut out) },
      #[cfg(target_arch = "x86_64")]
      Level::Avx2 => unsafe { x86::chroma_avx2(self, rows, &mut out) },
      #[cfg(target_arch = "aarch64")]
      Level::Neon => unsafe { neon::chroma(self, rows, &mut out) },
      #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
      Level::Simd128 => 0,
    };
    let [top, bottom] = rows.map(|row| row.as_chunks::<4>().0);
    for i in done..samples {
      let (left, right) = (2 * i, (2 * i + 1).min(width - 1));
      let square = [top[left], top[right], bottom[left], bottom[right]];
      let sum = |byte: usize| {
        let [a, b, c, d] = square;
        i32::from(a[byte]) + i32::from(b[byte]) + i32::from(c[byte]) + i32::from(d[byte])
      };
      let (a, b, c) = (sum(0), sum(1), sum(2));
      // Up to 256 in full range
      let u = (self.u.sum(a, b, c) >> CHROMA_FRACTION).min(255) as u8;
      let v = (self.v.sum(a, b, c) >> CHROMA_FRACTION).min(255) as u8;
      match &mut out {
        ChromaRow::Planar(us, vs) => (us[i], vs[i]) = (u, v),
        ChromaRow::Interleaved(uv) => [uv[2 * i], uv[2 * i + 1]] = [u, v],
      }
    }
  }
}

/// The 4th bytes of a row of 4-byte pixels.
pub fn fourth_bytes(pixels: &[u8], out: &mut [u8]) {
  // The compiler has a vector loop for this
  for (px, out) in pixels.as_chunks::<4>().0.iter().zip(out) {
    *out = px[3];
  }
}
