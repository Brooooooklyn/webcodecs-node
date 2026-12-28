//! AAC-LC framing: ADTS headers

use crate::codec::{CodecError, CodecResult};

/// The sample rates that have a number in MPEG-4 audio
pub const SAMPLE_RATES: [u32; 13] = [
  96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
  7_350,
];

/// The number of a sample rate in MPEG-4 audio, if it has one
pub fn sample_rate_index(sample_rate: u32) -> Option<u8> {
  let index = SAMPLE_RATES.iter().position(|&rate| rate == sample_rate)?;
  Some(index as u8)
}

/// The number of the default channel order for this many channels, if there is one
pub fn channel_configuration(channels: u32) -> Option<u8> {
  match channels {
    1..=6 => Some(channels as u8),
    8 => Some(7),
    _ => None,
  }
}

const ADTS_HEADER_SIZE: usize = 7;

/// Writes the header that makes each frame decodable on its own
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdtsHeader {
  sample_rate_index: u8,
  channel_configuration: u8,
}

impl AdtsHeader {
  /// None for a stream an ADTS header cannot describe
  pub fn new(sample_rate: u32, channels: u32) -> Option<Self> {
    Some(Self {
      sample_rate_index: sample_rate_index(sample_rate)?,
      channel_configuration: channel_configuration(channels)?,
    })
  }

  /// The frame behind its header
  pub fn wrap(&self, frame: &[u8]) -> CodecResult<Vec<u8>> {
    const MAX_ADTS_FRAME_SIZE: usize = (1 << 13) - 1;
    let size = frame.len().checked_add(ADTS_HEADER_SIZE).ok_or_else(|| {
      CodecError::InvalidState(format!(
        "ADTS frame too large: {} payload bytes",
        frame.len()
      ))
    })?;
    if size > MAX_ADTS_FRAME_SIZE {
      return Err(CodecError::InvalidState(format!(
        "ADTS frame too large: {size} bytes (max {MAX_ADTS_FRAME_SIZE})"
      )));
    }
    // MPEG-4 with no CRC, AAC-LC, unknown buffer fullness, one frame
    let header = [
      0xff,
      0xf1,
      (1 << 6) | (self.sample_rate_index << 2) | (self.channel_configuration >> 2),
      (self.channel_configuration << 6) | (size >> 11) as u8,
      (size >> 3) as u8,
      ((size << 5) as u8) | 0x1f,
      0xfc,
    ];
    let mut data = Vec::with_capacity(size);
    data.extend_from_slice(&header);
    data.extend_from_slice(frame);
    Ok(data)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn adts_header_fields() {
    let frame = vec![0xaa; 300];
    let data = AdtsHeader::new(44_100, 2).unwrap().wrap(&frame).unwrap();
    assert_eq!(&data[7..], &frame[..]);
    assert_eq!(&data[..2], [0xff, 0xf1]);
    // profile 1 (LC), index 4, channel configuration 2
    assert_eq!(data[2], 0b0101_0000);
    let size = ((data[3] as usize & 3) << 11) | ((data[4] as usize) << 3) | (data[5] as usize >> 5);
    assert_eq!(size, 307);
    assert_eq!(data[3] >> 6, 2);
  }

  #[test]
  fn adts_rejects_oversize_frame() {
    let header = AdtsHeader::new(48_000, 2).unwrap();
    let max_payload = (1 << 13) - 1 - ADTS_HEADER_SIZE;
    let exact = header.wrap(&vec![0u8; max_payload]).unwrap();
    assert_eq!(exact.len(), (1 << 13) - 1);
    let encoded_size =
      ((exact[3] as usize & 3) << 11) | ((exact[4] as usize) << 3) | (exact[5] as usize >> 5);
    assert_eq!(encoded_size, (1 << 13) - 1);

    let err = header.wrap(&vec![0u8; max_payload + 1]).unwrap_err();
    assert!(matches!(err, CodecError::InvalidState(_)));
  }

  #[test]
  fn adts_describes_only_table_values() {
    assert!(AdtsHeader::new(48_000, 6).is_some());
    assert!(AdtsHeader::new(48_000, 7).is_none());
    assert_eq!(AdtsHeader::new(48_000, 8).unwrap().channel_configuration, 7);
    assert!(AdtsHeader::new(48_001, 2).is_none());
  }
}
