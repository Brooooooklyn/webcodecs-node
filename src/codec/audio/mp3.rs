//! The Info/Xing header frame that encoders put before MP3 audio

/// What a header frame says about the audio that follows it
#[derive(Debug, PartialEq, Eq)]
pub struct InfoHeader {
  /// Priming samples the encoder added; None when the header does not say
  pub encoder_delay: Option<u32>,
}

/// Parse an MP3 frame that carries an Info or Xing header instead of audio.
/// None for a frame with audio.
pub fn parse_info_header(frame: &[u8]) -> Option<InfoHeader> {
  let header = u32::from_be_bytes(frame.get(..4)?.try_into().ok()?);
  let is_mpeg1 = header & (3 << 19) == 3 << 19;
  let is_layer3 = header & (3 << 17) == 1 << 17;
  let is_mono = header & (3 << 6) == 3 << 6;
  if header >> 21 != 0x7ff || !is_layer3 {
    return None;
  }
  // The header replaces the audio, so it starts after the side information
  let side_information = match (is_mpeg1, is_mono) {
    (true, false) => 32,
    (true, true) | (false, false) => 17,
    (false, true) => 9,
  };
  let tag = frame.get(4 + side_information..)?;
  if !tag.starts_with(b"Info") && !tag.starts_with(b"Xing") {
    return None;
  }

  // Optional fields: frame count, byte count, seek table and quality
  let flags = u32::from_be_bytes(tag.get(4..8)?.try_into().ok()?);
  let optional = [(1, 4), (2, 4), (4, 100), (8, 4)];
  let offset = 8
    + optional
      .iter()
      .filter(|(flag, _)| flags & flag != 0)
      .map(|(_, size)| size)
      .sum::<usize>();
  // The LAME extension: 9 bytes of encoder name, 12 of gain and rate control,
  // then 12 bits of delay and 12 bits of padding
  let encoder_delay = tag
    .get(offset..offset + 24)
    .filter(|extension| extension[0] != 0)
    .map(|extension| ((extension[21] as u32) << 4) | (extension[22] as u32 >> 4));
  Some(InfoHeader { encoder_delay })
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The start of the header frame FFmpeg's MP3 muxer writes (48 kHz mono)
  fn info_frame(flags: u32, optional: usize) -> Vec<u8> {
    let mut frame = vec![0xff, 0xfb, 0x74, 0xc0];
    frame.resize(4 + 17, 0);
    frame.extend_from_slice(b"Info");
    frame.extend_from_slice(&flags.to_be_bytes());
    frame.resize(frame.len() + optional, 0x2e);
    frame.extend_from_slice(b"Lavc62.28");
    frame.resize(frame.len() + 12, 0);
    frame.extend_from_slice(&[0x24, 0x04, 0x51, 0]);
    frame.resize(288, 0);
    frame
  }

  #[test]
  fn reads_the_encoder_delay() {
    for (flags, optional) in [(0, 0), (1, 4), (0xf, 112)] {
      assert_eq!(
        parse_info_header(&info_frame(flags, optional)),
        Some(InfoHeader {
          encoder_delay: Some(576)
        })
      );
    }
  }

  #[test]
  fn a_header_without_the_extension_has_no_delay() {
    let mut frame = info_frame(0, 0);
    frame[4 + 17 + 8..].fill(0);
    assert_eq!(
      parse_info_header(&frame),
      Some(InfoHeader {
        encoder_delay: None
      })
    );
  }

  #[test]
  fn audio_frames_are_not_headers() {
    let mut frame = info_frame(0, 0);
    frame[4 + 17] = b'J';
    assert_eq!(parse_info_header(&frame), None);
    assert_eq!(parse_info_header(&frame[..3]), None);
    assert_eq!(parse_info_header(b"Info"), None);
  }
}
