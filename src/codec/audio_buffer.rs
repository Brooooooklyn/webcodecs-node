//! Audio samples waiting to fill an encoder frame

use std::ops::Range;

use crate::ffi::AVSampleFormat;

use super::{CodecError, CodecResult, Frame};

/// Consumed bytes a plane may keep at its front before they are cut off
const COMPACT_THRESHOLD: usize = 64 * 1024;

/// Collects samples from frames of any length and hands them out in frames of
/// the length an encoder asks for
pub struct AudioSampleBuffer {
  /// One plane per channel for planar formats, one for all channels otherwise
  planes: Vec<Vec<u8>>,
  /// Bytes at the front of every plane that were handed out already
  consumed: usize,
  /// Bytes one sample of all the plane's channels takes
  stride: usize,
  channels: u32,
  sample_rate: u32,
  format: AVSampleFormat,
  /// FFmpeg channel mask for the frames handed out; None for the default order
  channel_layout: Option<u64>,
}

impl AudioSampleBuffer {
  pub fn new(
    channels: u32,
    sample_rate: u32,
    format: AVSampleFormat,
    channel_layout: Option<u64>,
  ) -> Self {
    let (planes, channels_per_plane) = if format.is_planar() {
      (channels as usize, 1)
    } else {
      (1, channels as usize)
    };
    Self {
      planes: vec![Vec::new(); planes],
      consumed: 0,
      stride: format.bytes_per_sample() * channels_per_plane,
      channels,
      sample_rate,
      format,
      channel_layout,
    }
  }

  /// Samples per channel waiting
  pub fn len(&self) -> usize {
    (self.planes[0].len() - self.consumed) / self.stride
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// Append the samples `range` of a frame that has this buffer's format and channels
  pub fn push(&mut self, frame: &Frame, range: Range<usize>) -> CodecResult<()> {
    if frame.sample_format() != self.format || frame.channels() != self.channels {
      return Err(CodecError::InvalidConfig(format!(
        "expected {} channels of {:?}, got {} of {:?}",
        self.channels,
        self.format,
        frame.channels(),
        frame.sample_format()
      )));
    }
    if range.is_empty() {
      return Ok(());
    }
    self.compact();
    let bytes = range.start * self.stride..range.end * self.stride;
    for (channel, plane) in self.planes.iter_mut().enumerate() {
      let samples = frame
        .audio_channel_data(channel)
        .and_then(|samples| samples.get(bytes.clone()))
        .ok_or_else(|| CodecError::InvalidState("audio frame without data".into()))?;
      plane.extend_from_slice(samples);
    }
    Ok(())
  }

  /// Append silence
  pub fn push_silence(&mut self, samples: usize) {
    self.compact();
    let zero = match self.format {
      AVSampleFormat::U8 | AVSampleFormat::U8p => 0x80,
      _ => 0,
    };
    for plane in &mut self.planes {
      plane.resize(plane.len() + samples * self.stride, zero);
    }
  }

  /// Hand out the next `samples` samples; the buffer must hold that many
  pub fn take(&mut self, samples: usize) -> CodecResult<Frame> {
    if samples > self.len() {
      return Err(CodecError::InvalidState(format!(
        "{} samples wanted, {} buffered",
        samples,
        self.len()
      )));
    }
    let mut frame = Frame::new_audio(samples as u32, self.channels, self.sample_rate, self.format)?;
    if let Some(layout) = self.channel_layout {
      frame.set_channel_layout(layout);
    }
    let range = self.consumed..self.consumed + samples * self.stride;
    for (channel, plane) in self.planes.iter().enumerate() {
      frame
        .audio_channel_data_mut(channel)
        .ok_or(CodecError::AllocationFailed("audio samples"))?
        .copy_from_slice(&plane[range.clone()]);
    }
    self.consumed = range.end;
    Ok(frame)
  }

  /// Samples there is room for without another allocation
  #[cfg(test)]
  pub fn allocated_samples(&self) -> usize {
    self.planes[0].capacity() / self.stride
  }

  /// Cut consumed samples off, seldom enough to keep small frames cheap
  fn compact(&mut self) {
    if self.consumed == self.planes[0].len() {
      for plane in &mut self.planes {
        plane.clear();
      }
      self.consumed = 0;
    } else if self.consumed >= COMPACT_THRESHOLD {
      for plane in &mut self.planes {
        plane.drain(..self.consumed);
      }
      self.consumed = 0;
    }
  }
}

impl std::fmt::Debug for AudioSampleBuffer {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("AudioSampleBuffer")
      .field("channels", &self.channels)
      .field("sample_rate", &self.sample_rate)
      .field("format", &self.format)
      .field("samples", &self.len())
      .finish()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Frame whose samples count up from `first`, channel c offset by 1000 * c
  fn ramp(format: AVSampleFormat, first: i16, samples: u32) -> Frame {
    let mut frame = Frame::new_audio(samples, 2, 48_000, format).unwrap();
    for channel in 0..2usize {
      for i in 0..samples as usize {
        let value = (first + i as i16 + 1000 * channel as i16).to_ne_bytes();
        let (plane, at) = if format.is_planar() {
          (channel, i * 2)
        } else {
          (0, (i * 2 + channel) * 2)
        };
        frame.audio_channel_data_mut(plane).unwrap()[at..at + 2].copy_from_slice(&value);
      }
    }
    frame
  }

  fn same_samples(a: &Frame, b: &Frame) -> bool {
    a.nb_samples() == b.nb_samples()
      && (0..2).all(|channel| a.audio_channel_data(channel) == b.audio_channel_data(channel))
  }

  fn push(buffer: &mut AudioSampleBuffer, frame: &Frame) -> CodecResult<()> {
    buffer.push(frame, 0..frame.nb_samples() as usize)
  }

  #[test]
  fn refills_frames_across_inputs() {
    for format in [AVSampleFormat::S16, AVSampleFormat::S16p] {
      let mut buffer = AudioSampleBuffer::new(2, 48_000, format, None);
      assert!(buffer.is_empty());
      push(&mut buffer, &ramp(format, 0, 100)).unwrap();
      push(&mut buffer, &ramp(format, 100, 50)).unwrap();
      assert_eq!(buffer.len(), 150);
      assert!(same_samples(
        &buffer.take(120).unwrap(),
        &ramp(format, 0, 120)
      ));
      assert!(buffer.take(31).is_err());
      push(&mut buffer, &ramp(format, 150, 10)).unwrap();
      assert!(same_samples(
        &buffer.take(40).unwrap(),
        &ramp(format, 120, 40)
      ));
      assert!(buffer.is_empty());
      buffer.push(&ramp(format, 0, 100), 10..30).unwrap();
      assert!(same_samples(
        &buffer.take(20).unwrap(),
        &ramp(format, 10, 20)
      ));
      assert!(buffer.push(&ramp(format, 0, 100), 90..101).is_err());
    }
  }

  #[test]
  fn long_runs_do_not_keep_consumed_samples() {
    let mut buffer = AudioSampleBuffer::new(2, 48_000, AVSampleFormat::S16, None);
    push(&mut buffer, &ramp(AVSampleFormat::S16, 0, 1)).unwrap();
    for _ in 0..200 {
      push(&mut buffer, &ramp(AVSampleFormat::S16, 1, 1000)).unwrap();
      buffer.take(1000).unwrap();
    }
    assert_eq!(buffer.len(), 1);
    assert!(buffer.planes[0].len() <= COMPACT_THRESHOLD + 2 * 4000);
  }

  #[test]
  fn silence_of_unsigned_samples_is_the_midpoint() {
    let mut buffer = AudioSampleBuffer::new(1, 8_000, AVSampleFormat::U8, None);
    buffer.push_silence(3);
    let frame = buffer.take(3).unwrap();
    assert_eq!(frame.audio_channel_data(0).unwrap(), [0x80; 3]);
  }

  #[test]
  fn other_formats_and_channel_counts_are_refused() {
    let mut buffer = AudioSampleBuffer::new(1, 48_000, AVSampleFormat::S16, None);
    assert!(push(&mut buffer, &ramp(AVSampleFormat::S16, 0, 4)).is_err());
    let mut buffer = AudioSampleBuffer::new(2, 48_000, AVSampleFormat::S16p, None);
    assert!(push(&mut buffer, &ramp(AVSampleFormat::S16, 0, 4)).is_err());
  }
}
