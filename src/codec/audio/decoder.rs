//! Audio decoding session

use super::mp3;
use super::options::{OptionValue, set_option};
use super::{opus::OpusHead, samples_to_us};
use crate::codec::{CodecContext, CodecError, CodecResult, Frame, Packet, Sink};
use crate::ffi::{
  self, AV_NOPTS_VALUE, AVCodecID,
  accessors::{
    codec_flag2, ffctx_set_channels, ffctx_set_extradata, ffctx_set_flags2, ffctx_set_sample_rate,
    ffctx_set_thread_count,
  },
};

/// Everything a decoder is opened with
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDecoderSettings {
  pub codec: AVCodecID,
  pub sample_rate: u32,
  pub channels: u32,
  pub description: Option<Vec<u8>>,
}

impl AudioDecoderSettings {
  /// Does this build have a decoder for the codec?
  pub fn is_codec_available(codec: AVCodecID) -> bool {
    CodecContext::new_decoder(codec).is_ok()
  }

  /// Open the decoder. The only place that does.
  fn open(&self) -> CodecResult<CodecContext> {
    let mut context = match self.codec {
      // Decodes to interleaved floats, as Chrome does
      AVCodecID::Opus => CodecContext::new_decoder_by_name("libopus"),
      _ => CodecContext::new_decoder(self.codec),
    }?;
    // SAFETY: the context is valid and not open yet
    unsafe {
      let ctx = context.as_mut_ptr();
      ffctx_set_sample_rate(ctx, self.sample_rate as i32);
      ffctx_set_channels(ctx, self.channels as i32);
      // Audio is too cheap for frame threads, which would delay it
      ffctx_set_thread_count(ctx, 1);
      // The session drops priming samples itself, to move the timestamps along
      ffctx_set_flags2(ctx, codec_flag2::SKIP_MANUAL);
      if let Some(description) = self.description.as_deref().filter(|data| !data.is_empty()) {
        let size = i32::try_from(description.len())
          .map_err(|_| CodecError::InvalidConfig("description too large".into()))?;
        ffi::check_error(ffctx_set_extradata(ctx, description.as_ptr(), size))?;
      }
    }
    if self.codec == AVCodecID::Opus {
      set_option(
        &mut context,
        c"request_sample_fmt",
        OptionValue::Text(c"flt"),
      )?;
    }
    context.open()?;
    Ok(context)
  }
}

/// Decoded samples and the time of the first one, in microseconds
#[derive(Debug)]
pub struct DecodedAudio {
  pub frame: Frame,
  pub timestamp: i64,
}

/// Decodes chunks and gives the samples their timestamps
pub struct AudioDecoderSession {
  context: CodecContext,
  codec: AVCodecID,
  priming: Priming,
  timeline: Timeline,
  /// The next frame is what a Vorbis decoder makes of a block that has no
  /// predecessor to overlap with. It is not audio, only the start of the next one.
  skip_frame: bool,
}

impl AudioDecoderSession {
  pub fn open(settings: &AudioDecoderSettings) -> CodecResult<Self> {
    Ok(Self {
      context: settings.open()?,
      codec: settings.codec,
      priming: Priming::new(settings),
      timeline: Timeline::default(),
      skip_frame: settings.codec == AVCodecID::Vorbis,
    })
  }

  /// Decode a chunk. Samples decoded before an error are in `output` too.
  pub fn decode(
    &mut self,
    data: &[u8],
    timestamp: i64,
    output: &mut dyn Sink<DecodedAudio>,
  ) -> CodecResult<()> {
    self.timeline.start(timestamp);
    let is_first = self.priming.is_untouched();
    self.priming.touch();
    if is_first
      && self.codec == AVCodecID::Mp3
      && let Some(header) = mp3::parse_info_header(data)
    {
      self.priming.set(header.encoder_delay.unwrap_or(0));
      return Ok(());
    }

    let mut packet = Packet::new()?;
    packet.copy_data_from(data)?;
    packet.set_pts(timestamp);
    if !self.context.send_packet(Some(&packet))? {
      // Every call takes all frames out, so the decoder has room
      return Err(CodecError::InvalidState("decoder refused input".into()));
    }
    self.receive(output)
  }

  /// Get the last samples out. The session accepts more chunks afterwards.
  pub fn flush(&mut self, output: &mut dyn Sink<DecodedAudio>) -> CodecResult<()> {
    self.context.send_packet(None)?;
    self.receive(output)?;
    self.context.flush();
    self.timeline.interrupt();
    self.skip_frame = self.codec == AVCodecID::Vorbis;
    Ok(())
  }

  fn receive(&mut self, output: &mut dyn Sink<DecodedAudio>) -> CodecResult<()> {
    while let Some(mut frame) = self.context.receive_frame()? {
      let samples = frame.nb_samples();
      let sample_rate = frame.sample_rate();
      if samples == 0 || sample_rate == 0 {
        continue;
      }
      let timestamp = self.timeline.advance(frame.pts(), samples, sample_rate);
      let discarded = if std::mem::take(&mut self.skip_frame) {
        samples
      } else {
        self.priming.take(samples)
      };
      if discarded == samples {
        continue;
      }
      if discarded > 0 {
        drop_front(&mut frame, discarded)?;
      }
      let timestamp = self.timeline.output_timestamp(
        timestamp.saturating_add(rounded_us(discarded, sample_rate)),
        self.priming.longest_lead(sample_rate),
      );
      frame.set_pts(timestamp);
      output.push(DecodedAudio { frame, timestamp });
    }
    Ok(())
  }
}

/// Encoder delay at the start of the stream (W3C: priming samples to discard).
/// Set when the codec is configured, and not again by a flush.
#[derive(Debug, Default)]
struct Priming {
  total: u32,
  remaining: u32,
  /// A chunk was decoded
  touched: bool,
}

impl Priming {
  fn new(settings: &AudioDecoderSettings) -> Self {
    let mut priming = Self::default();
    if settings.codec == AVCodecID::Opus
      && let Some(head) = settings.description.as_deref().and_then(OpusHead::parse)
    {
      priming.set(head.pre_skip as u32);
    }
    priming
  }

  fn set(&mut self, samples: u32) {
    self.total = samples;
    self.remaining = samples;
  }

  fn is_untouched(&self) -> bool {
    !self.touched
  }

  fn touch(&mut self) {
    self.touched = true;
  }

  /// How many of the next `samples` samples to discard
  fn take(&mut self, samples: u32) -> u32 {
    let discarded = samples.min(self.remaining);
    self.remaining -= discarded;
    discarded
  }

  /// Longest time from the first chunk to the first sample that the codec can
  /// cause: the priming samples, or a Vorbis block that only primes the next
  fn longest_lead(&self, sample_rate: u32) -> i64 {
    const LONGEST_VORBIS_BLOCK: i64 = 8192;
    samples_to_us(self.total as i64 + LONGEST_VORBIS_BLOCK, sample_rate)
  }
}

/// Timestamps of the decoded samples
///
/// A chunk's timestamp is that of its first sample, so what the codec leaves out
/// at the start would push the audio back. Chrome and the web platform tests
/// want this only for streams that start before zero, as muxers write them to
/// say that the priming plays before the start; any other stream's first sample
/// gets the first chunk's timestamp. Later samples keep the same distance to
/// their chunks, so the audio stays free of gaps, also across flushes.
#[derive(Debug, Default)]
struct Timeline {
  /// Timestamp of the first chunk
  first_chunk: Option<i64>,
  /// Added to every timestamp; None before the first samples come out
  offset: Option<i64>,
  /// The last timestamp the decoder gave, and the samples since
  anchor: Option<(i64, i64)>,
}

impl Timeline {
  fn start(&mut self, timestamp: i64) {
    self.first_chunk.get_or_insert(timestamp);
  }

  /// Timestamp of the next `samples` samples. A chunk that decodes to several
  /// frames gives only the first one a timestamp.
  fn advance(&mut self, timestamp: i64, samples: u32, sample_rate: u32) -> i64 {
    let (anchor, position) = match self.anchor {
      _ if timestamp != AV_NOPTS_VALUE => (timestamp, 0),
      Some(anchor) => anchor,
      None => (self.first_chunk.unwrap_or(0), 0),
    };
    self.anchor = Some((anchor, position + samples as i64));
    anchor.saturating_add(samples_to_us(position, sample_rate))
  }

  fn output_timestamp(&mut self, timestamp: i64, longest_lead: i64) -> i64 {
    let offset = *self.offset.get_or_insert_with(|| {
      let first_chunk = self.first_chunk.unwrap_or(timestamp);
      let lead = timestamp.saturating_sub(first_chunk);
      // A longer lead is a gap between the chunks
      if first_chunk >= 0 && (0..=longest_lead).contains(&lead) {
        -lead
      } else {
        0
      }
    });
    timestamp.saturating_add(offset)
  }

  /// The next chunk need not follow the last one
  fn interrupt(&mut self) {
    self.anchor = None;
  }
}

/// Length of `samples` samples, rounded as the spec does for discarded samples
fn rounded_us(samples: u32, sample_rate: u32) -> i64 {
  (samples as f64 / sample_rate as f64 * 1_000_000.0).round() as i64
}

/// Remove the first `count` samples of a frame that has more than that
fn drop_front(frame: &mut Frame, count: u32) -> CodecResult<()> {
  // The decoder may still use its buffer to predict the next frame
  frame.make_writable()?;
  let format = frame.sample_format();
  let (planes, channels_per_plane) = if format.is_planar() {
    (frame.channels() as usize, 1)
  } else {
    (1, frame.channels() as usize)
  };
  let removed = count as usize * format.bytes_per_sample() * channels_per_plane;
  for plane in 0..planes {
    frame
      .audio_channel_data_mut(plane)
      .ok_or_else(|| CodecError::InvalidState("audio frame without data".into()))?
      .copy_within(removed.., 0);
  }
  frame.set_nb_samples(frame.nb_samples() - count);
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::AVSampleFormat;

  #[test]
  fn a_stream_from_zero_keeps_its_first_timestamp() {
    let mut timeline = Timeline::default();
    timeline.start(42);
    assert_eq!(timeline.advance(42, 960, 48_000), 42);
    // 312 samples were discarded
    assert_eq!(timeline.output_timestamp(42 + 6_500, 200_000), 42);
    timeline.start(20_042);
    assert_eq!(timeline.advance(20_042, 960, 48_000), 20_042);
    assert_eq!(timeline.output_timestamp(20_042, 200_000), 13_542);
    // A flush does not move the audio
    timeline.interrupt();
    assert_eq!(timeline.output_timestamp(40_042, 200_000), 33_542);
  }

  #[test]
  fn a_stream_from_before_zero_moves_along() {
    let mut timeline = Timeline::default();
    timeline.start(-42);
    assert_eq!(timeline.output_timestamp(-42 + 6_500, 200_000), 6_458);
    assert_eq!(timeline.output_timestamp(19_958, 200_000), 19_958);
  }

  #[test]
  fn a_gap_after_the_first_chunk_is_no_lead() {
    let mut timeline = Timeline::default();
    timeline.start(0);
    timeline.start(5_000_000);
    assert_eq!(timeline.output_timestamp(5_000_000, 200_000), 5_000_000);
  }

  #[test]
  fn frames_without_a_timestamp_follow_the_last_one() {
    let mut timeline = Timeline::default();
    timeline.start(1_000);
    assert_eq!(timeline.advance(AV_NOPTS_VALUE, 480, 48_000), 1_000);
    assert_eq!(timeline.advance(AV_NOPTS_VALUE, 480, 48_000), 11_000);
    assert_eq!(timeline.advance(50_000, 480, 48_000), 50_000);
    assert_eq!(timeline.advance(AV_NOPTS_VALUE, 480, 48_000), 60_000);
  }

  #[test]
  fn dropping_samples_keeps_the_rest() {
    for format in [AVSampleFormat::S16, AVSampleFormat::S16p] {
      let mut frame = Frame::new_audio(5, 2, 48_000, format).unwrap();
      let planes = if format.is_planar() { 2 } else { 1 };
      for plane in 0..planes {
        let data = frame.audio_channel_data_mut(plane).unwrap();
        for (i, byte) in data.iter_mut().enumerate() {
          *byte = (plane * 100 + i) as u8;
        }
      }
      let stride = 4 / planes;
      drop_front(&mut frame, 2).unwrap();
      assert_eq!(frame.nb_samples(), 3);
      for plane in 0..planes {
        let expected: Vec<u8> = (2 * stride..5 * stride)
          .map(|i| (plane * 100 + i) as u8)
          .collect();
        assert_eq!(frame.audio_channel_data(plane).unwrap(), expected);
      }
    }
  }
}
