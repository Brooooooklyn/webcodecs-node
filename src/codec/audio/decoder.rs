//! Audio decoding session

use super::mp3;
use super::options::{OptionValue, set_option};
use super::{SAMPLE_RATES, opus::OpusHead, samples_to_us};
use crate::codec::packet::data_size;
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

  /// What users call the codec
  pub fn codec_name(&self) -> &'static str {
    match self.codec {
      AVCodecID::Aac => "AAC",
      AVCodecID::Ac3 => "AC-3",
      AVCodecID::Alac => "ALAC",
      AVCodecID::Flac => "FLAC",
      AVCodecID::Mp3 => "MP3",
      AVCodecID::Opus => "Opus",
      AVCodecID::Vorbis => "Vorbis",
      _ => "PCM",
    }
  }

  /// Can the codec not do without a description?
  pub fn needs_description(&self) -> bool {
    match self.codec {
      AVCodecID::Alac | AVCodecID::Flac | AVCodecID::Vorbis => true,
      AVCodecID::Opus => self.channels > 2,
      _ => false,
    }
  }

  /// Open the decoder. The only place that does.
  pub(super) fn open(&self) -> CodecResult<CodecContext> {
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
        let size = data_size(description.len())?;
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
  /// The next chunk is the first one since opening or flushing
  interrupted: bool,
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
      interrupted: true,
      skip_frame: false,
    })
  }

  /// Decode a chunk. Samples decoded before an error are in `output` too.
  pub fn decode(
    &mut self,
    data: &[u8],
    timestamp: i64,
    output: &mut dyn Sink<DecodedAudio>,
  ) -> CodecResult<()> {
    if std::mem::take(&mut self.interrupted) {
      self.timeline = Timeline::starting_at(timestamp);
      self.priming.restart(timestamp);
      self.skip_frame = self.codec == AVCodecID::Vorbis;
      if self.codec == AVCodecID::Mp3
        && let Some(header) = mp3::parse_info_header(data)
      {
        self.priming.remaining = header.encoder_delay.unwrap_or(0);
        return Ok(());
      }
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
    self.interrupted = true;
    Ok(())
  }

  fn receive(&mut self, output: &mut dyn Sink<DecodedAudio>) -> CodecResult<()> {
    while let Some(frame) = self.context.receive_frame()? {
      let samples = frame.nb_samples();
      let sample_rate = frame.sample_rate();
      if samples == 0 {
        continue;
      }
      if frame.channels() == 0 {
        return Err(CodecError::InvalidState(
          "decoded audio frame has no channels".into(),
        ));
      }
      // Some streams repeat the rate in every frame, whatever the configuration says
      if !SAMPLE_RATES.contains(&sample_rate) {
        return Err(CodecError::InvalidState(format!(
          "the stream has a sample rate of {sample_rate} Hz, not {} to {} Hz",
          SAMPLE_RATES.start(),
          SAMPLE_RATES.end()
        )));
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
      let timestamp = self.timeline.output_timestamp(
        timestamp.saturating_add(rounded_us(discarded, sample_rate)),
        self.priming.longest_lead(sample_rate),
      );
      let mut frame = keep_from(frame, discarded)?;
      frame.set_pts(timestamp);
      output.push(DecodedAudio { frame, timestamp });
    }
    Ok(())
  }
}

/// Encoder delay at the start of the stream (W3C: priming samples to discard)
///
/// The spec sets it when the codec is configured, and not again by a flush, so
/// that decoding on after one loses nothing. Chrome drops it after every flush.
/// That is right for the start of a stream, so it is done here too when the first
/// chunk after a flush has the timestamp of the first one of all.
#[derive(Debug, Default)]
struct Priming {
  /// What the decoder's description says
  configured: u32,
  remaining: u32,
  /// Timestamp of the chunk the stream starts with
  start: Option<i64>,
}

impl Priming {
  fn new(settings: &AudioDecoderSettings) -> Self {
    let head = match (settings.codec, &settings.description) {
      (AVCodecID::Opus, Some(description)) => OpusHead::parse(description),
      _ => None,
    };
    Self {
      configured: head.map_or(0, |head| head.pre_skip as u32),
      ..Self::default()
    }
  }

  /// A chunk with this timestamp is the first one since opening or flushing
  fn restart(&mut self, timestamp: i64) {
    if *self.start.get_or_insert(timestamp) == timestamp {
      self.remaining = self.configured;
    }
  }

  /// How many of the next `samples` samples to discard
  fn take(&mut self, samples: u32) -> u32 {
    let discarded = samples.min(self.remaining);
    self.remaining -= discarded;
    discarded
  }

  /// Longest time from the first chunk to the first sample that the codec can
  /// cause: the priming samples, a Vorbis block that only primes the next one, or
  /// an MP3 header frame and the delay it tells
  fn longest_lead(&self, sample_rate: u32) -> i64 {
    const LONGEST_VORBIS_BLOCK: i64 = 8192;
    samples_to_us(self.configured as i64 + LONGEST_VORBIS_BLOCK, sample_rate)
  }
}

/// Timestamps of the samples decoded between two flushes
///
/// A chunk's timestamp is that of its first sample, so what the codec leaves out
/// at the start would push the audio back. Chrome and the web platform tests
/// want this only for streams that start before zero, as muxers write them to
/// say that the priming plays before the start; any other stream's first sample
/// gets the first chunk's timestamp. Later samples keep the same distance to
/// their chunks, so the audio stays free of gaps.
#[derive(Debug, Default)]
struct Timeline {
  first_chunk: i64,
  /// Added to every timestamp; None before the first samples come out
  offset: Option<i64>,
  /// The last timestamp the decoder gave, and the samples since
  anchor: (i64, i64),
}

impl Timeline {
  fn starting_at(first_chunk: i64) -> Self {
    Self {
      first_chunk,
      offset: None,
      anchor: (first_chunk, 0),
    }
  }

  /// Timestamp of the next `samples` samples. A chunk that decodes to several
  /// frames gives only the first one a timestamp.
  fn advance(&mut self, timestamp: i64, samples: u32, sample_rate: u32) -> i64 {
    if timestamp != AV_NOPTS_VALUE {
      self.anchor = (timestamp, 0);
    }
    let (anchor, position) = self.anchor;
    self.anchor.1 += samples as i64;
    anchor.saturating_add(samples_to_us(position, sample_rate))
  }

  fn output_timestamp(&mut self, timestamp: i64, longest_lead: i64) -> i64 {
    let lead = timestamp.saturating_sub(self.first_chunk);
    // A longer lead is a gap between the chunks
    let moves_back = self.first_chunk >= 0 && (0..=longest_lead).contains(&lead);
    let offset = *self
      .offset
      .get_or_insert(if moves_back { -lead } else { 0 });
    timestamp.saturating_add(offset)
  }
}

/// Length of `samples` samples, rounded as the spec does for discarded samples
fn rounded_us(samples: u32, sample_rate: u32) -> i64 {
  (samples as f64 / sample_rate as f64 * 1_000_000.0).round() as i64
}

/// The samples of a frame from `start` on. They are copied when the frame would
/// hold on to much more memory than they need: the libopus wrapper makes room for
/// the longest packet every time, others for the longest frame of the stream.
fn keep_from(frame: Frame, start: u32) -> CodecResult<Frame> {
  let format = frame.sample_format();
  let (planes, channels_per_plane) = if format.is_planar() {
    (frame.channels() as usize, 1)
  } else {
    (1, frame.channels() as usize)
  };
  let stride = format.bytes_per_sample() * channels_per_plane;
  let samples = frame.nb_samples() - start;
  // For audio the line size is that of the buffer
  let allocated = frame.linesize(0).max(0) as usize;
  if start == 0 && allocated <= samples as usize * stride * 3 / 2 + MAX_PADDING {
    return Ok(frame);
  }
  let mut kept = Frame::new_audio(samples, frame.channels(), frame.sample_rate(), format)?;
  for plane in 0..planes {
    let (Some(source), Some(target)) = (
      frame.audio_channel_data(plane),
      kept.audio_channel_data_mut(plane),
    ) else {
      return Err(CodecError::InvalidState("audio frame without data".into()));
    };
    target.copy_from_slice(&source[start as usize * stride..]);
  }
  Ok(kept)
}

/// Bytes FFmpeg may add to a plane so that vector code can read past its end
const MAX_PADDING: usize = 256;

#[cfg(test)]
mod tests {
  use super::super::{
    AacFormat, AudioEncoderCodec, AudioEncoderSession, AudioEncoderSettings, OpusApplication,
    OpusEncoderSettings, OpusSignal,
  };
  use super::*;
  use crate::codec::EncodedData;
  use crate::ffi::AVSampleFormat;

  #[test]
  fn a_stream_from_zero_keeps_its_first_timestamp() {
    let mut timeline = Timeline::starting_at(42);
    assert_eq!(timeline.advance(42, 960, 48_000), 42);
    // 312 samples were discarded
    assert_eq!(timeline.output_timestamp(42 + 6_500, 200_000), 42);
    assert_eq!(timeline.advance(20_042, 960, 48_000), 20_042);
    assert_eq!(timeline.output_timestamp(20_042, 200_000), 13_542);
  }

  #[test]
  fn a_stream_from_before_zero_moves_along() {
    let mut timeline = Timeline::starting_at(-42);
    assert_eq!(timeline.output_timestamp(-42 + 6_500, 200_000), 6_458);
    assert_eq!(timeline.output_timestamp(19_958, 200_000), 19_958);
  }

  #[test]
  fn a_gap_after_the_first_chunk_is_no_lead() {
    let mut timeline = Timeline::starting_at(0);
    assert_eq!(timeline.output_timestamp(5_000_000, 200_000), 5_000_000);
  }

  #[test]
  fn priming_is_dropped_again_only_at_the_start_of_the_stream() {
    let mut priming = Priming {
      configured: 312,
      ..Priming::default()
    };
    priming.restart(20_000);
    assert_eq!(priming.take(120), 120);
    // A seek before the priming ended, then one to the start
    priming.restart(60_000);
    assert_eq!(priming.take(960), 192);
    priming.restart(80_000);
    assert_eq!(priming.take(960), 0);
    priming.restart(20_000);
    assert_eq!(priming.take(960), 312);
  }

  #[test]
  fn frames_without_a_timestamp_follow_the_last_one() {
    let mut timeline = Timeline::starting_at(1_000);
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
      let frame = keep_from(frame, 2).unwrap();
      assert_eq!(frame.nb_samples(), 3);
      for plane in 0..planes {
        let expected: Vec<u8> = (2 * stride..5 * stride)
          .map(|i| (plane * 100 + i) as u8)
          .collect();
        assert_eq!(frame.audio_channel_data(plane).unwrap(), expected);
      }
    }
  }

  #[test]
  fn decoded_audio_holds_no_spare_memory() {
    let opus = |frame_duration| {
      AudioEncoderCodec::Opus(OpusEncoderSettings {
        application: OpusApplication::Audio,
        signal: OpusSignal::Auto,
        frame_duration,
        complexity: 5,
        packet_loss_percent: 0,
        in_band_fec: false,
        dtx: false,
      })
    };
    for (encoder, decoder) in [
      (opus(2_500), AVCodecID::Opus),
      (opus(20_000), AVCodecID::Opus),
      (AudioEncoderCodec::Aac(AacFormat::Adts), AVCodecID::Aac),
      (AudioEncoderCodec::Mp3, AVCodecID::Mp3),
      (AudioEncoderCodec::Ac3, AVCodecID::Ac3),
    ] {
      let mut encoder = AudioEncoderSession::open(AudioEncoderSettings {
        codec: encoder,
        sample_rate: 48_000,
        channels: 2,
        bitrate: 128_000,
        constant_bitrate: false,
        high_depth: false,
      })
      .unwrap();
      let mut input = Frame::new_audio(9_600, 2, 48_000, AVSampleFormat::Fltp).unwrap();
      for plane in 0..2 {
        input.audio_channel_data_mut(plane).unwrap().fill(0);
      }
      let mut chunks = Vec::new();
      encoder.encode(&input, 0, &mut chunks).unwrap();
      encoder.flush(&mut chunks).unwrap();

      let settings = AudioDecoderSettings {
        codec: decoder,
        sample_rate: 48_000,
        channels: 2,
        description: None,
      };
      let mut session = AudioDecoderSession::open(&settings).unwrap();
      let mut output = Vec::new();
      for chunk in &chunks {
        let data = match &chunk.data {
          EncodedData::Packet(packet) => packet.as_slice(),
          EncodedData::Bytes(bytes) => bytes,
        };
        session.decode(data, chunk.timestamp, &mut output).unwrap();
      }
      session.flush(&mut output).unwrap();
      assert!(!output.is_empty());
      for DecodedAudio { frame, .. } in &output {
        let needed = frame.audio_channel_data(0).unwrap().len();
        let allocated = frame.linesize(0) as usize;
        assert!(
          allocated < needed * 2,
          "{decoder:?}: {allocated} bytes for {needed}"
        );
      }
    }
  }
}
