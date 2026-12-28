//! Audio encoding session

use std::ops::Range;

use super::aac::AdtsHeader;
use super::options::{OptionValue, has_option, set_option};
use super::{SAMPLE_RATES, layout, opus, samples_to_us};
use crate::codec::resampler::{AudioSpec, Resampler};
use crate::codec::{
  AudioSampleBuffer, CodecContext, CodecError, CodecResult, EncodedData, Frame, Packet, Sink,
};
use crate::ffi::{
  AVSampleFormat,
  accessors::{
    ffctx_get_initial_padding, ffctx_set_bit_rate, ffctx_set_bits_per_raw_sample,
    ffctx_set_channel_layout, ffctx_set_channels, ffctx_set_sample_fmt, ffctx_set_sample_rate,
    ffctx_set_thread_count, ffctx_set_time_base,
  },
};

/// A shorter last frame of ALAC is written without compression, which any decoder understands.
/// FFmpeg's encoder reserves too little for the headers that compression needs with 3 and more
/// channels, and ends the process when up to 3 samples do not make up for that. So few samples get
/// no smaller by it anyway.
const ALAC_COMPRESSES_FROM: usize = 16;

/// Everything that decides the encoded stream
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEncoderSettings {
  pub codec: AudioEncoderCodec,
  pub sample_rate: u32,
  pub channels: u32,
  /// Bits per second. Codecs without rate control ignore it. 0 is the encoder's
  /// default quality, for Vorbis only.
  pub bitrate: u64,
  pub constant_bitrate: bool,
  /// Samples of 24 bits instead of 16, for FLAC and ALAC only. See `AudioEncoderSession::fit_depth`.
  pub high_depth: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AudioEncoderCodec {
  Opus(OpusEncoderSettings),
  /// AAC-LC
  Aac(AacFormat),
  Mp3,
  Flac {
    /// Samples per block; None lets the encoder choose
    block_size: Option<u32>,
    compression_level: u32,
  },
  Vorbis,
  Alac,
  Ac3,
  Pcm(PcmFormat),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AacFormat {
  /// Raw frames, described by an AudioSpecificConfig
  Raw,
  /// Frames with a header each
  Adts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmFormat {
  U8,
  S16,
  S24,
  S32,
  F32,
  Mulaw,
  Alaw,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpusEncoderSettings {
  pub application: OpusApplication,
  pub signal: OpusSignal,
  /// Microseconds: a multiple of 2500, at most 120000
  pub frame_duration: u32,
  /// 0 to 10
  pub complexity: u32,
  /// 0 to 100
  pub packet_loss_percent: u32,
  pub in_band_fec: bool,
  pub dtx: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusApplication {
  Voip,
  Audio,
  LowDelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusSignal {
  Auto,
  Voice,
  Music,
}

/// How many samples to convert from `source_rate` to `target_rate` in one go, so that neither they
/// nor the result are many. The memory a frame needs then depends neither on its length nor on
/// the ratio of the rates.
fn slice_length(source_rate: u32, target_rate: u32) -> usize {
  const MOST: u64 = 65_536;
  let slice = MOST * u64::from(source_rate) / u64::from(target_rate);
  slice.clamp(1, MOST) as usize
}

/// Highest bitrate per channel libopus takes
const OPUS_MAX_CHANNEL_BITRATE: u64 = 256_000;

impl OpusEncoderSettings {
  /// Microseconds libopus encodes in one go
  const NATIVE_DURATIONS: [u32; 9] = [
    2_500, 5_000, 10_000, 20_000, 40_000, 60_000, 80_000, 100_000, 120_000,
  ];

  /// Longest native duration that the packets can be made of
  fn native_duration(&self) -> u32 {
    Self::NATIVE_DURATIONS
      .into_iter()
      .rfind(|native| self.frame_duration.is_multiple_of(*native))
      .unwrap_or(2_500)
  }

  /// Native packets in one chunk
  fn packets_per_chunk(&self) -> usize {
    (self.frame_duration / self.native_duration()) as usize
  }
}

impl AudioEncoderCodec {
  /// What users call it
  pub fn name(&self) -> &'static str {
    match self {
      Self::Opus(_) => "Opus",
      Self::Aac(_) => "AAC",
      Self::Mp3 => "MP3",
      Self::Flac { .. } => "FLAC",
      Self::Vorbis => "Vorbis",
      Self::Alac => "ALAC",
      Self::Ac3 => "AC-3",
      Self::Pcm(_) => "PCM",
    }
  }
}

impl AudioEncoderSettings {
  fn encoder_name(&self) -> &'static str {
    match &self.codec {
      AudioEncoderCodec::Opus(_) => "libopus",
      AudioEncoderCodec::Aac(_) => "aac",
      AudioEncoderCodec::Mp3 => "libmp3lame",
      AudioEncoderCodec::Flac { .. } => "flac",
      AudioEncoderCodec::Vorbis => "libvorbis",
      AudioEncoderCodec::Alac => "alac",
      AudioEncoderCodec::Ac3 => "ac3",
      AudioEncoderCodec::Pcm(PcmFormat::U8) => "pcm_u8",
      AudioEncoderCodec::Pcm(PcmFormat::S16) => "pcm_s16le",
      AudioEncoderCodec::Pcm(PcmFormat::S24) => "pcm_s24le",
      AudioEncoderCodec::Pcm(PcmFormat::S32) => "pcm_s32le",
      AudioEncoderCodec::Pcm(PcmFormat::F32) => "pcm_f32le",
      AudioEncoderCodec::Pcm(PcmFormat::Mulaw) => "pcm_mulaw",
      AudioEncoderCodec::Pcm(PcmFormat::Alaw) => "pcm_alaw",
    }
  }

  /// The rates the encoder says it takes; empty when it does not say
  pub(super) fn encoder_sample_rates(&self) -> Vec<u32> {
    let encoder = CodecContext::new_encoder_by_name(self.encoder_name());
    let rates = encoder.map_or(&[][..], |encoder| encoder.sample_rates());
    rates.iter().map(|rate| *rate as u32).collect()
  }

  /// The samples the encoder is fed with
  pub(super) fn encoder_input(&self) -> AudioSpec {
    let format = match &self.codec {
      AudioEncoderCodec::Opus(_) | AudioEncoderCodec::Pcm(PcmFormat::F32) => AVSampleFormat::Flt,
      AudioEncoderCodec::Aac(_) | AudioEncoderCodec::Vorbis | AudioEncoderCodec::Ac3 => {
        AVSampleFormat::Fltp
      }
      // The encoders take the upper 24 bits
      AudioEncoderCodec::Flac { .. } if self.high_depth => AVSampleFormat::S32,
      AudioEncoderCodec::Alac if self.high_depth => AVSampleFormat::S32p,
      AudioEncoderCodec::Mp3 | AudioEncoderCodec::Alac => AVSampleFormat::S16p,
      AudioEncoderCodec::Flac { .. }
      | AudioEncoderCodec::Pcm(PcmFormat::S16 | PcmFormat::Mulaw | PcmFormat::Alaw) => {
        AVSampleFormat::S16
      }
      AudioEncoderCodec::Pcm(PcmFormat::S24 | PcmFormat::S32) => AVSampleFormat::S32,
      AudioEncoderCodec::Pcm(PcmFormat::U8) => AVSampleFormat::U8,
    };
    let sample_rate = match (&self.codec, self.sample_rate) {
      // Opus itself knows only these rates; 48 kHz holds everything else
      (AudioEncoderCodec::Opus(_), 8_000 | 12_000 | 16_000 | 24_000) => self.sample_rate,
      (AudioEncoderCodec::Opus(_), _) => 48_000,
      _ => self.sample_rate,
    };
    AudioSpec {
      channels: self.channels,
      sample_rate,
      format,
    }
  }

  /// Channel mask to open the encoder with; None for FFmpeg's default order
  fn channel_layout(&self) -> Option<u64> {
    match (&self.codec, self.channels) {
      (AudioEncoderCodec::Pcm(_), _) => None,
      (_, 3) => Some(layout::SURROUND),
      (
        AudioEncoderCodec::Opus(_) | AudioEncoderCodec::Vorbis | AudioEncoderCodec::Flac { .. },
        4,
      ) => Some(layout::QUAD),
      (_, 4) => Some(layout::FOUR_POINT_ZERO),
      (_, 5) => Some(layout::FIVE_POINT_ZERO_BACK),
      (_, 6) => Some(layout::FIVE_POINT_ONE_BACK),
      (AudioEncoderCodec::Alac | AudioEncoderCodec::Aac(_), 7) => Some(layout::SIX_POINT_ONE_BACK),
      (AudioEncoderCodec::Alac, 8) => Some(layout::SEVEN_POINT_ONE_WIDE),
      (_, 7) => Some(layout::SIX_POINT_ONE),
      _ => None,
    }
  }

  /// Open the encoder. The only place that does, so a configuration reported as
  /// supported is one that opened with every option in effect.
  pub(super) fn open(&self) -> CodecResult<OpenEncoder> {
    self.open_with(|_| Ok(()))
  }

  /// `add_options` comes after all others.
  fn open_with(
    &self,
    add_options: impl FnOnce(&mut CodecContext) -> CodecResult<()>,
  ) -> CodecResult<OpenEncoder> {
    let mut context = CodecContext::new_encoder_by_name(self.encoder_name())?;
    let input = self.encoder_input();
    // SAFETY: the context is valid and not open yet
    unsafe {
      let ctx = context.as_mut_ptr();
      ffctx_set_sample_rate(ctx, input.sample_rate as i32);
      ffctx_set_sample_fmt(ctx, input.format.as_raw());
      if self.high_depth {
        ffctx_set_bits_per_raw_sample(ctx, 24);
      }
      match self.channel_layout() {
        Some(mask) => ffctx_set_channel_layout(ctx, mask),
        None => ffctx_set_channels(ctx, input.channels as i32),
      }
      ffctx_set_time_base(ctx, 1, input.sample_rate as i32);
      ffctx_set_thread_count(ctx, 1);
    }
    self.set_codec_options(&mut context)?;
    add_options(&mut context)?;
    context.open()?;
    Ok(OpenEncoder {
      frame_size: context.frame_size() as usize,
      context,
      without_prediction: false,
    })
  }

  /// What `AudioDecoderConfig.description` has to hold for the stream
  fn describe(&self, encoder: &OpenEncoder) -> Option<Vec<u8>> {
    let extradata = encoder.context.extradata().map(<[u8]>::to_vec);
    match &self.codec {
      AudioEncoderCodec::Opus(_) => extradata.map(|mut head| {
        opus::set_input_sample_rate(&mut head, self.sample_rate);
        head
      }),
      AudioEncoderCodec::Flac { .. } => extradata.map(|info| flac_stream_header(&info)),
      AudioEncoderCodec::Aac(AacFormat::Raw)
      | AudioEncoderCodec::Vorbis
      | AudioEncoderCodec::Alac => extradata,
      // Their chunks describe themselves
      AudioEncoderCodec::Aac(AacFormat::Adts)
      | AudioEncoderCodec::Mp3
      | AudioEncoderCodec::Ac3
      | AudioEncoderCodec::Pcm(_) => None,
    }
  }

  fn set_codec_options(&self, context: &mut CodecContext) -> CodecResult<()> {
    let mut bitrate = self.bitrate;
    match &self.codec {
      AudioEncoderCodec::Opus(opus) => {
        let highest = OPUS_MAX_CHANNEL_BITRATE * self.channels as u64;
        if bitrate > highest {
          tracing::warn!(target: "webcodecs", bitrate, highest, "Opus bitrate limited");
          bitrate = highest;
        }
        let application = match opus.application {
          OpusApplication::Voip => c"voip",
          OpusApplication::Audio => c"audio",
          OpusApplication::LowDelay => c"lowdelay",
        };
        set_option(context, c"application", OptionValue::Text(application))?;
        if self.channels > 2 {
          // The default mapping swaps the center and back channels of 5 and 7
          // channels. This one also keeps the LFE channel narrow, as libopus means to.
          set_option(context, c"mapping_family", OptionValue::Int(1))?;
        }
        let duration = opus.native_duration() as f64 / 1_000.0;
        set_option(context, c"frame_duration", OptionValue::Float(duration))?;
        // Constrained is what libopus does unless told otherwise
        let vbr = if self.constant_bitrate {
          c"off"
        } else {
          c"constrained"
        };
        set_option(context, c"vbr", OptionValue::Text(vbr))?;
        let complexity = OptionValue::Int(opus.complexity as i64);
        set_option(context, c"compression_level", complexity)?;
        let loss = OptionValue::Int(opus.packet_loss_percent as i64);
        set_option(context, c"packet_loss", loss)?;
        set_option(context, c"fec", OptionValue::Int(opus.in_band_fec as i64))?;
        set_option(context, c"dtx", OptionValue::Int(opus.dtx as i64))?;
        self.set_opus_signal(context, opus.signal)?;
      }
      AudioEncoderCodec::Mp3 => {
        let average = OptionValue::Int(!self.constant_bitrate as i64);
        set_option(context, c"abr", average)?;
      }
      AudioEncoderCodec::Flac {
        block_size,
        compression_level,
      } => {
        if let Some(size) = block_size {
          set_option(context, c"frame_size", OptionValue::Int(*size as i64))?;
        }
        let level = OptionValue::Int(*compression_level as i64);
        set_option(context, c"compression_level", level)?;
      }
      AudioEncoderCodec::Vorbis => {
        if self.constant_bitrate {
          let limit = OptionValue::Int(self.bitrate as i64);
          set_option(context, c"minrate", limit)?;
          set_option(context, c"maxrate", limit)?;
        }
      }
      AudioEncoderCodec::Aac(_)
      | AudioEncoderCodec::Alac
      | AudioEncoderCodec::Ac3
      | AudioEncoderCodec::Pcm(_) => {}
    }
    // SAFETY: the context is valid and not open yet
    unsafe { ffctx_set_bit_rate(context.as_mut_ptr(), bitrate as i64) };
    Ok(())
  }

  /// The signal hint tunes the encoder's mode decisions. FFmpeg's wrapper does
  /// not pass it on unless it was patched to.
  fn set_opus_signal(&self, context: &mut CodecContext, signal: OpusSignal) -> CodecResult<()> {
    let value = match signal {
      OpusSignal::Auto => return Ok(()),
      OpusSignal::Voice => c"voice",
      OpusSignal::Music => c"music",
    };
    if has_option(context, c"signal") {
      return set_option(context, c"signal", OptionValue::Text(value));
    }
    tracing::warn!(
      target: "webcodecs",
      ?signal,
      "This FFmpeg build cannot pass the Opus signal hint on; libopus detects the signal itself"
    );
    Ok(())
  }
}

/// The start of a FLAC file: the magic and the only metadata block, STREAMINFO,
/// which is all FFmpeg gives
pub fn flac_stream_header(stream_info: &[u8]) -> Vec<u8> {
  const LAST_BLOCK: u8 = 0x80;
  let mut header = b"fLaC".to_vec();
  header.extend_from_slice(&[LAST_BLOCK, 0, 0, stream_info.len() as u8]);
  header.extend_from_slice(stream_info);
  header
}

pub(super) struct OpenEncoder {
  context: CodecContext,
  /// Samples per packet, 0 when any number goes
  frame_size: usize,
  /// The next packet does not depend on the ones before it
  without_prediction: bool,
}

impl OpenEncoder {
  /// Let a decoder start with the next packet. Opus predicts from the packets
  /// before, and a decoder without them can make the sound many times too loud.
  /// Only a patched FFmpeg can switch that off.
  fn start_anew(&mut self) -> CodecResult<()> {
    if has_option(&mut self.context, c"prediction") {
      set_option(&mut self.context, c"prediction", OptionValue::Int(0))?;
      self.without_prediction = true;
    }
    Ok(())
  }

  fn encode(&mut self, frame: &Frame) -> CodecResult<Vec<Packet>> {
    let packets = self.context.encode(Some(frame))?;
    if self.without_prediction && !packets.is_empty() {
      set_option(&mut self.context, c"prediction", OptionValue::Int(1))?;
      self.without_prediction = false;
    }
    Ok(packets)
  }

  /// Samples the encoder puts before the audio
  fn delay(&self) -> usize {
    // SAFETY: the context is valid and open
    unsafe { ffctx_get_initial_padding(self.context.as_ptr()) }.max(0) as usize
  }
}

/// One encoded chunk
pub struct EncodedAudio {
  pub data: EncodedData,
  /// Microseconds
  pub timestamp: i64,
  /// Microseconds
  pub duration: i64,
  /// Microseconds by which the sound comes later than `timestamp`, out of a decoder that discards
  /// nothing
  pub delay: i64,
}

/// Turns frames of any format, rate, channel count and length into chunks
///
/// Chunks follow each other without gaps from the timestamp of the first frame
/// after opening or flushing, as in Chrome.
pub struct AudioEncoderSession {
  settings: AudioEncoderSettings,
  /// None after a flush that ended the stream; the next frame opens a new one
  encoder: Option<OpenEncoder>,
  description: Option<Vec<u8>>,
  converter: Option<Resampler>,
  buffer: AudioSampleBuffer,
  packager: Packager,
  /// Timestamp of the first frame since opening or flushing; None before it
  base_timestamp: Option<i64>,
  /// Samples given to the encoder since it was opened
  encoded_samples: i64,
  /// Samples in the packets since the frame of `base_timestamp` came
  position: i64,
  /// Whether `fit_depth` has seen the first audio
  depth_is_known: bool,
}

impl AudioEncoderSession {
  pub fn open(settings: AudioEncoderSettings) -> CodecResult<Self> {
    let encoder = settings.open()?;
    let description = settings.describe(&encoder);
    let input = settings.encoder_input();
    Ok(Self {
      buffer: AudioSampleBuffer::new(
        input.channels,
        input.sample_rate,
        input.format,
        settings.channel_layout(),
      ),
      packager: Packager::new(&settings)?,
      settings,
      encoder: Some(encoder),
      description,
      converter: None,
      base_timestamp: None,
      encoded_samples: 0,
      position: 0,
      depth_is_known: false,
    })
  }

  /// Choose the depth of FLAC and ALAC by the first frame, before it is encoded: 24 bits for one that
  /// has more than 16. A stream has one depth, so later frames are converted to it.
  ///
  /// Returns whether the encoder was opened again, which then has another description.
  pub fn fit_depth(&mut self, frame: &Frame) -> CodecResult<bool> {
    use AVSampleFormat::{Flt, Fltp, S32, S32p};
    let is_first = !std::mem::replace(&mut self.depth_is_known, true);
    let is_lossless = matches!(
      self.settings.codec,
      AudioEncoderCodec::Flac { .. } | AudioEncoderCodec::Alac
    );
    let is_deep = matches!(frame.sample_format(), S32 | S32p | Flt | Fltp);
    if !(is_first && is_lossless && is_deep) {
      return Ok(false);
    }
    let mut settings = self.settings.clone();
    settings.high_depth = true;
    *self = Self::open(settings)?;
    self.depth_is_known = true;
    Ok(true)
  }

  /// Data a decoder needs besides the chunks
  pub fn description(&self) -> Option<&[u8]> {
    self.description.as_deref()
  }

  /// Encode a frame. Chunks finished before an error are in `output` too.
  pub fn encode(
    &mut self,
    frame: &Frame,
    timestamp: i64,
    output: &mut dyn Sink<EncodedAudio>,
  ) -> CodecResult<()> {
    if frame.nb_samples() == 0 {
      return Ok(());
    }
    if self.base_timestamp.is_none() {
      self.base_timestamp = Some(timestamp);
      self.position = 0;
    }

    let source = AudioSpec::of_frame(frame);
    if !SAMPLE_RATES.contains(&source.sample_rate) {
      return Err(CodecError::InvalidConfig(format!(
        "the audio has a sampleRate of {} Hz, not {} to {} Hz",
        source.sample_rate,
        SAMPLE_RATES.start(),
        SAMPLE_RATES.end()
      )));
    }
    if self
      .converter
      .as_ref()
      .is_some_and(|converter| converter.source() != source)
    {
      self.drain_converter(output)?;
    }
    let samples = frame.nb_samples() as usize;
    let slice = match self.encoder()?.frame_size {
      // Encoders without frames make one chunk of what they get, so it has to be all
      0 => samples,
      _ => slice_length(
        source.sample_rate,
        self.settings.encoder_input().sample_rate,
      ),
    };
    for start in (0..samples).step_by(slice) {
      let range = start..(start + slice).min(samples);
      if source == self.settings.encoder_input() {
        self.encode_converted(frame, range, output)?;
      } else {
        let converted = self.converter(source)?.convert(frame, range)?;
        self.encode_converted(&converted, 0..converted.nb_samples() as usize, output)?;
      }
    }
    Ok(())
  }

  fn converter(&mut self, source: AudioSpec) -> CodecResult<&mut Resampler> {
    match &mut self.converter {
      Some(converter) => Ok(converter),
      none => Ok(none.insert(Resampler::new(
        source,
        self.settings.encoder_input(),
        self.settings.channel_layout(),
      )?)),
    }
  }

  /// Encode everything given so far. The session accepts more frames afterwards.
  pub fn flush(&mut self, output: &mut dyn Sink<EncodedAudio>) -> CodecResult<()> {
    if self.base_timestamp.is_none() {
      return Ok(());
    }
    self.drain_converter(output)?;
    match self.settings.codec {
      AudioEncoderCodec::Opus(_) | AudioEncoderCodec::Ac3 => self.push_out(output)?,
      _ => self.end_stream(output)?,
    }
    self.base_timestamp = None;
    Ok(())
  }

  /// The converter holds samples back; encode them and drop it
  fn drain_converter(&mut self, output: &mut dyn Sink<EncodedAudio>) -> CodecResult<()> {
    match self.converter.take() {
      Some(converter) => {
        let rest = converter.drain()?;
        self.encode_converted(&rest, 0..rest.nb_samples() as usize, output)
      }
      None => Ok(()),
    }
  }

  /// libopus and the AC-3 encoder never give out the samples they hold back at the
  /// end. Silence as long as their delay pushes these out, and more of it fills the
  /// last chunk.
  fn push_out(&mut self, output: &mut dyn Sink<EncodedAudio>) -> CodecResult<()> {
    let encoder = self.encoder()?;
    let (frame_size, delay) = (encoder.frame_size, encoder.delay());
    let chunk_size = frame_size * self.packager.packets_per_chunk();
    let pending = self.packager.pending_packets() * frame_size + self.buffer.len() + delay;
    let missing = pending.next_multiple_of(chunk_size) - pending;
    self.buffer.push_silence(delay + missing);
    self.encode_full_frames(output)?;
    self.encoder()?.start_anew()
  }

  /// Encode the rest of the buffer and close the encoder: the others only give
  /// their last packets out at the end of the stream, which nothing can follow.
  fn end_stream(&mut self, output: &mut dyn Sink<EncodedAudio>) -> CodecResult<()> {
    let rest = self.buffer.len();
    if self.settings.codec == AudioEncoderCodec::Alac && (1..ALAC_COMPRESSES_FROM).contains(&rest) {
      // It gives out every packet at once, so nothing is lost with the open one.
      let level = OptionValue::Int(0);
      let open = |context: &mut _| set_option(context, c"compression_level", level);
      self.encoder = Some(self.settings.open_with(open)?);
    }
    if rest > 0 {
      let frame = self.buffer.take(rest)?;
      self.encode_frame(frame, output)?;
    }
    if let Some(mut encoder) = self.encoder.take() {
      let packets = encoder.context.encode(None)?;
      self.emit(packets, encoder.delay(), encoder.frame_size, output)?;
    }
    self.encoded_samples = 0;
    Ok(())
  }

  /// Encode the samples `range` of a frame that is what the encoder takes
  fn encode_converted(
    &mut self,
    frame: &Frame,
    range: Range<usize>,
    output: &mut dyn Sink<EncodedAudio>,
  ) -> CodecResult<()> {
    let samples = frame.nb_samples() as usize;
    let frame_size = self.encoder()?.frame_size;
    // A frame of just the right size needs no copy
    if self.buffer.is_empty()
      && samples > 0
      && range == (0..samples)
      && (frame_size == 0 || samples == frame_size)
    {
      let mut frame = frame.shallow_clone()?;
      frame.set_channel_layout(self.settings.channel_layout())?;
      return self.encode_frame(frame, output);
    }
    self.buffer.push(frame, range)?;
    self.encode_full_frames(output)
  }

  fn encode_full_frames(&mut self, output: &mut dyn Sink<EncodedAudio>) -> CodecResult<()> {
    let frame_size = match self.encoder()?.frame_size {
      0 => self.buffer.len().max(1),
      frame_size => frame_size,
    };
    while self.buffer.len() >= frame_size {
      let frame = self.buffer.take(frame_size)?;
      self.encode_frame(frame, output)?;
    }
    Ok(())
  }

  fn encode_frame(
    &mut self,
    mut frame: Frame,
    output: &mut dyn Sink<EncodedAudio>,
  ) -> CodecResult<()> {
    frame.set_pts(self.encoded_samples);
    self.encoded_samples += frame.nb_samples() as i64;
    let encoder = self.encoder()?;
    let packets = encoder.encode(&frame)?;
    let (delay, frame_size) = (encoder.delay(), encoder.frame_size);
    self.emit(packets, delay, frame_size, output)
  }

  fn encoder(&mut self) -> CodecResult<&mut OpenEncoder> {
    match &mut self.encoder {
      Some(encoder) => Ok(encoder),
      none => Ok(none.insert(self.settings.open()?)),
    }
  }

  /// Turn packets into chunks. They follow each other from the timestamp of the
  /// first frame, although the first one starts with the samples the encoder put
  /// before it.
  fn emit(
    &mut self,
    packets: Vec<Packet>,
    delay: usize,
    frame_size: usize,
    output: &mut dyn Sink<EncodedAudio>,
  ) -> CodecResult<()> {
    let sample_rate = self.settings.encoder_input().sample_rate;
    let base_timestamp = self.base_timestamp.unwrap_or(0);
    let delay = samples_to_us(delay as i64, sample_rate);
    let mut add = |data, start, samples| {
      let timestamp = base_timestamp
        .checked_add(samples_to_us(start, sample_rate))
        .ok_or_else(|| CodecError::InvalidState("timestamp out of range".into()))?;
      output.push(EncodedAudio {
        data,
        timestamp,
        duration: samples_to_us(samples, sample_rate),
        delay,
      });
      Ok(())
    };
    for packet in packets {
      // FLAC ends with a packet that only carries its final STREAMINFO
      if packet.is_empty() {
        continue;
      }
      let samples = match packet.duration() {
        // LAME can end with more frames than FFmpeg, which counts the samples it
        // was given, has a duration for. All of them are full.
        duration if duration > 0 && self.settings.codec != AudioEncoderCodec::Mp3 => duration,
        _ => frame_size as i64,
      };
      let start = self.position;
      self.position += samples;
      self.packager.add(packet, start, samples, &mut add)?;
    }
    Ok(())
  }
}

/// Makes chunks out of an encoder's packets. Positions and lengths are in samples.
enum Packager {
  /// Every packet is a chunk
  Plain,
  Adts(AdtsHeader),
  Opus {
    /// Packets that make up one chunk
    packets_per_chunk: usize,
    /// Leave out what need not be transmitted
    dtx: bool,
    pending: Vec<Vec<u8>>,
    /// Position of the first pending packet
    pending_start: i64,
  },
}

impl Packager {
  fn new(settings: &AudioEncoderSettings) -> CodecResult<Self> {
    let unsupported = |message: String| Err(CodecError::InvalidConfig(message));
    let channels = settings.channels;
    Ok(match &settings.codec {
      AudioEncoderCodec::Aac(AacFormat::Adts) => {
        match AdtsHeader::new(settings.sample_rate, settings.channels) {
          Some(header) => Self::Adts(header),
          None => {
            return unsupported(format!(
              "numberOfChannels must be 1 to 6 or 8 for aac.format 'adts', not {channels}"
            ));
          }
        }
      }
      AudioEncoderCodec::Opus(opus) => {
        let packets_per_chunk = opus.packets_per_chunk();
        if packets_per_chunk > 1 && channels > 2 {
          let native = OpusEncoderSettings::NATIVE_DURATIONS.map(|duration| duration.to_string());
          return unsupported(format!(
            "opus.frameDuration must be one of {} for more than 2 channels, not {}",
            native.join(", "),
            opus.frame_duration
          ));
        }
        Self::Opus {
          packets_per_chunk,
          // The rule for packets that need no transmission is for one stream
          dtx: opus.dtx && channels <= 2,
          pending: Vec::new(),
          pending_start: 0,
        }
      }
      _ => Self::Plain,
    })
  }

  fn packets_per_chunk(&self) -> usize {
    match self {
      Self::Opus {
        packets_per_chunk, ..
      } => *packets_per_chunk,
      _ => 1,
    }
  }

  fn pending_packets(&self) -> usize {
    match self {
      Self::Opus { pending, .. } => pending.len(),
      _ => 0,
    }
  }

  fn add(
    &mut self,
    packet: Packet,
    start: i64,
    samples: i64,
    add_chunk: &mut impl FnMut(EncodedData, i64, i64) -> CodecResult<()>,
  ) -> CodecResult<()> {
    match self {
      Self::Plain => add_chunk(EncodedData::Packet(packet), start, samples)?,
      Self::Adts(header) => {
        let data = header.wrap(packet.as_slice())?;
        add_chunk(EncodedData::Bytes(data), start, samples)?;
      }
      Self::Opus {
        packets_per_chunk: 1,
        dtx,
        ..
      } => {
        if !(*dtx && opus::is_untransmitted(packet.as_slice())) {
          add_chunk(EncodedData::Packet(packet), start, samples)?;
        }
      }
      Self::Opus {
        packets_per_chunk,
        dtx,
        pending,
        pending_start,
      } => {
        if pending.is_empty() {
          *pending_start = start;
        }
        pending.push(packet.as_slice().to_vec());
        if pending.len() < *packets_per_chunk {
          return Ok(());
        }
        let packets = std::mem::take(pending);
        if *dtx && packets.iter().all(|packet| opus::is_untransmitted(packet)) {
          return Ok(());
        }
        let merged = opus::merge(&packets)
          .ok_or_else(|| CodecError::InvalidState("libopus made an unreadable packet".into()))?;
        if merged.len() > 1 {
          tracing::debug!(
            target: "webcodecs",
            chunks = merged.len(),
            "The Opus encoder changed its mode, so this frame is split into shorter chunks"
          );
        }
        let mut start = *pending_start;
        for packet in merged {
          let samples = samples * packet.count as i64;
          add_chunk(EncodedData::Bytes(packet.data), start, samples)?;
          start += samples;
        }
      }
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn settings(codec: AudioEncoderCodec) -> AudioEncoderSettings {
    AudioEncoderSettings {
      codec,
      sample_rate: 48_000,
      channels: 2,
      bitrate: 128_000,
      constant_bitrate: false,
      high_depth: false,
    }
  }

  fn opus(frame_duration: u32) -> OpusEncoderSettings {
    OpusEncoderSettings {
      application: OpusApplication::Audio,
      signal: OpusSignal::Auto,
      frame_duration,
      complexity: 5,
      packet_loss_percent: 0,
      in_band_fec: false,
      dtx: false,
    }
  }

  /// A 440 Hz tone, quieter on the second channel
  fn tone(sample_rate: u32, channels: u32, start: usize, samples: u32) -> Frame {
    let format = AVSampleFormat::Fltp;
    let mut frame = Frame::new_audio(samples, channels, sample_rate, format).unwrap();
    for channel in 0..channels as usize {
      let data = frame.audio_channel_data_mut(channel).unwrap();
      for (i, bytes) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let phase = (start + i) as f32 * 440.0 / sample_rate as f32;
        let value = (phase * std::f32::consts::TAU).sin() / (channel + 2) as f32;
        bytes.copy_from_slice(&value.to_ne_bytes());
      }
    }
    frame
  }

  /// Encode `samples` samples in frames of 1000 and flush
  fn encode(
    session: &mut AudioEncoderSession,
    timestamp: i64,
    samples: usize,
  ) -> Vec<EncodedAudio> {
    let sample_rate = session.settings.sample_rate;
    let channels = session.settings.channels;
    let mut output = Vec::new();
    for start in (0..samples).step_by(1000) {
      let frame = tone(
        sample_rate,
        channels,
        start,
        1000.min(samples - start) as u32,
      );
      let timestamp = timestamp + samples_to_us(start as i64, sample_rate);
      session.encode(&frame, timestamp, &mut output).unwrap();
    }
    session.flush(&mut output).unwrap();
    output
  }

  #[test]
  fn native_opus_durations() {
    for (duration, native, packets) in [
      (2_500, 2_500, 1),
      (7_500, 2_500, 3),
      (15_000, 5_000, 3),
      (20_000, 20_000, 1),
      (30_000, 10_000, 3),
      (110_000, 10_000, 11),
      (117_500, 2_500, 47),
      (120_000, 120_000, 1),
    ] {
      let opus = opus(duration);
      assert_eq!(opus.native_duration(), native, "{duration}");
      assert_eq!(opus.packets_per_chunk(), packets, "{duration}");
    }
  }

  #[test]
  fn every_codec_encodes_and_goes_on_after_a_flush() {
    let codecs = [
      AudioEncoderCodec::Opus(opus(20_000)),
      AudioEncoderCodec::Opus(opus(7_500)),
      AudioEncoderCodec::Aac(AacFormat::Raw),
      AudioEncoderCodec::Aac(AacFormat::Adts),
      AudioEncoderCodec::Mp3,
      AudioEncoderCodec::Flac {
        block_size: None,
        compression_level: 5,
      },
      AudioEncoderCodec::Vorbis,
      AudioEncoderCodec::Alac,
      AudioEncoderCodec::Ac3,
      AudioEncoderCodec::Pcm(PcmFormat::S24),
      AudioEncoderCodec::Pcm(PcmFormat::Alaw),
    ];
    for codec in codecs {
      let mut session = AudioEncoderSession::open(settings(codec.clone())).unwrap();
      for timestamp in [-10_000, 5_000_000] {
        let chunks = encode(&mut session, timestamp, 10_000);
        assert_eq!(chunks[0].timestamp, timestamp, "{codec:?}");
        let mut expected = timestamp;
        for chunk in &chunks {
          assert!(!chunk.data.as_slice().is_empty(), "{codec:?}");
          assert!(
            (expected - 20..=expected + 20).contains(&chunk.timestamp),
            "{codec:?}: chunk at {}, expected {expected}",
            chunk.timestamp
          );
          expected = chunk.timestamp + chunk.duration;
        }
        let length = expected - timestamp;
        assert!(
          length >= samples_to_us(10_000, 48_000) - 1,
          "{codec:?}: {length} us"
        );
        // Nothing new, so nothing to encode
        session.flush(&mut Vec::new()).unwrap();
      }
    }
  }

  #[test]
  fn long_audio_needs_little_more_memory_than_itself() {
    let mut settings = settings(AudioEncoderCodec::Flac {
      block_size: None,
      compression_level: 0,
    });
    settings.channels = 1;
    // 20 s, as many samples as the encoder gets of them, and more than that from the start
    for (sample_rate, samples) in [(3_000, 60_000), (48_000, 960_000), (96_000, 1_920_000)] {
      let mut session = AudioEncoderSession::open(settings.clone()).unwrap();
      let mut frame = Frame::new_audio(samples, 1, sample_rate, AVSampleFormat::U8).unwrap();
      frame.audio_channel_data_mut(0).unwrap().fill(0x80);
      let mut output = Vec::new();
      session.encode(&frame, 0, &mut output).unwrap();
      let allocated = session.buffer.allocated_samples();
      assert!(allocated < 200_000, "{sample_rate} Hz: {allocated}");
      session.flush(&mut output).unwrap();
      let end = output.last().map(|chunk| chunk.timestamp + chunk.duration);
      assert!(
        end.is_some_and(|end| (19_999_900..=20_000_100).contains(&end)),
        "{sample_rate} Hz: {end:?}"
      );
    }
  }

  #[test]
  fn absurd_sample_rates_are_refused() {
    let mut session = AudioEncoderSession::open(settings(AudioEncoderCodec::Mp3)).unwrap();
    for (sample_rate, accepted) in [(1, false), (2_999, false), (3_000, true), (768_001, false)] {
      let frame = tone(sample_rate, 2, 0, 100);
      let result = session.encode(&frame, 0, &mut Vec::new());
      assert_eq!(result.is_ok(), accepted, "{sample_rate} Hz: {result:?}");
    }
  }

  #[test]
  fn unsupported_combinations_do_not_open() {
    let mut adts = settings(AudioEncoderCodec::Aac(AacFormat::Adts));
    adts.channels = 7;
    assert!(AudioEncoderSession::open(adts).is_err());
    let mut merged = settings(AudioEncoderCodec::Opus(opus(7_500)));
    merged.channels = 6;
    assert!(AudioEncoderSession::open(merged).is_err());
    let mut mp3 = settings(AudioEncoderCodec::Mp3);
    mp3.sample_rate = 96_000;
    assert!(AudioEncoderSession::open(mp3).is_err());
  }
}
