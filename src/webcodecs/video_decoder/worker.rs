//! What a VideoDecoder does on its worker thread (see `codec_core`).

use crate::webcodecs::codec_core::{CodecWork, unsupported};
use crate::webcodecs::codec_epoch::{BufferedOutput, buffered_output};

use super::config::DecoderPlan;
use super::session::{DecoderSession, SharedChunk};

#[derive(Default)]
pub(super) struct DecoderWork {
  session: Option<DecoderSession>,
}

impl CodecWork for DecoderWork {
  const NAME: &'static str = "VideoDecoder";
  const FAILURE: &'static str = "Decode error occurred";
  type Config = DecoderPlan;
  type Input = SharedChunk;

  /// Like Chrome, the old decoder gives out every frame it still holds before the new config
  /// takes effect.
  fn configure(
    &mut self,
    plan: Result<DecoderPlan, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    self.flush(outputs)?;
    self.session = None;
    let session = DecoderSession::open(plan.map_err(unsupported)?)
      .map_err(|error| unsupported(format!("Failed to open decoder: {error}")))?;
    self.session = Some(session);
    Ok(())
  }

  fn process(
    &mut self,
    chunk: SharedChunk,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    let Some(session) = &mut self.session else {
      return Err("EncodingError: No decoder".into());
    };
    let mut frames = Vec::new();
    let result = session.decode(&chunk, &mut frames);
    outputs.extend(frames.into_iter().map(buffered_output));
    result.map_err(|message| format!("EncodingError: {message}"))
  }

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> Result<(), String> {
    let Some(session) = &mut self.session else {
      return Ok(());
    };
    let mut frames = Vec::new();
    let result = session.drain(&mut frames);
    outputs.extend(frames.into_iter().map(buffered_output));
    result.map_err(|message| format!("EncodingError: {message}"))
  }
}
