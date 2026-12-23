//! x86_64 rows of `yuv420`. Each does whole vectors from the start and returns how many samples
//! it did; the scalar code does the rest.

use core::arch::x86_64::*;

use super::{CHROMA_FRACTION, ChromaRow, FRACTION, RgbToYuv, Weights};
use crate::simd::zip_chunks;
use crate::x86::{load, load32, store, store32};

const LUMA_SHIFT: i32 = FRACTION as i32;
const CHROMA_SHIFT: i32 = CHROMA_FRACTION as i32;

/// The weights of bytes 0 and 2, and of 1 and 3 (which has none), as pairs of 16-bit lanes.
fn pairs(weights: &Weights) -> [i32; 2] {
  let [a, b, c] = weights.bytes;
  let pair = |low: i16, high: i16| i32::from(high) << 16 | i32::from(low as u16);
  [pair(a, c), pair(b, 0)]
}

struct Weights128 {
  pairs: [__m128i; 2],
  offset: __m128i,
}

impl Weights128 {
  #[inline]
  #[target_feature(enable = "sse2")]
  fn new(weights: &Weights) -> Weights128 {
    let [even, odd] = pairs(weights);
    Weights128 {
      pairs: [_mm_set1_epi32(even), _mm_set1_epi32(odd)],
      offset: _mm_set1_epi32(weights.offset),
    }
  }

  /// `Weights::sum` in 32-bit lanes, of `halves` or of sums of them, without the lowest `SHIFT`
  /// bits
  #[inline]
  #[target_feature(enable = "sse2")]
  fn sum<const SHIFT: i32>(&self, [even, odd]: [__m128i; 2]) -> __m128i {
    let sum = _mm_add_epi32(
      _mm_madd_epi16(even, self.pairs[0]),
      _mm_madd_epi16(odd, self.pairs[1]),
    );
    _mm_srli_epi32::<SHIFT>(_mm_add_epi32(sum, self.offset))
  }
}

/// Bytes 0 and 2, and 1 and 3 of the first 4 pixels, as 16-bit lanes
#[inline]
#[target_feature(enable = "sse2")]
fn halves(px: &[u8]) -> [__m128i; 2] {
  let v = load(px);
  [
    _mm_and_si128(v, _mm_set1_epi16(0xFF)),
    _mm_srli_epi16::<8>(v),
  ]
}

#[target_feature(enable = "sse2")]
pub(super) fn luma_sse2(weights: &Weights, rgb: &[u8], y: &mut [u8]) -> usize {
  let weights = Weights128::new(weights);
  16 * zip_chunks::<64, 16>(rgb, y, |s, d| {
    let a = weights.sum::<LUMA_SHIFT>(halves(s));
    let b = weights.sum::<LUMA_SHIFT>(halves(&s[16..]));
    let c = weights.sum::<LUMA_SHIFT>(halves(&s[32..]));
    let e = weights.sum::<LUMA_SHIFT>(halves(&s[48..]));
    let words = [_mm_packs_epi32(a, b), _mm_packs_epi32(c, e)];
    store(d, _mm_packus_epi16(words[0], words[1]));
  })
}

/// `halves` of the sums of a pixel and the one below
#[inline]
#[target_feature(enable = "sse2")]
fn halves_of_rows(top: &[u8], bottom: &[u8]) -> [__m128i; 2] {
  let ([t0, t1], [b0, b1]) = (halves(top), halves(bottom));
  [_mm_add_epi16(t0, b0), _mm_add_epi16(t1, b1)]
}

/// The sums of neighbours in 32-bit lanes (which hold two numbers that stay below 1021)
#[inline]
#[target_feature(enable = "sse2")]
fn add_neighbours(a: __m128i, b: __m128i) -> __m128i {
  let (a, b) = (_mm_castsi128_ps(a), _mm_castsi128_ps(b));
  _mm_add_epi32(
    _mm_castps_si128(_mm_shuffle_ps::<0x88>(a, b)),
    _mm_castps_si128(_mm_shuffle_ps::<0xDD>(a, b)),
  )
}

/// `halves` of the sums of 2x2 pixels, for 8 pixels of each row
#[inline]
#[target_feature(enable = "sse2")]
fn halves_of_squares(top: &[u8], bottom: &[u8]) -> [__m128i; 2] {
  let left = halves_of_rows(top, bottom);
  let right = halves_of_rows(&top[16..], &bottom[16..]);
  [
    add_neighbours(left[0], right[0]),
    add_neighbours(left[1], right[1]),
  ]
}

#[target_feature(enable = "sse2")]
pub(super) fn chroma_sse2(matrix: &RgbToYuv, rows: [&[u8]; 2], out: &mut ChromaRow) -> usize {
  let (u, v) = (Weights128::new(&matrix.u), Weights128::new(&matrix.v));
  let [top, bottom] = rows.map(|row| row.as_chunks::<64>().0);
  for (i, (top, bottom)) in top.iter().zip(bottom).enumerate() {
    let left = halves_of_squares(top, bottom);
    let right = halves_of_squares(&top[32..], &bottom[32..]);
    let us = _mm_packs_epi32(u.sum::<CHROMA_SHIFT>(left), u.sum::<CHROMA_SHIFT>(right));
    let vs = _mm_packs_epi32(v.sum::<CHROMA_SHIFT>(left), v.sum::<CHROMA_SHIFT>(right));
    // U in the low half, V in the high one
    let bytes = _mm_packus_epi16(us, vs);
    let swapped = _mm_shuffle_epi32::<0x4E>(bytes);
    match out {
      ChromaRow::Planar(us, vs) => {
        let (us, vs) = (&mut us[8 * i..][..8], &mut vs[8 * i..][..8]);
        // SAFETY: 8 bytes each; storel takes any alignment.
        unsafe {
          _mm_storel_epi64(us.as_mut_ptr().cast(), bytes);
          _mm_storel_epi64(vs.as_mut_ptr().cast(), swapped);
        }
      }
      ChromaRow::Interleaved(uv) => {
        store(&mut uv[16 * i..], _mm_unpacklo_epi8(bytes, swapped));
      }
    }
  }
  8 * top.len().min(bottom.len())
}

struct Weights256 {
  pairs: [__m256i; 2],
  offset: __m256i,
}

impl Weights256 {
  #[inline]
  #[target_feature(enable = "avx2")]
  fn new(weights: &Weights) -> Weights256 {
    let [even, odd] = pairs(weights);
    Weights256 {
      pairs: [_mm256_set1_epi32(even), _mm256_set1_epi32(odd)],
      offset: _mm256_set1_epi32(weights.offset),
    }
  }

  /// `Weights128::sum` in 8 lanes
  #[inline]
  #[target_feature(enable = "avx2")]
  fn sum<const SHIFT: i32>(&self, [even, odd]: [__m256i; 2]) -> __m256i {
    let sum = _mm256_add_epi32(
      _mm256_madd_epi16(even, self.pairs[0]),
      _mm256_madd_epi16(odd, self.pairs[1]),
    );
    _mm256_srli_epi32::<SHIFT>(_mm256_add_epi32(sum, self.offset))
  }
}

/// `halves` of 8 pixels
#[inline]
#[target_feature(enable = "avx2")]
fn halves_avx2(px: &[u8]) -> [__m256i; 2] {
  let v = load32(px);
  [
    _mm256_and_si256(v, _mm256_set1_epi16(0xFF)),
    _mm256_srli_epi16::<8>(v),
  ]
}

/// The packing of 4 vectors into one leaves their halves in turn: brings them back in order.
#[inline]
#[target_feature(enable = "avx2")]
fn in_order(v: __m256i) -> __m256i {
  _mm256_permutevar8x32_epi32(v, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7))
}

#[target_feature(enable = "avx2")]
pub(super) fn luma_avx2(weights: &Weights, rgb: &[u8], y: &mut [u8]) -> usize {
  let weights = Weights256::new(weights);
  32 * zip_chunks::<128, 32>(rgb, y, |s, d| {
    let a = weights.sum::<LUMA_SHIFT>(halves_avx2(s));
    let b = weights.sum::<LUMA_SHIFT>(halves_avx2(&s[32..]));
    let c = weights.sum::<LUMA_SHIFT>(halves_avx2(&s[64..]));
    let e = weights.sum::<LUMA_SHIFT>(halves_avx2(&s[96..]));
    let words = [_mm256_packs_epi32(a, b), _mm256_packs_epi32(c, e)];
    store32(d, in_order(_mm256_packus_epi16(words[0], words[1])));
  })
}

/// `halves_of_rows` of 8 pixels
#[inline]
#[target_feature(enable = "avx2")]
fn halves_of_rows_avx2(top: &[u8], bottom: &[u8]) -> [__m256i; 2] {
  let ([t0, t1], [b0, b1]) = (halves_avx2(top), halves_avx2(bottom));
  [_mm256_add_epi16(t0, b0), _mm256_add_epi16(t1, b1)]
}

/// `halves_of_squares` for 16 pixels of each row, with the halves of the vectors in turn
#[inline]
#[target_feature(enable = "avx2")]
fn halves_of_squares_avx2(top: &[u8], bottom: &[u8]) -> [__m256i; 2] {
  let left = halves_of_rows_avx2(top, bottom);
  let right = halves_of_rows_avx2(&top[32..], &bottom[32..]);
  [
    _mm256_hadd_epi32(left[0], right[0]),
    _mm256_hadd_epi32(left[1], right[1]),
  ]
}

#[target_feature(enable = "avx2")]
pub(super) fn chroma_avx2(matrix: &RgbToYuv, rows: [&[u8]; 2], out: &mut ChromaRow) -> usize {
  let (u, v) = (Weights256::new(&matrix.u), Weights256::new(&matrix.v));
  let [top, bottom] = rows.map(|row| row.as_chunks::<128>().0);
  for (i, (top, bottom)) in top.iter().zip(bottom).enumerate() {
    let left = halves_of_squares_avx2(top, bottom);
    let right = halves_of_squares_avx2(&top[64..], &bottom[64..]);
    let us = _mm256_packs_epi32(u.sum::<CHROMA_SHIFT>(left), u.sum::<CHROMA_SHIFT>(right));
    let vs = _mm256_packs_epi32(v.sum::<CHROMA_SHIFT>(left), v.sum::<CHROMA_SHIFT>(right));
    // The first 8 U and V in the low half, the others in the high one
    let bytes = _mm256_packus_epi16(in_order(us), in_order(vs));
    match out {
      ChromaRow::Planar(us, vs) => {
        let bytes = _mm256_permute4x64_epi64::<0xD8>(bytes);
        store(&mut us[16 * i..], _mm256_castsi256_si128(bytes));
        store(&mut vs[16 * i..], _mm256_extracti128_si256::<1>(bytes));
      }
      ChromaRow::Interleaved(uv) => {
        let swapped = _mm256_shuffle_epi32::<0x4E>(bytes);
        store32(&mut uv[32 * i..], _mm256_unpacklo_epi8(bytes, swapped));
      }
    }
  }
  16 * top.len().min(bottom.len())
}
