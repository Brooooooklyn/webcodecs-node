//! What a VideoEncoder does on its worker thread (see `codec_core`).

use std::sync::Arc;

use napi::bindgen_prelude::FnArgs;
use parking_lot::RwLock;

use crate::codec::encoder::{EncodedPacket, EncoderSession, FrameParams};
use crate::codec::{CodecResult, Frame, Sink};
use crate::ffi::AVPixelFormat;
use crate::webcodecs::VideoColorSpaceInit;
use crate::webcodecs::codec_core::{CodecWork, unsupported};
use crate::webcodecs::codec_epoch::{BufferedOutput, buffered_output};

use super::config::ResolvedConfig;
use super::output::{Orientation, OutputStream, color_tags};
use super::types::VideoEncoderEncodeOptions;

/// What encode() reads from a VideoFrame before JS can change or close it.
pub(super) struct EncodeRequest {
  /// The samples, shared with the VideoFrame. Consuming the frame belongs to the queue, so a
  /// frame without readable samples fails there.
  pub frame: napi::Result<Arc<RwLock<Frame>>>,
  /// RGBX or BGRX: the fourth byte of a pixel is not alpha
  pub is_padded_rgb: bool,
  /// Left, top, width and height of the picture inside the frame
  pub visible_rect: [u32; 4],
  pub timestamp: i64,
  pub duration: Option<i64>,
  pub options: VideoEncoderEncodeOptions,
  pub orientation: Orientation,
  pub color_space: VideoColorSpaceInit,
}

/// The encoder of a configured codec.
struct Encoder {
  session: EncoderSession,
  output: OutputStream,
}

#[derive(Default)]
pub(super) struct EncoderWork {
  encoder: Option<Encoder>,
}

impl CodecWork for EncoderWork {
  const NAME: &'static str = "VideoEncoder";
  const FAILURE: &'static str = "Encode error occurred";
  type Config = ResolvedConfig;
  type Input = EncodeRequest;

  fn configure(
    &mut self,
    config: Result<ResolvedConfig, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    if let Some(encoder) = &mut self.encoder {
      return encoder.reconfigure(config, outputs);
    }
    let ResolvedConfig { plan, format } = config.map_err(unsupported)?;
    self.encoder = Some(Encoder {
      session: EncoderSession::new(plan),
      output: OutputStream::new(format),
    });
    Ok(())
  }

  fn process(
    &mut self,
    request: EncodeRequest,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    match &mut self.encoder {
      Some(encoder) => encoder.encode(request, outputs),
      None => Err("OperationError: no encoder".into()),
    }
  }

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> Result<(), String> {
    match &mut self.encoder {
      Some(encoder) => encoder.flush(outputs),
      None => Ok(()),
    }
  }
}

/// Every error message starts with the name of its DOMException.
impl Encoder {
  /// Chunks of the frames so far keep the old output format, and come out first when the new
  /// config is not supported.
  fn reconfigure(
    &mut self,
    config: Result<ResolvedConfig, String>,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    match config {
      Ok(ResolvedConfig { plan, format }) if format == self.output.format => self
        .run(outputs, |session, packets| {
          session.reconfigure(plan, packets)
        }),
      Ok(ResolvedConfig { plan, format }) => {
        self.run(outputs, EncoderSession::finish)?;
        self.output.format = format;
        self.run(outputs, |session, packets| {
          session.reconfigure(plan, packets)
        })
      }
      Err(message) => {
        self.run(outputs, EncoderSession::finish)?;
        Err(unsupported(message))
      }
    }
  }

  fn encode(
    &mut self,
    request: EncodeRequest,
    outputs: &mut Vec<BufferedOutput>,
  ) -> Result<(), String> {
    let frame = request.frame.map_err(|error| {
      if error.reason.starts_with("NotSupportedError:") {
        "OperationError: encoder cannot read the opaque float image".to_owned()
      } else {
        format!("OperationError: Failed to access frame: {error}")
      }
    })?;
    let mut frame = visible_part(&frame, request.visible_rect)
      .map_err(|error| format!("OperationError: Failed to access frame: {error}"))?;
    if request.is_padded_rgb {
      match frame.format() {
        AVPixelFormat::Rgba => frame.set_format(AVPixelFormat::Rgb0),
        AVPixelFormat::Bgra => frame.set_format(AVPixelFormat::Bgr0),
        _ => {}
      }
    }

    if request.orientation != self.output.orientation {
      // It is a property of the stream, which has to start over.
      self.run(outputs, EncoderSession::finish)?;
      self.output.orientation = request.orientation;
    }
    let params = FrameParams {
      timestamp: request.timestamp,
      duration: request.duration,
      key_frame: request.options.key_frame.unwrap_or(false),
      quantizer: request.options.quantizer(self.output.format.codec),
      color: color_tags(&request.color_space, &frame),
    };
    self.run(outputs, |session, packets| {
      session.encode(&frame, params, packets)
    })
  }

  fn flush(&mut self, outputs: &mut Vec<BufferedOutput>) -> Result<(), String> {
    self.run(outputs, EncoderSession::flush)
  }

  /// Run one session call and convert its packets, also when it fails.
  fn run<F>(&mut self, outputs: &mut Vec<BufferedOutput>, call: F) -> Result<(), String>
  where
    F: FnOnce(
      &mut EncoderSession,
      &mut dyn Sink<EncodedPacket>,
    ) -> Result<(), crate::codec::encoder::SessionError>,
  {
    let mut packets = Vec::new();
    let result = call(&mut self.session, &mut packets);
    let converted = packets
      .into_iter()
      .map(|packet| buffered_output(FnArgs::from(self.output.convert(packet))));
    outputs.extend(converted);
    result.map_err(|error| {
      format!(
        "OperationError: {} {error}",
        self.output.format.codec_string
      )
    })
  }
}

/// A reference to the visible part of a frame.
fn visible_part(frame: &RwLock<Frame>, rect: [u32; 4]) -> CodecResult<Frame> {
  let mut frame = frame.read().shallow_clone()?;
  let [x, y, width, height] = rect;
  if [0, 0, frame.width(), frame.height()] != rect {
    frame.crop(x, y, width, height)?;
  }
  Ok(frame)
}
