//! AudioData - WebCodecs API implementation
//!
//! Represents uncompressed audio data that can be encoded or played.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/AudioData

use crate::codec::Frame;
use crate::ffi::AVSampleFormat;
use crate::webcodecs::buffer_source::{self, BufferSource, TransferList};
use crate::webcodecs::error::{
  DOMExceptionName, native_range_error, throw_as_native_error, throw_dom_exception,
  throw_invalid_state_error, throw_type_error,
};
use crate::webcodecs::external_memory::{ExternalMemory, KeepsMemory};
use crate::webcodecs::webidl::{
  Dictionary, FromDictionary, check_new, dictionary_arguments, enforced_long_long,
  enforced_unsigned_long, enumeration, float,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::Mutex;
use std::sync::Arc;

/// Audio sample format (WebCodecs spec)
#[napi(string_enum)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSampleFormat {
  /// Unsigned 8-bit integer samples, interleaved
  #[napi(value = "u8")]
  U8,
  /// Signed 16-bit integer samples, interleaved
  #[napi(value = "s16")]
  S16,
  /// Signed 32-bit integer samples, interleaved
  #[napi(value = "s32")]
  S32,
  /// 32-bit float samples, interleaved
  #[napi(value = "f32")]
  F32,
  /// Unsigned 8-bit integer samples, planar
  #[napi(value = "u8-planar")]
  U8Planar,
  /// Signed 16-bit integer samples, planar
  #[napi(value = "s16-planar")]
  S16Planar,
  /// Signed 32-bit integer samples, planar
  #[napi(value = "s32-planar")]
  S32Planar,
  /// 32-bit float samples, planar
  #[napi(value = "f32-planar")]
  F32Planar,
}

impl AudioSampleFormat {
  /// Convert from FFmpeg sample format
  pub(crate) fn from_av_format(format: AVSampleFormat) -> Option<Self> {
    match format {
      AVSampleFormat::U8 => Some(AudioSampleFormat::U8),
      AVSampleFormat::S16 => Some(AudioSampleFormat::S16),
      AVSampleFormat::S32 => Some(AudioSampleFormat::S32),
      AVSampleFormat::Flt => Some(AudioSampleFormat::F32),
      AVSampleFormat::U8p => Some(AudioSampleFormat::U8Planar),
      AVSampleFormat::S16p => Some(AudioSampleFormat::S16Planar),
      AVSampleFormat::S32p => Some(AudioSampleFormat::S32Planar),
      AVSampleFormat::Fltp => Some(AudioSampleFormat::F32Planar),
      _ => None,
    }
  }

  /// Convert to FFmpeg sample format
  pub(crate) fn to_av_format(self) -> AVSampleFormat {
    match self {
      AudioSampleFormat::U8 => AVSampleFormat::U8,
      AudioSampleFormat::S16 => AVSampleFormat::S16,
      AudioSampleFormat::S32 => AVSampleFormat::S32,
      AudioSampleFormat::F32 => AVSampleFormat::Flt,
      AudioSampleFormat::U8Planar => AVSampleFormat::U8p,
      AudioSampleFormat::S16Planar => AVSampleFormat::S16p,
      AudioSampleFormat::S32Planar => AVSampleFormat::S32p,
      AudioSampleFormat::F32Planar => AVSampleFormat::Fltp,
    }
  }

  /// Get bytes per sample
  pub(crate) fn bytes_per_sample(&self) -> usize {
    match self {
      AudioSampleFormat::U8 | AudioSampleFormat::U8Planar => 1,
      AudioSampleFormat::S16 | AudioSampleFormat::S16Planar => 2,
      AudioSampleFormat::S32
      | AudioSampleFormat::S32Planar
      | AudioSampleFormat::F32
      | AudioSampleFormat::F32Planar => 4,
    }
  }

  /// Check if this is a planar format
  pub(crate) fn is_planar(&self) -> bool {
    matches!(
      self,
      AudioSampleFormat::U8Planar
        | AudioSampleFormat::S16Planar
        | AudioSampleFormat::S32Planar
        | AudioSampleFormat::F32Planar
    )
  }

  /// Base sample type with planarity stripped (u8-planar → u8, etc.)
  fn base(&self) -> AudioSampleFormat {
    match self {
      AudioSampleFormat::U8 | AudioSampleFormat::U8Planar => AudioSampleFormat::U8,
      AudioSampleFormat::S16 | AudioSampleFormat::S16Planar => AudioSampleFormat::S16,
      AudioSampleFormat::S32 | AudioSampleFormat::S32Planar => AudioSampleFormat::S32,
      AudioSampleFormat::F32 | AudioSampleFormat::F32Planar => AudioSampleFormat::F32,
    }
  }
}

/// Read one sample normalized to the [-1, 1] domain per the spec's
/// "Magnitude of the audio samples" table (u8 bias 128, s16/s32 signed,
/// f32 native). All format conversion goes through this representation.
fn read_sample(buf: &[u8], index: usize, format: AudioSampleFormat) -> f64 {
  match format.base() {
    AudioSampleFormat::U8 => (f64::from(buf[index]) - 128.0) / 128.0,
    AudioSampleFormat::S16 => {
      f64::from(i16::from_le_bytes([buf[index * 2], buf[index * 2 + 1]])) / 32768.0
    }
    AudioSampleFormat::S32 => {
      i32::from_le_bytes(buf[index * 4..index * 4 + 4].try_into().unwrap()) as f64 / 2147483648.0
    }
    AudioSampleFormat::F32 => {
      f32::from_le_bytes(buf[index * 4..index * 4 + 4].try_into().unwrap()) as f64
    }
    _ => unreachable!(),
  }
}

/// Write one normalized [-1, 1] sample in `format`, clipping to the type's
/// minimum/maximum values. f32 output is not clipped per the spec note that
/// implementations should not clip internally when handling f32 samples.
/// Integers of `source` format lose their low bits, floats are rounded.
fn write_sample(
  buf: &mut [u8],
  index: usize,
  format: AudioSampleFormat,
  source: AudioSampleFormat,
  value: f64,
) {
  let quantize = if source.base() == AudioSampleFormat::F32 {
    f64::round
  } else {
    f64::floor
  };
  match format.base() {
    AudioSampleFormat::U8 => {
      buf[index] = quantize(value * 128.0 + 128.0).clamp(0.0, 255.0) as u8;
    }
    AudioSampleFormat::S16 => {
      buf[index * 2..index * 2 + 2].copy_from_slice(
        &(quantize(value * 32768.0).clamp(-32768.0, 32767.0) as i16).to_le_bytes(),
      );
    }
    AudioSampleFormat::S32 => {
      buf[index * 4..index * 4 + 4].copy_from_slice(
        &(quantize(value * 2147483648.0).clamp(-2147483648.0, 2147483647.0) as i32).to_le_bytes(),
      );
    }
    AudioSampleFormat::F32 => {
      buf[index * 4..index * 4 + 4].copy_from_slice(&(value as f32).to_le_bytes());
    }
    _ => unreachable!(),
  }
}

/// Result of the spec's "Compute Copy Element Count" algorithm, plus the
/// resolved destination format. Shared by allocationSize() and copyTo().
struct CopyPlan {
  /// Destination sample format (options.format ?? the AudioData's format)
  dest_format: AudioSampleFormat,
  /// Number of frames to copy (validated against frameOffset/frameCount)
  copy_frames: usize,
  /// Total sample count to copy — frames × channels for interleaved dests
  element_count: usize,
}

impl CopyPlan {
  /// Can be more than the memory of a 32-bit process: 8 bits can become 32.
  fn byte_size(&self) -> u64 {
    self.element_count as u64 * self.dest_format.bytes_per_sample() as u64
  }
}

/// Compute Copy Element Count per W3C WebCodecs spec: planeIndex is bounded
/// by the *destination* format's planarity (interleaved dests have exactly
/// one plane, planar dests one per channel); frameOffset >= numberOfFrames
/// and oversized frameCount are RangeErrors.
fn compute_copy_plan(
  env: &Env,
  format: AudioSampleFormat,
  frame: &Frame,
  options: &AudioDataCopyToOptions,
) -> Result<CopyPlan> {
  let dest_format = options.format.unwrap_or(format);
  let channels = frame.channels();

  let num_planes = if dest_format.is_planar() { channels } else { 1 };
  if options.plane_index >= num_planes {
    return Err(native_range_error(
      env,
      &format!(
        "planeIndex {} is out of bounds (numberOfPlanes is {})",
        options.plane_index, num_planes
      ),
    ));
  }

  let frame_count = frame.nb_samples();
  let frame_offset = options.frame_offset.unwrap_or(0);
  if frame_offset >= frame_count {
    return Err(native_range_error(
      env,
      &format!(
        "frameOffset {} is out of bounds (numberOfFrames is {})",
        frame_offset, frame_count
      ),
    ));
  }
  let mut copy_frames = frame_count - frame_offset;
  if let Some(frame_count_opt) = options.frame_count {
    if frame_count_opt > copy_frames {
      return Err(native_range_error(
        env,
        &format!(
          "frameCount {} exceeds the {} frames available after frameOffset",
          frame_count_opt, copy_frames
        ),
      ));
    }
    copy_frames = frame_count_opt;
  }

  let element_count = if dest_format.is_planar() {
    copy_frames as usize
  } else {
    copy_frames as usize * channels as usize
  };

  Ok(CopyPlan {
    dest_format,
    copy_frames: copy_frames as usize,
    element_count,
  })
}

/// Options for creating an AudioData (W3C WebCodecs spec)
/// Note: Per spec, data is included in the init object
pub struct AudioDataInit<'env> {
  /// Sample format (required)
  pub format: AudioSampleFormat,
  /// Sample rate in Hz (required) - W3C spec uses float
  pub sample_rate: f64,
  /// Number of frames (samples per channel) (required)
  pub number_of_frames: u32,
  /// Number of channels (required)
  pub number_of_channels: u32,
  /// Timestamp in microseconds (required)
  pub timestamp: i64,
  /// Raw audio sample data (required) - BufferSource per spec. Only a handle: the constructor looks
  /// up the bytes after the last JS that it runs, and copies them to its frame at once.
  data: BufferSource<'env>,
  /// Buffers to detach, once nothing can fail any more
  transfer: Option<TransferList>,
}

impl<'env> FromDictionary<'env> for AudioDataInit<'env> {
  const NAME: &'static str = "AudioDataInit";

  fn read(init: &Dictionary<'env>) -> Result<Self> {
    let data = init.require("data", BufferSource::convert)?;
    let format = init.require("format", enumeration)?;
    let number_of_channels = init.require("numberOfChannels", enforced_unsigned_long)?;
    let number_of_frames = init.require("numberOfFrames", enforced_unsigned_long)?;
    let sample_rate = init.require("sampleRate", float)?;
    let timestamp = init.require("timestamp", enforced_long_long)?;
    let transfer = init.get("transfer", TransferList::convert)?;
    Ok(Self {
      format,
      sample_rate,
      number_of_frames,
      number_of_channels,
      timestamp,
      data,
      transfer,
    })
  }
}

impl FromDictionary<'_> for AudioDataCopyToOptions {
  const NAME: &'static str = "AudioDataCopyToOptions";

  fn read(options: &Dictionary) -> Result<Self> {
    let format = options.get("format", enumeration)?;
    let frame_count = options.get("frameCount", enforced_unsigned_long)?;
    let frame_offset = options.get("frameOffset", enforced_unsigned_long)?;
    let plane_index = options.require("planeIndex", enforced_unsigned_long)?;
    Ok(Self {
      plane_index,
      frame_offset,
      frame_count,
      format,
    })
  }
}

dictionary_arguments!(AudioDataCopyToOptions, AudioDataInit<'_>);

/// Options for copyTo operation
#[napi(object, object_from_js = false)]
#[derive(Debug, Clone)]
pub struct AudioDataCopyToOptions {
  /// The index of the audio plane to copy
  pub plane_index: u32,
  /// The offset in frames to start copying from (optional)
  pub frame_offset: Option<u32>,
  /// The number of frames to copy (optional, defaults to all remaining)
  pub frame_count: Option<u32>,
  /// Target format for conversion (optional)
  pub format: Option<AudioSampleFormat>,
}

/// AudioData - represents uncompressed audio data
///
/// This is a WebCodecs-compliant AudioData implementation backed by FFmpeg.
#[napi]
pub struct AudioData {
  /// `None` once closed
  samples: Mutex<Option<Samples>>,
  format: AudioSampleFormat,
  /// Timestamp is preserved after close per W3C spec
  timestamp_us: i64,
}

/// The samples of an AudioData, which its clones share
#[derive(Clone)]
struct Samples {
  frame: Arc<Frame>,
  memory: Arc<ExternalMemory>,
}

impl Samples {
  fn new(frame: Frame) -> Self {
    Self {
      frame: Arc::new(frame),
      memory: Arc::default(),
    }
  }
}

impl KeepsMemory for AudioData {
  fn report_memory(&self) {
    if let Some(samples) = &*self.samples.lock() {
      samples.memory.report_open(samples.frame.byte_size());
    }
  }
}

#[napi]
impl AudioData {
  /// Create a new AudioData (W3C WebCodecs spec)
  /// Per spec, the constructor takes a single init object containing all parameters including data
  #[napi(catch_unwind, constructor)]
  pub fn new(env: Env, this: This, init: AudioDataInit) -> Result<Self> {
    check_new::<Self>(&env, &this)?;
    // The frame keeps the rate as an integer, in which a lower one would be 0
    if init.sample_rate < 1.0 {
      return throw_type_error(&env, "sampleRate must be at least 1");
    }
    if init.sample_rate > f64::from(i32::MAX) {
      let message = format!("sampleRate must be at most {}", i32::MAX);
      return throw_dom_exception(&env, DOMExceptionName::NotSupportedError, &message);
    }
    if init.number_of_frames == 0 {
      return throw_type_error(&env, "numberOfFrames must be greater than 0");
    }
    if init.number_of_channels == 0 {
      return throw_type_error(&env, "numberOfChannels must be greater than 0");
    }

    let channel_size = u128::from(init.number_of_frames) * init.format.bytes_per_sample() as u128;
    let size = channel_size * u128::from(init.number_of_channels);
    let samples = init.data.locate()?;
    if (samples.len() as u128) < size {
      let message = format!(
        "data buffer too small: need {size} bytes, got {}",
        samples.len()
      );
      return throw_type_error(&env, &message);
    }

    let mut frame = Frame::new_audio(
      init.number_of_frames,
      init.number_of_channels,
      init.sample_rate as u32,
      init.format.to_av_format(),
    )
    .or_else(|error| {
      let message = format!(
        "Failed to create an AudioData with {} frames and {} channels: {error}",
        init.number_of_frames, init.number_of_channels
      );
      throw_dom_exception(&env, DOMExceptionName::OperationError, &message)
    })?;

    // One channel after the other, or all of them in one plane
    let plane_size = if init.format.is_planar() {
      channel_size
    } else {
      size
    };
    samples.read(|data| {
      // Both are at most the length of the data
      let (size, plane_size) = (size as usize, plane_size as usize);
      for (plane, samples) in data[..size].chunks_exact(plane_size).enumerate() {
        if let Some(target) = frame.audio_channel_data_mut(plane) {
          target.copy_from_slice(samples);
        }
      }
      Ok(())
    })?;

    if let Some(transfer) = init.transfer {
      transfer.detach(&env)?;
    }

    let data = Self {
      samples: Mutex::new(Some(Samples::new(frame))),
      format: init.format,
      timestamp_us: init.timestamp,
    };
    data.report_memory();
    Ok(data)
  }

  /// Create an AudioData from an internal Frame (for decoder output)
  pub(crate) fn from_internal(frame: Frame, timestamp_us: i64) -> Self {
    let format = AudioSampleFormat::from_av_format(frame.sample_format());
    Self {
      format: format.unwrap_or(AudioSampleFormat::F32),
      samples: Mutex::new(Some(Samples::new(frame))),
      timestamp_us,
    }
  }

  // ========================================================================
  // Properties (WebCodecs spec)
  // ========================================================================

  /// Get sample format
  #[napi(catch_unwind, getter)]
  pub fn format(&self) -> Option<AudioSampleFormat> {
    self.frame().map(|_| self.format)
  }

  /// Get sample rate in Hz (W3C spec uses float)
  /// Returns 0 after close per W3C spec
  #[napi(catch_unwind, getter)]
  pub fn sample_rate(&self) -> f64 {
    self
      .frame()
      .map_or(0.0, |frame| f64::from(frame.sample_rate()))
  }

  /// Get number of frames (samples per channel)
  /// Returns 0 after close per W3C spec
  #[napi(catch_unwind, getter)]
  pub fn number_of_frames(&self) -> u32 {
    self.frame().map_or(0, |frame| frame.nb_samples())
  }

  /// Get number of channels
  /// Returns 0 after close per W3C spec
  #[napi(catch_unwind, getter)]
  pub fn number_of_channels(&self) -> u32 {
    self.frame().map_or(0, |frame| frame.channels())
  }

  /// Get duration in microseconds
  /// Returns 0 after close per W3C spec
  #[napi(catch_unwind, getter)]
  pub fn duration(&self) -> i64 {
    let duration = self.frame().and_then(|frame| {
      let microseconds = i64::from(frame.nb_samples()) * 1_000_000;
      microseconds.checked_div(i64::from(frame.sample_rate()))
    });
    duration.unwrap_or(0)
  }

  /// Get timestamp in microseconds
  /// Timestamp is preserved after close per W3C spec
  #[napi(catch_unwind, getter)]
  pub fn timestamp(&self) -> i64 {
    self.timestamp_us
  }

  /// Get whether this AudioData has been closed (package extension; not part of the W3C WebCodecs spec)
  #[napi(catch_unwind, getter)]
  pub fn closed(&self) -> bool {
    self.frame().is_none()
  }

  /// Get the number of planes in this AudioData (package extension; not part of the W3C WebCodecs spec)
  /// For interleaved formats: 1
  /// For planar formats: numberOfChannels
  #[napi(catch_unwind, getter)]
  pub fn number_of_planes(&self, env: Env) -> Result<u32> {
    let frame = self.open_frame(&env)?;
    Ok(if self.format.is_planar() {
      frame.channels()
    } else {
      1
    })
  }

  // ========================================================================
  // Methods (WebCodecs spec)
  // ========================================================================

  /// Get the buffer size required for copyTo (W3C WebCodecs spec)
  /// Note: options is REQUIRED per spec
  #[napi(catch_unwind)]
  pub fn allocation_size(&self, env: Env, options: AudioDataCopyToOptions) -> Result<u32> {
    let frame = self.open_frame(&env)?;
    let plan = compute_copy_plan(&env, self.format, &frame, &options)?;
    let size = plan.byte_size();
    u32::try_from(size).map_err(|_| {
      let message = format!("allocationSize() is at most {}, not {size}", u32::MAX);
      native_range_error(&env, &message)
    })
  }

  /// Copy audio data to a buffer (W3C WebCodecs spec)
  /// Note: Per spec, this is SYNCHRONOUS and returns undefined
  /// Accepts AllowSharedBufferSource (any TypedArray, DataView, or ArrayBuffer)
  #[napi(
    catch_unwind,
    ts_args_type = "destination: AllowSharedBufferSource, options: AudioDataCopyToOptions"
  )]
  pub fn copy_to(&self, env: Env, destination: Unknown, options: Unknown) -> Result<()> {
    // WebIDL order: destination converts before options, so a bad destination throws without
    // running options getters. Re-inspect destination after options convert since a getter may
    // detach or shrink the buffer; no JS runs from there until the copy finishes.
    buffer_source::copy_to_destination(env.raw(), &destination)?;
    let options = AudioDataCopyToOptions::convert(options)
      .map_err(|error| throw_as_native_error(&env, error))?;
    let destination = buffer_source::copy_to_destination(env.raw(), &destination)?;
    if destination.is_detached()? {
      return throw_type_error(&env, "destination is detached");
    }

    let frame = self.open_frame(&env)?;
    let src_format = self.format;
    let plan = compute_copy_plan(&env, src_format, &frame, &options)?;

    let dest_format = plan.dest_format;
    let plane_index = options.plane_index as usize;
    let frame_offset = options.frame_offset.unwrap_or(0) as usize;
    let num_frames = plan.copy_frames;
    let channels = frame.channels() as usize;

    // The destination must hold element_count samples in the destination
    // format — not the source format's byte size (RangeError per W3C spec)
    let copy_size = plan.byte_size();
    if (destination.len() as u64) < copy_size {
      let message = format!(
        "destination buffer too small: need {copy_size} bytes, got {}",
        destination.len()
      );
      return Err(native_range_error(&env, &message));
    }
    let copy_size = copy_size as usize;

    let write_samples = |dest: &mut [u8]| {
      let plane = |channel: usize| {
        frame
          .audio_channel_data(if src_format.is_planar() { channel } else { 0 })
          .ok_or_else(|| Error::from_reason("missing audio channel data"))
      };
      // Distance between two samples of a channel, and the first one's index
      let position = |format: AudioSampleFormat, channel| {
        if format.is_planar() {
          (1, 0)
        } else {
          (channels, channel)
        }
      };
      let sample_size = dest_format.bytes_per_sample();
      if src_format == dest_format {
        let (step, _) = position(src_format, 0);
        let start = frame_offset * step * sample_size;
        dest[..copy_size].copy_from_slice(&plane(plane_index)?[start..start + copy_size]);
        return Ok(());
      }
      let copied = if dest_format.is_planar() {
        plane_index..plane_index + 1
      } else {
        0..channels
      };
      for channel in copied {
        let src = plane(channel)?;
        let (src_step, src_start) = position(src_format, channel);
        let (dest_step, dest_start) = position(dest_format, channel);
        for i in 0..num_frames {
          let from = (frame_offset + i) * src_step + src_start;
          let to = i * dest_step + dest_start;
          if src_format.base() == dest_format.base() {
            // Bit by bit, so that no value of a float changes
            dest[to * sample_size..][..sample_size]
              .copy_from_slice(&src[from * sample_size..][..sample_size]);
          } else {
            // Through the normalized [-1, 1] domain per the spec's magnitude table
            let value = read_sample(src, from, src_format);
            write_sample(dest, to, dest_format, src_format, value);
          }
        }
      }
      Ok(())
    };
    destination.write_ranges(copy_size, || std::iter::once(0..copy_size), write_samples)
  }

  /// Create a copy of this AudioData
  #[napi(catch_unwind, js_name = "clone")]
  pub fn clone_audio_data(&self, env: Env) -> Result<AudioData> {
    let samples = self.samples.lock().clone();
    if samples.is_none() {
      return throw_invalid_state_error(&env, "AudioData is closed");
    }
    Ok(AudioData {
      samples: Mutex::new(samples),
      format: self.format,
      timestamp_us: self.timestamp_us,
    })
  }

  /// Close and release resources
  #[napi(catch_unwind)]
  pub fn close(&self) {
    *self.samples.lock() = None;
  }

  // ========================================================================
  // Internal helpers
  // ========================================================================

  /// The samples, shared and not copied. `None` once closed.
  pub(crate) fn frame(&self) -> Option<Arc<Frame>> {
    let samples = self.samples.lock();
    samples.as_ref().map(|samples| samples.frame.clone())
  }

  fn open_frame(&self, env: &Env) -> Result<Arc<Frame>> {
    self
      .frame()
      .map_or_else(|| throw_invalid_state_error(env, "AudioData is closed"), Ok)
  }
}
