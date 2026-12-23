//! Readers over untrusted bytes. Each gives `None` rather than read past the end.

use std::borrow::Cow;

/// What is left of some data, taken from the front.
#[derive(Debug, Clone, Copy)]
pub struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
  pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
    let (taken, rest) = self.0.split_at_checked(count)?;
    self.0 = rest;
    Some(taken)
  }

  pub fn u8(&mut self) -> Option<u8> {
    self.take(1).map(|bytes| bytes[0])
  }

  pub fn u16(&mut self) -> Option<u16> {
    self
      .take(2)
      .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
  }

  /// Data behind its 16-bit length.
  pub fn u16_prefixed(&mut self) -> Option<&'a [u8]> {
    let length = self.u16()?;
    self.take(length.into())
  }

  /// A leb128() value of AV1, which has at most 32 bits in 8 bytes.
  pub fn leb128(&mut self) -> Option<usize> {
    let mut value = 0u64;
    for i in 0..8 {
      let byte = self.u8()?;
      value |= u64::from(byte & 0x7f) << (i * 7);
      if byte & 0x80 == 0 {
        return usize::try_from(u32::try_from(value).ok()?).ok();
      }
    }
    None
  }
}

/// The payload of a NAL unit without its emulation prevention bytes.
pub fn unescape(payload: &[u8]) -> Vec<u8> {
  let mut data = Vec::with_capacity(payload.len());
  let mut zeros = 0;
  for &byte in payload {
    if zeros >= 2 && byte == 3 {
      zeros = 0;
      continue;
    }
    zeros = if byte == 0 { zeros + 1 } else { 0 };
    data.push(byte);
  }
  data
}

/// Reads bits, the most significant one first.
pub struct BitReader<'a> {
  data: Cow<'a, [u8]>,
  position: usize,
}

impl<'a> BitReader<'a> {
  pub fn new(data: &'a [u8]) -> Self {
    Self {
      data: Cow::Borrowed(data),
      position: 0,
    }
  }

  /// Read the first `limit` bytes of a NAL unit payload, which has emulation prevention bytes.
  pub fn of_nal_payload(payload: &[u8], limit: usize) -> Self {
    let data = unescape(&payload[..payload.len().min(limit)]);
    Self {
      data: Cow::Owned(data),
      position: 0,
    }
  }

  pub fn bit(&mut self) -> Option<bool> {
    let byte = *self.data.get(self.position / 8)?;
    let bit = byte >> (7 - self.position % 8) & 1 != 0;
    self.position += 1;
    Some(bit)
  }

  /// At most 32 bits.
  pub fn bits(&mut self, count: u32) -> Option<u32> {
    (0..count).try_fold(0u32, |value, _| Some(value << 1 | u32::from(self.bit()?)))
  }

  pub fn u8(&mut self) -> Option<u8> {
    self.bits(8).map(|value| value as u8)
  }

  /// Leave out any number of bits. Reading fails then if they were not there.
  pub fn skip(&mut self, count: usize) {
    self.position = self.position.saturating_add(count);
  }

  /// Exp-Golomb code: ue(v) of H.264 and HEVC, uvlc() of AV1.
  pub fn ue(&mut self) -> Option<u32> {
    let mut zeros = 0;
    while !self.bit()? {
      zeros += 1;
      if zeros > 31 {
        return None;
      }
    }
    Some((1u32 << zeros) - 1 + self.bits(zeros)?)
  }

  /// se(v)
  pub fn se(&mut self) -> Option<i32> {
    let code = i64::from(self.ue()?);
    let magnitude = (code + 1) / 2;
    i32::try_from(if code % 2 == 0 { -magnitude } else { magnitude }).ok()
  }
}

/// Writes the bits of the parameter sets that tests need.
#[cfg(test)]
#[derive(Default)]
pub struct Bits(Vec<bool>);

#[cfg(test)]
impl Bits {
  pub(crate) fn u(mut self, value: u32, count: u32) -> Self {
    self
      .0
      .extend((0..count).rev().map(|bit| value >> bit & 1 != 0));
    self
  }

  pub(crate) fn ue(self, value: u32) -> Self {
    let bits = (value + 1).ilog2();
    self.u(0, bits).u(value + 1, bits + 1)
  }

  /// The NAL unit: `header`, then the bits with trailing bits and emulation prevention.
  pub(crate) fn nal(self, header: &[u8]) -> Vec<u8> {
    let mut bits = self.u(1, 1).0;
    bits.resize(bits.len().next_multiple_of(8), false);
    let mut nal = header.to_vec();
    let mut zeros = 0;
    for byte in bits.chunks(8) {
      let byte = byte.iter().fold(0, |byte, bit| byte << 1 | u8::from(*bit));
      if zeros == 2 && byte <= 3 {
        nal.push(3);
        zeros = 0;
      }
      zeros = if byte == 0 { zeros + 1 } else { 0 };
      nal.push(byte);
    }
    nal
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bits_and_golomb_codes() {
    let mut r = BitReader::new(&[0b1010_0110, 0b0100_0101]);
    assert_eq!(r.bits(3), Some(0b101));
    assert_eq!(r.ue(), Some(5)); // 00110
    assert_eq!(r.ue(), Some(1)); // 010
    assert_eq!(r.se(), Some(-2)); // 00101
    r.skip(40);
    assert_eq!(r.bit(), None);
    // 32 zeros are no code
    assert_eq!(BitReader::new(&[0, 0, 0, 0, 0xff]).ue(), None);
    assert_eq!(BitReader::new(&[0, 0, 0, 1]).ue(), None);
  }

  #[test]
  fn written_bits_read_back() {
    let nal = Bits::default().ue(7).u(0, 24).ue(0).nal(&[0x67]);
    assert_eq!(nal, [0x67, 0x10, 0, 0, 3, 1, 0x80]);
    let mut r = BitReader::of_nal_payload(&nal[1..], 100);
    assert_eq!((r.ue(), r.bits(24), r.ue()), (Some(7), Some(0), Some(0)));
  }

  #[test]
  fn leb128_values_have_32_bits() {
    let read = |data: &[u8]| Bytes(data).leb128();
    assert_eq!(read(&[0x05]), Some(5));
    assert_eq!(read(&[0xe5, 0x8e, 0x26]), Some(624_485));
    // longer than needed, as encoders write a size they do not know yet
    assert_eq!(read(&[0x85, 0x80, 0x00]), Some(5));
    assert_eq!(
      read(&[0xff, 0xff, 0xff, 0xff, 0x0f]),
      Some(u32::MAX as usize)
    );
    assert_eq!(read(&[0xff, 0xff, 0xff, 0xff, 0x1f]), None);
    assert_eq!(read(&[0x80; 9]), None);
    assert_eq!(read(&[0x80]), None);
  }
}
