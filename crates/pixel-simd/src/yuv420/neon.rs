//! aarch64 NEON rows of `yuv420`. Each does whole vectors from the start and returns how many
//! samples it did; the scalar code does the rest.

use core::arch::aarch64::*;

use super::{CHROMA_FRACTION, ChromaRow, FRACTION, RgbToYuv, Weights};
use crate::neon::store;
use crate::simd::zip_chunks;

/// The first 3 bytes of 16 pixels, each in a vector.
#[inline]
#[target_feature(enable = "neon")]
fn load_pixels(src: &[u8]) -> [uint8x16_t; 3] {
  let src = &src[..64];
  // SAFETY: 64 bytes; vld4q takes any alignment.
  let uint8x16x4_t(a, b, c, _) = unsafe { vld4q_u8(src.as_ptr()) };
  [a, b, c]
}

/// `Weights::sum` of 8 pixels, or of 8 sums of 2x2 of them, without the lowest `SHIFT` bits. The
/// rest fits 16 bits.
#[inline]
#[target_feature(enable = "neon")]
fn weighted<const SHIFT: i32>(weights: &Weights, bytes: [uint16x8_t; 3]) -> int16x8_t {
  let (mut low, mut high) = (vdupq_n_s32(weights.offset), vdupq_n_s32(weights.offset));
  for (bytes, weight) in bytes.into_iter().zip(weights.bytes) {
    let bytes = vreinterpretq_s16_u16(bytes);
    low = vmlal_n_s16(low, vget_low_s16(bytes), weight);
    high = vmlal_high_n_s16(high, bytes, weight);
  }
  vshrn_high_n_s32::<SHIFT>(vshrn_n_s32::<SHIFT>(low), high)
}

#[target_feature(enable = "neon")]
pub(super) fn luma(weights: &Weights, rgb: &[u8], y: &mut [u8]) -> usize {
  const SHIFT: i32 = FRACTION as i32;
  16 * zip_chunks::<64, 16>(rgb, y, |s, d| {
    let [a, b, c] = load_pixels(s);
    let low = [
      vmovl_u8(vget_low_u8(a)),
      vmovl_u8(vget_low_u8(b)),
      vmovl_u8(vget_low_u8(c)),
    ];
    let high = [vmovl_high_u8(a), vmovl_high_u8(b), vmovl_high_u8(c)];
    let low = vqmovun_s16(weighted::<SHIFT>(weights, low));
    store(d, vqmovun_high_s16(low, weighted::<SHIFT>(weights, high)));
  })
}

/// The sums of 2x2 pixels, for 16 pixels of each row
#[inline]
#[target_feature(enable = "neon")]
fn squares(top: &[u8], bottom: &[u8]) -> [uint16x8_t; 3] {
  let (top, bottom) = (load_pixels(top), load_pixels(bottom));
  [
    vpadalq_u8(vpaddlq_u8(top[0]), bottom[0]),
    vpadalq_u8(vpaddlq_u8(top[1]), bottom[1]),
    vpadalq_u8(vpaddlq_u8(top[2]), bottom[2]),
  ]
}

/// The samples of U or V for 16 `squares`
#[inline]
#[target_feature(enable = "neon")]
fn chroma_samples(weights: &Weights, left: [uint16x8_t; 3], right: [uint16x8_t; 3]) -> uint8x16_t {
  // A narrowing shift ends at 16 bits: the rest comes with the narrowing to bytes.
  const REST: i32 = CHROMA_FRACTION as i32 - 16;
  let left = vqshrun_n_s16::<REST>(weighted::<16>(weights, left));
  vqshrun_high_n_s16::<REST>(left, weighted::<16>(weights, right))
}

#[target_feature(enable = "neon")]
pub(super) fn chroma(matrix: &RgbToYuv, rows: [&[u8]; 2], out: &mut ChromaRow) -> usize {
  let [top, bottom] = rows.map(|row| row.as_chunks::<128>().0);
  for (i, (top, bottom)) in top.iter().zip(bottom).enumerate() {
    let left = squares(top, bottom);
    let right = squares(&top[64..], &bottom[64..]);
    let u = chroma_samples(&matrix.u, left, right);
    let v = chroma_samples(&matrix.v, left, right);
    match out {
      ChromaRow::Planar(us, vs) => {
        store(&mut us[16 * i..], u);
        store(&mut vs[16 * i..], v);
      }
      ChromaRow::Interleaved(uv) => {
        store(&mut uv[32 * i..], vzip1q_u8(u, v));
        store(&mut uv[32 * i + 16..], vzip2q_u8(u, v));
      }
    }
  }
  16 * top.len().min(bottom.len())
}
