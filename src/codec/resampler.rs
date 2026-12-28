//! Safe wrapper around FFmpeg SwrContext
//!
//! Provides audio resampling and format conversion functionality.

use crate::ffi::{
  self, AVChannelLayout, AVSampleFormat, SwrContext,
  swresample::{
    av_channel_layout_default, av_channel_layout_from_mask, av_channel_layout_uninit,
    swr_alloc_set_opts2, swr_convert, swr_free, swr_get_out_samples, swr_init, swr_inject_silence,
    swr_set_matrix,
  },
};
use std::ops::Range;
use std::ptr::NonNull;

use super::{CodecError, CodecResult, Frame};

/// What the samples on one side of a conversion look like
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSpec {
  pub channels: u32,
  pub sample_rate: u32,
  pub format: AVSampleFormat,
}

impl AudioSpec {
  pub fn of_frame(frame: &Frame) -> Self {
    Self {
      channels: frame.channels(),
      sample_rate: frame.sample_rate(),
      format: frame.sample_format(),
    }
  }
}

/// Safe wrapper around SwrContext for audio resampling and format conversion
pub struct Resampler {
  ptr: NonNull<SwrContext>,
  source: AudioSpec,
  target: AudioSpec,
  /// Samples taken in and given out so far
  received: u64,
  produced: u64,
}

impl Resampler {
  /// Create a resampler from `source` to `target`
  ///
  /// `target_layout` is the channel mask of the target, None for FFmpeg's
  /// default order. With equal channel counts every channel is passed through
  /// unchanged, whatever the layouts are called.
  pub fn new(
    source: AudioSpec,
    target: AudioSpec,
    target_layout: Option<u64>,
  ) -> CodecResult<Self> {
    let source_layout = target_layout.filter(|_| source.channels == target.channels);
    let source_layout = ChannelLayout::new(source.channels, source_layout)?;
    let target_layout = ChannelLayout::new(target.channels, target_layout)?;

    let mut ctx: *mut SwrContext = std::ptr::null_mut();
    ffi::check_error(unsafe {
      swr_alloc_set_opts2(
        &mut ctx,
        &target_layout.0,
        target.format.as_raw(),
        target.sample_rate as i32,
        &source_layout.0,
        source.format.as_raw(),
        source.sample_rate as i32,
        0,
        std::ptr::null_mut(),
      )
    })?;
    let ptr = NonNull::new(ctx).ok_or(CodecError::AllocationFailed("SwrContext"))?;
    // Owns the context from here on, so a failing init frees it
    let resampler = Self {
      ptr,
      source,
      target,
      received: 0,
      produced: 0,
    };
    // As the Web Audio specification and Chrome do it. swresample makes mono
    // quieter, and stereo louder than full scale when the samples are floats.
    let matrix = match (source.channels, target.channels) {
      (1, 2) => Some([1.0, 1.0]),
      (2, 1) => Some([0.5, 0.5]),
      _ => None,
    };
    if let Some(matrix) = matrix {
      // SAFETY: the matrix has a weight for each pair of channels
      ffi::check_error(unsafe {
        swr_set_matrix(ptr.as_ptr(), matrix.as_ptr(), source.channels as i32)
      })?;
    }
    ffi::check_error(unsafe { swr_init(ptr.as_ptr()) })?;
    Ok(resampler)
  }

  pub fn source(&self) -> AudioSpec {
    self.source
  }

  /// Convert the samples `range` of a frame with the source spec. Rate conversion
  /// holds samples back until more arrive, so the result can be shorter, even empty.
  pub fn convert(&mut self, frame: &Frame, range: Range<usize>) -> CodecResult<Frame> {
    if AudioSpec::of_frame(frame) != self.source || range.end > frame.nb_samples() as usize {
      return Err(CodecError::InvalidConfig(format!(
        "resampler for {:?} fed with samples {range:?} of {} of {:?}",
        self.source,
        frame.nb_samples(),
        AudioSpec::of_frame(frame)
      )));
    }
    let stride = self.source.format.bytes_per_sample()
      * (self.source.channels as usize / plane_count(self.source));
    let planes: Vec<*const u8> = (0..plane_count(self.source))
      .map(|plane| frame.audio_data(plane).wrapping_add(range.start * stride))
      .collect();
    self.run(planes.as_ptr(), range.len() as i32)
  }

  /// The samples held back, so that all of the audio has come out. The resampler
  /// cannot convert more audio afterwards.
  pub fn drain(mut self) -> CodecResult<Frame> {
    let (source, target) = (
      self.source.sample_rate as u64,
      self.target.sample_rate as u64,
    );
    let missing = missing_samples(self.received, self.produced, source, target);
    // More than the taps of swresample's filter, which grows with the rate ratio.
    // Nothing comes out before audio fills it, not even at the end, so silence
    // has to follow audio that is shorter.
    let filter = 64 * source.div_ceil(target);
    if source != target && self.received < filter {
      ffi::check_error(unsafe { swr_inject_silence(self.ptr.as_ptr(), filter as i32) })?;
    }
    let mut rest = self.run(std::ptr::null(), 0)?;
    rest.truncate_samples(u32::try_from(missing).unwrap_or(u32::MAX));
    Ok(rest)
  }

  /// `input_planes` points to one pointer per source plane with `input_samples` samples each. It
  /// is null to ask for the held samples.
  fn run(&mut self, input_planes: *const *const u8, input_samples: i32) -> CodecResult<Frame> {
    let capacity = unsafe { swr_get_out_samples(self.ptr.as_ptr(), input_samples) };
    ffi::check_error(capacity)?;
    let mut output = Frame::new_audio(
      // A frame needs a buffer even when nothing comes out
      capacity.max(1) as u32,
      self.target.channels,
      self.target.sample_rate,
      self.target.format,
    )?;

    let mut output_planes: Vec<*mut u8> = (0..plane_count(self.target))
      .map(|plane| output.audio_data_mut(plane))
      .collect();
    // SAFETY: both arrays hold one pointer per plane, the callers checked the
    // length of the input, and the output planes have room for `capacity` samples.
    let converted = unsafe {
      swr_convert(
        self.ptr.as_ptr(),
        output_planes.as_mut_ptr(),
        capacity,
        input_planes,
        input_samples,
      )
    };
    ffi::check_error(converted)?;
    output.truncate_samples(converted as u32);
    self.received += input_samples as u64;
    self.produced += converted as u64;
    Ok(output)
  }
}

fn missing_samples(received: u64, produced: u64, source: u64, target: u64) -> u128 {
  (u128::from(received) * u128::from(target))
    .div_ceil(u128::from(source))
    .saturating_sub(u128::from(produced))
}

fn plane_count(spec: AudioSpec) -> usize {
  if spec.format.is_planar() {
    spec.channels as usize
  } else {
    1
  }
}

/// Channel layout that frees what FFmpeg may have allocated for it
struct ChannelLayout(AVChannelLayout);

impl ChannelLayout {
  fn new(channels: u32, mask: Option<u64>) -> CodecResult<Self> {
    let mut layout = Self(unsafe { std::mem::zeroed() });
    match mask {
      // swresample goes by the layout, and would read or write channels that a frame does not have.
      Some(mask) if mask.count_ones() != channels => {
        return Err(CodecError::InvalidConfig(format!(
          "channel mask {mask:#x} for {channels} channels"
        )));
      }
      Some(mask) => {
        ffi::check_error(unsafe { av_channel_layout_from_mask(&mut layout.0, mask) })?;
      }
      None => unsafe { av_channel_layout_default(&mut layout.0, channels as i32) },
    }
    Ok(layout)
  }
}

impl Drop for ChannelLayout {
  fn drop(&mut self) {
    unsafe { av_channel_layout_uninit(&mut self.0) }
  }
}

impl Drop for Resampler {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      swr_free(&mut ptr);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn spec(channels: u32, sample_rate: u32, format: AVSampleFormat) -> AudioSpec {
    AudioSpec {
      channels,
      sample_rate,
      format,
    }
  }

  fn frame(spec: AudioSpec, samples: u32) -> Frame {
    let mut frame =
      Frame::new_audio(samples, spec.channels, spec.sample_rate, spec.format).unwrap();
    for plane in 0..plane_count(spec) {
      frame.audio_channel_data_mut(plane).unwrap().fill(0);
    }
    frame
  }

  fn convert_all(resampler: &mut Resampler, input: &Frame) -> CodecResult<Frame> {
    resampler.convert(input, 0..input.nb_samples() as usize)
  }

  #[test]
  fn a_layout_has_the_channels_of_the_target() {
    let [stereo, quad] = [2, 4].map(|channels| spec(channels, 48000, AVSampleFormat::Fltp));
    let four = Some(0x33);
    assert!(Resampler::new(stereo, quad, four).is_ok());
    assert!(Resampler::new(stereo, stereo, four).is_err());
    assert!(Resampler::new(quad, stereo, four).is_err());
  }

  #[test]
  fn rate_conversion_loses_nothing() {
    let source = spec(2, 44_100, AVSampleFormat::Fltp);
    let target = spec(2, 48_000, AVSampleFormat::S16);
    let mut resampler = Resampler::new(source, target, None).unwrap();
    let mut samples = 0;
    for _ in 0..10 {
      let input = frame(source, 441);
      samples += convert_all(&mut resampler, &input).unwrap().nb_samples();
    }
    assert!(samples < 4800);
    samples += resampler.drain().unwrap().nb_samples();
    assert!((4800..=4801).contains(&samples), "{samples}");
  }

  #[test]
  fn short_audio_comes_out_whole() {
    for (from, to) in [(44_100, 48_000), (48_000, 8_000), (8_000, 192_000)] {
      let source = spec(1, from, AVSampleFormat::Flt);
      let target = spec(1, to, AVSampleFormat::Flt);
      for received in (1..400).chain([1_000, 10_000]) {
        let mut input = frame(source, received);
        for bytes in input
          .audio_channel_data_mut(0)
          .unwrap()
          .as_chunks_mut::<4>()
          .0
        {
          bytes.copy_from_slice(&0.5f32.to_ne_bytes());
        }
        let mut resampler = Resampler::new(source, target, None).unwrap();
        let converted = convert_all(&mut resampler, &input).unwrap().nb_samples();
        let rest = resampler.drain().unwrap();
        let expected = received as f64 * to as f64 / from as f64;
        let samples = (converted + rest.nb_samples()) as f64;
        assert!(
          (samples - expected).abs() < 1.0,
          "{received} samples from {from} to {to} Hz: {samples}, not {expected}"
        );
        if converted == 0 {
          let first = &rest.audio_channel_data(0).unwrap()[..4];
          let first = f32::from_ne_bytes(first.try_into().unwrap());
          assert!(
            first > 0.05,
            "{received} samples from {from} to {to} Hz: {first}"
          );
        }
      }
    }
  }

  #[test]
  fn mono_and_stereo_keep_their_level() {
    for format in [AVSampleFormat::Flt, AVSampleFormat::S16] {
      for (from, to) in [(1, 2), (2, 1)] {
        let source = spec(from, 48_000, AVSampleFormat::Flt);
        let target = spec(to, 48_000, format);
        let mut input = frame(source, 64);
        for bytes in input
          .audio_channel_data_mut(0)
          .unwrap()
          .as_chunks_mut::<4>()
          .0
        {
          bytes.copy_from_slice(&0.75f32.to_ne_bytes());
        }
        let mut resampler = Resampler::new(source, target, None).unwrap();
        let output = convert_all(&mut resampler, &input).unwrap();
        let data = output.audio_channel_data(0).unwrap();
        for bytes in data.chunks_exact(format.bytes_per_sample()) {
          let sample = match *bytes {
            [a, b] => i16::from_ne_bytes([a, b]) as f32 / 32_768.0,
            _ => f32::from_ne_bytes(bytes.try_into().unwrap()),
          };
          assert!(
            (sample - 0.75).abs() < 0.001,
            "{from} to {to} channels as {format:?}: {sample}"
          );
        }
      }
    }
  }

  #[test]
  fn format_conversion_keeps_channels_in_place() {
    // 4 channels are front, center and back center to one side, two pairs to
    // the other; the samples must not be mixed
    const QUAD: u64 = 0x33;
    let source = spec(4, 48_000, AVSampleFormat::Fltp);
    let target = spec(4, 48_000, AVSampleFormat::Flt);
    let mut input = frame(source, 2);
    for channel in 0..4 {
      let value = (channel as f32 / 8.0).to_ne_bytes();
      input.audio_channel_data_mut(channel).unwrap()[..4].copy_from_slice(&value);
    }
    let mut resampler = Resampler::new(source, target, Some(QUAD)).unwrap();
    let output = convert_all(&mut resampler, &input).unwrap();
    let samples: Vec<f32> = output.audio_channel_data(0).unwrap()[..16]
      .as_chunks::<4>()
      .0
      .iter()
      .map(|bytes| f32::from_ne_bytes(*bytes))
      .collect();
    assert_eq!(samples, [0.0, 0.125, 0.25, 0.375]);
  }

  #[test]
  fn a_frame_with_another_spec_is_refused() {
    let source = spec(2, 44_100, AVSampleFormat::S16);
    let target = spec(2, 48_000, AVSampleFormat::S16);
    let mut resampler = Resampler::new(source, target, None).unwrap();
    let mono = frame(spec(1, 44_100, AVSampleFormat::S16), 10);
    assert!(convert_all(&mut resampler, &mono).is_err());
    assert!(resampler.convert(&frame(source, 10), 5..11).is_err());
  }

  #[test]
  fn a_frame_in_pieces_gives_the_same_samples() {
    for format in [AVSampleFormat::S16, AVSampleFormat::S16p] {
      let source = spec(2, 44_100, format);
      let mut input = frame(source, 5_000);
      for plane in 0..plane_count(source) {
        let bytes = input.audio_channel_data_mut(plane).unwrap();
        for (i, byte) in bytes.iter_mut().enumerate() {
          *byte = (i * 7 + plane) as u8;
        }
      }
      let convert = |target_format: AVSampleFormat, pieces: usize| {
        let target = spec(2, 48_000, target_format);
        let bytes_per_frame = target_format.bytes_per_sample() * 2;
        let mut resampler = Resampler::new(source, target, None).unwrap();
        let mut bytes = Vec::new();
        for start in (0..5_000).step_by(pieces) {
          let end = (start + pieces).min(5_000);
          let output = resampler.convert(&input, start..end).unwrap();
          let length = output.nb_samples() as usize * bytes_per_frame;
          bytes.extend_from_slice(&output.audio_channel_data(0).unwrap()[..length]);
        }
        let rest = resampler.drain().unwrap();
        let length = rest.nb_samples() as usize * bytes_per_frame;
        bytes.extend_from_slice(&rest.audio_channel_data(0).unwrap()[..length]);
        bytes
      };

      // Float output avoids libswresample's AArch64 NEON fltp->s16 2ch path, which truncates
      // 16-sample SIMD blocks while the C tail uses lrintf, so slicing must be bit-identical.
      assert!(
        convert(AVSampleFormat::Flt, 5_000) == convert(AVSampleFormat::Flt, 333),
        "{format:?} -> Flt"
      );

      // S16 output still has the exact same length and differs by at most 1 LSB at NEON tails.
      let whole = convert(AVSampleFormat::S16, 5_000);
      let pieces = convert(AVSampleFormat::S16, 333);
      assert_eq!(whole.len(), pieces.len(), "{format:?} -> S16 length");
      let (whole_samples, whole_rem) = whole.as_chunks::<2>();
      let (pieces_samples, pieces_rem) = pieces.as_chunks::<2>();
      assert!(whole_rem.is_empty() && pieces_rem.is_empty());
      for (&a, &b) in whole_samples.iter().zip(pieces_samples.iter()) {
        let diff = (i32::from(i16::from_ne_bytes(a)) - i32::from(i16::from_ne_bytes(b))).abs();
        assert!(diff <= 1, "{format:?} -> S16 sample diff {diff} > 1");
      }
    }
  }

  #[test]
  fn drain_missing_samples_avoids_u64_overflow_and_underflow() {
    // Large received count that would overflow `received * target` in u64.
    let huge = u64::MAX / 2;
    assert_eq!(missing_samples(huge, huge - 5, 48_000, 48_000), 5);
    // When produced exceeds expected by 1, saturate to 0 instead of underflowing.
    assert_eq!(missing_samples(441, 481, 44_100, 48_000), 0);
    assert_eq!(missing_samples(441, 480, 44_100, 48_000), 0);
    assert_eq!(missing_samples(441, 479, 44_100, 48_000), 1);

    // Resampler::drain() itself handles produced > expected without panicking.
    let source = spec(1, 44_100, AVSampleFormat::Flt);
    let target = spec(1, 48_000, AVSampleFormat::Flt);
    let mut resampler = Resampler::new(source, target, None).unwrap();
    resampler.produced = 10;
    assert_eq!(resampler.drain().unwrap().nb_samples(), 0);
  }
}
