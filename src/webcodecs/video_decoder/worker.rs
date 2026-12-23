//! What a VideoDecoder does on its worker thread (see `codec_core`).

use crate::codec::Sink;
use crate::webcodecs::VideoFrame;
use crate::webcodecs::codec_core::{CodecWork, unsupported};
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
      .map_err(|error| unsupported(format!("Failed to open decoder: {error}")))?;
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
