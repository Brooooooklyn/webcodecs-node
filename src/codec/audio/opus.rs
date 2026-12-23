//! Opus packets (RFC 6716) and the identification header (RFC 7845)

/// Shortest identification header: magic, version, channel count, pre-skip,
/// input sample rate, output gain and channel mapping family
const HEAD_SIZE: usize = 19;

/// Fields of an identification header that decide how to decode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusHead {
  pub channels: u8,
  /// Samples at 48 kHz that decoding produces before the real audio
  pub pre_skip: u16,
}

impl OpusHead {
  /// None for data that is not an identification header
  pub fn parse(data: &[u8]) -> Option<Self> {
    if data.len() < HEAD_SIZE || !data.starts_with(b"OpusHead") {
      return None;
    }
    Some(Self {
      channels: data[9],
      pre_skip: u16::from_le_bytes([data[10], data[11]]),
    })
  }
}

/// Write the sample rate of the original input into an identification header.
/// Decoders ignore it; it says what was encoded.
pub fn set_input_sample_rate(head: &mut [u8], sample_rate: u32) {
  if head.len() >= HEAD_SIZE {
    head[12..16].copy_from_slice(&sample_rate.to_le_bytes());
  }
}

/// The encoder has nothing to say about this frame (discontinuous transmission)
pub fn is_untransmitted(packet: &[u8]) -> bool {
  packet.len() <= 2
}

/// Consecutive packets merged into one
#[derive(Debug, PartialEq, Eq)]
pub struct MergedPacket {
  pub data: Vec<u8>,
  /// How many of the input packets it holds
  pub count: usize,
}

/// Merge packets that hold consecutive audio into as few packets as the format
/// allows. All frames of a packet share one configuration, so a change of mode,
/// bandwidth or channel count starts a new packet. None when a packet cannot be
/// parsed.
pub fn merge(packets: &[Vec<u8>]) -> Option<Vec<MergedPacket>> {
  let mut merged = Vec::new();
  let mut rest = packets;
  while let Some((first, following)) = rest.split_first() {
    let configuration = first.first()? >> 2;
    let count = 1
      + following
        .iter()
        .take_while(|packet| packet.first().is_some_and(|toc| toc >> 2 == configuration))
        .count();
    let (group, tail) = rest.split_at(count);
    rest = tail;
    merged.push(MergedPacket {
      data: if count == 1 {
        first.clone()
      } else {
        pack(configuration << 2, group)?
      },
      count,
    });
  }
  Some(merged)
}

/// One code 3 packet (RFC 6716, section 3.2.5) with the frames of all packets
fn pack(configuration: u8, packets: &[Vec<u8>]) -> Option<Vec<u8>> {
  let mut frames = Vec::new();
  for packet in packets {
    frames.extend(split_frames(packet)?);
  }
  // Six bits, and no more than 120 ms of 2.5 ms frames
  if frames.len() > 48 {
    return None;
  }
  let constant = frames.windows(2).all(|pair| pair[0].len() == pair[1].len());
  let size: usize = frames.iter().map(|frame| frame.len() + 2).sum();
  let mut data = Vec::with_capacity(2 + size);
  data.push(configuration | 3);
  data.push(frames.len() as u8 | if constant { 0 } else { 0x80 });
  if !constant {
    for frame in &frames[..frames.len() - 1] {
      push_length(&mut data, frame.len());
    }
  }
  for frame in frames {
    data.extend_from_slice(frame);
  }
  Some(data)
}

/// The compressed frames of a packet, without its padding
fn split_frames(packet: &[u8]) -> Option<Vec<&[u8]>> {
  let (&toc, body) = packet.split_first()?;
  match toc & 3 {
    0 => Some(vec![body]),
    1 => split_evenly(body, 2),
    2 => {
      let (length, body) = read_length(body)?;
      (length <= body.len()).then(|| {
        let (first, second) = body.split_at(length);
        vec![first, second]
      })
    }
    _ => {
      let (&header, mut body) = body.split_first()?;
      let count = (header & 0x3f) as usize;
      if count == 0 {
        return None;
      }
      if header & 0x40 != 0 {
        let mut padding = 0usize;
        loop {
          let (&byte, rest) = body.split_first()?;
          body = rest;
          padding += if byte == 255 { 254 } else { byte as usize };
          if byte != 255 {
            break;
          }
        }
        body = body.get(..body.len().checked_sub(padding)?)?;
      }
      if header & 0x80 == 0 {
        return split_evenly(body, count);
      }
      let mut lengths = Vec::with_capacity(count);
      for _ in 1..count {
        let (length, rest) = read_length(body)?;
        lengths.push(length);
        body = rest;
      }
      let mut frames = Vec::with_capacity(count);
      for length in lengths {
        frames.push(body.get(..length)?);
        body = &body[length..];
      }
      frames.push(body);
      Some(frames)
    }
  }
}

fn split_evenly(body: &[u8], count: usize) -> Option<Vec<&[u8]>> {
  if !body.len().is_multiple_of(count) {
    return None;
  }
  let size = body.len() / count;
  Some(
    (0..count)
      .map(|i| &body[i * size..(i + 1) * size])
      .collect(),
  )
}

fn read_length(data: &[u8]) -> Option<(usize, &[u8])> {
  let (&first, rest) = data.split_first()?;
  if first < 252 {
    return Some((first as usize, rest));
  }
  let (&second, rest) = rest.split_first()?;
  Some((second as usize * 4 + first as usize, rest))
}

fn push_length(data: &mut Vec<u8>, length: usize) {
  if length < 252 {
    data.push(length as u8);
  } else {
    let first = 252 + (length & 3);
    data.push(first as u8);
    data.push(((length - first) / 4) as u8);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn packet(configuration: u8, size: usize, fill: u8) -> Vec<u8> {
    let mut data = vec![configuration << 2];
    data.resize(1 + size, fill);
    data
  }

  #[test]
  fn reads_the_identification_header() {
    let mut head = b"OpusHead\x01\x02\x38\x01\x80\xbb\x00\x00\x00\x00\x00".to_vec();
    let expected = OpusHead {
      channels: 2,
      pre_skip: 312,
    };
    assert_eq!(OpusHead::parse(&head), Some(expected));
    assert_eq!(OpusHead::parse(&head[..18]), None);

    set_input_sample_rate(&mut head, 44_100);
    assert_eq!(&head[12..16], &44_100u32.to_le_bytes());
    assert_eq!(OpusHead::parse(&head), Some(expected));

    head[0] = b'X';
    assert_eq!(OpusHead::parse(&head), None);
  }

  #[test]
  fn merged_packets_keep_every_frame() {
    let packets = [
      packet(5, 10, 1),
      packet(5, 251, 2),
      packet(5, 252, 3),
      packet(5, 1275, 4),
      packet(5, 0, 5),
    ];
    let merged = merge(&packets).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].count, 5);
    let expected: Vec<&[u8]> = packets.iter().map(|packet| &packet[1..]).collect();
    assert_eq!(split_frames(&merged[0].data).unwrap(), expected);
    assert_eq!(merged[0].data[0], (5 << 2) | 3);
  }

  #[test]
  fn equal_sizes_need_no_lengths() {
    let merged = merge(&[packet(1, 40, 1), packet(1, 40, 2), packet(1, 40, 3)]).unwrap();
    assert_eq!(merged[0].data.len(), 2 + 3 * 40);
    assert_eq!(merged[0].data[1], 3);
    assert_eq!(split_frames(&merged[0].data).unwrap().len(), 3);
  }

  #[test]
  fn a_new_configuration_starts_a_new_packet() {
    let packets = [packet(1, 4, 1), packet(1, 5, 2), packet(2, 6, 3)];
    let merged = merge(&packets).unwrap();
    let counts: Vec<usize> = merged.iter().map(|packet| packet.count).collect();
    assert_eq!(counts, [2, 1]);
    assert_eq!(merged[1].data, packets[2]);
  }

  #[test]
  fn padding_is_dropped() {
    // Code 3, one frame of three bytes, padded with 254 + 1 bytes
    let mut padded = vec![(9 << 2) | 3, 0x41, 255, 1, 7, 8, 9];
    padded.resize(padded.len() + 255, 0);
    assert_eq!(split_frames(&padded).unwrap(), [&[7u8, 8, 9][..]]);
    let merged = merge(&[padded, packet(9, 3, 1)]).unwrap();
    assert_eq!(merged[0].data, [(9 << 2) | 3, 2, 7, 8, 9, 1, 1, 1]);
  }

  #[test]
  fn malformed_packets_are_refused() {
    assert_eq!(merge(&[Vec::new()]), None);
    assert_eq!(split_frames(&[1, 0, 0, 0]), None);
    assert_eq!(split_frames(&[2, 9, 0]), None);
    assert_eq!(split_frames(&[3, 0]), None);
    assert_eq!(split_frames(&[3, 0x41, 9]), None);
    assert_eq!(split_frames(&[3, 0x82, 9, 0]), None);
  }
}
