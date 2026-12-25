//! What a VideoDecoder does on its worker thread (see `codec_core`).

use crate::codec::Sink;
use crate::ffi::AVCodecID;
use crate::webcodecs::VideoFrame;
use crate::webcodecs::codec_core::{CodecWork, not_opened, unsupported};
use crate::webcodecs::codec_queue::Output;
use crate::webcodecs::external_memory::Reporting;

use super::config::DecoderPlan;
use super::session::{DecoderSession, SharedChunk};

#[derive(Default)]
pub(super) struct DecoderWork {
  session: Option<DecoderSession>,
}

impl CodecWork for DecoderWork {
  const NAME: &'static str = "VideoDecoder";
  type Config = DecoderPlan;
  type Input = SharedChunk;

  /// Measured with 8 bits, from 64x64 to 4K. Without a size in the config it is taken as 720p.
  fn memory(plan: &DecoderPlan) -> u64 {
    let bytes_per_pixel = match plan.codec {
      AVCodecID::Av1 => 24,
      _ => 12,
    };
    let (width, height) = plan.coded_size.unwrap_or((1280, 720));
    (1 << 20) + bytes_per_pixel * u64::from(width) * u64::from(height)
  }

  /// Like Chrome, the old decoder gives out every frame it still holds before the new config
  /// takes effect.
  fn configure(
    &mut self,
    plan: Result<DecoderPlan, String>,
    outputs: &mut dyn Sink<Output>,
  ) -> Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let session = DecoderSession::open(plan.map_err(unsupported)?)
      .map_err(|error| not_opened(error, |error| format!("Failed to open decoder: {error}")))?;
    self.session = Some(session);
    Ok(())
  }

  fn process(&mut self, chunk: SharedChunk, outputs: &mut dyn Sink<Output>) -> Result<(), String> {
    let Some(session) = &mut self.session else {
      return Err("EncodingError: No decoder".into());
    };
    let result = session.decode(&chunk, &mut |frame| outputs.push(output(frame)));
    result.map_err(|message| format!("EncodingError: {message}"))
  }

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let result = session.drain(&mut |frame| outputs.push(output(frame)));
    result.map_err(|message| format!("EncodingError: {message}"))
  }
}

fn output(frame: VideoFrame) -> Output {
  let bytes = frame.frame_arc().map(|frame| frame.byte_size());
  Output::new(bytes.unwrap_or(0), Reporting(frame))
}
