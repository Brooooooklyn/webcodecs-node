//! What a VideoEncoder does on its worker thread (see `codec_core`).

use std::sync::Arc;

use napi::bindgen_prelude::FnArgs;

use crate::codec::encoder::{EncodedPacket, EncoderSession, FrameParams, VideoCodec};
use crate::codec::{CodecResult, Frame, Sink};
use crate::ffi::AVPixelFormat;
use crate::webcodecs::codec_core::{CodecWork, unsupported};
use crate::webcodecs::codec_queue::Output;
use crate::webcodecs::external_memory::Reporting;
use crate::webcodecs::video_frame::VideoColorSpace;

use super::config::ResolvedConfig;
use super::hardware;
use super::output::{Orientation, OutputStream, color_tags};
use super::types::VideoEncoderEncodeOptions;

/// What encode() reads from a VideoFrame before JS can change or close it.
pub(super) struct EncodeRequest {
  /// The samples, shared with the VideoFrame. Consuming the frame belongs to the queue, so a
  /// frame without readable samples fails there.
  pub frame: napi::Result<Arc<Frame>>,
  /// RGBX or BGRX: the fourth byte of a pixel is not alpha
  pub is_padded_rgb: bool,
  /// Left, top, width and height of the picture inside the frame
  pub visible_rect: [u32; 4],
  pub timestamp: i64,
  pub duration: Option<i64>,
  pub options: VideoEncoderEncodeOptions,
  pub orientation: Orientation,
  pub color_space: VideoColorSpace,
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
  type Config = ResolvedConfig;
  type Input = EncodeRequest;

  /// Measured with 8 bits, from 64x64 to 4K
  fn memory(ResolvedConfig { plan, .. }: &ResolvedConfig) -> u64 {
    let settings = &plan.settings;
    let (megabytes, bytes_per_pixel) = match settings.codec {
      VideoCodec::H264 => (2, 30),
      VideoCodec::Hevc => (18, 62),
      VideoCodec::Vp8 => (1, 41),
      VideoCodec::Vp9 => (10, 95),
      VideoCodec::Av1 => (3, 36),
    };
    // Alpha has an encoder of its own.
    let encoders = if settings.alpha { 2 } else { 1 };
    let pixels = u64::from(settings.width) * u64::from(settings.height);
    encoders * ((megabytes << 20) + bytes_per_pixel * pixels)
  }

  /// The hardware encoder from before may have the last slot. Without one the stream would stay in
  /// software, unless it prefers hardware.
  fn is_exclusive(ResolvedConfig { plan, .. }: &ResolvedConfig) -> bool {
    plan.hardware.is_some() && !plan.prefers_hardware && !hardware::is_slot_free()
  }

  fn configure(
    &mut self,
    config: Result<ResolvedConfig, String>,
    outputs: &mut dyn Sink<Output>,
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
    outputs: &mut dyn Sink<Output>,
  ) -> Result<(), String> {
    match &mut self.encoder {
      Some(encoder) => encoder.encode(request, outputs),
      None => Err("OperationError: no encoder".into()),
    }
  }

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> Result<(), String> {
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
    outputs: &mut dyn Sink<Output>,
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
    outputs: &mut dyn Sink<Output>,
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
      let padded = match frame.format() {
        AVPixelFormat::Rgba => AVPixelFormat::Rgb0,
        AVPixelFormat::Bgra => AVPixelFormat::Bgr0,
        other => other,
      };
      frame
        .relabel(padded)
        .map_err(|error| format!("OperationError: Failed to access frame: {error}"))?;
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

  fn flush(&mut self, outputs: &mut dyn Sink<Output>) -> Result<(), String> {
    self.run(outputs, EncoderSession::flush)
  }

  /// Run one session call and convert its packets.
  fn run<F>(&mut self, outputs: &mut dyn Sink<Output>, call: F) -> Result<(), String>
  where
    F: FnOnce(
      &mut EncoderSession,
      &mut dyn Sink<EncodedPacket>,
    ) -> Result<(), crate::codec::encoder::SessionError>,
  {
    let stream = &mut self.output;
    let result = call(&mut self.session, &mut |packet: EncodedPacket| {
      let bytes = packet.packet.as_slice().len();
      let (chunk, metadata) = stream.convert(packet);
      let output = FnArgs::from((Reporting(chunk), metadata));
      outputs.push(Output::new(bytes, output));
    });
    result.map_err(|error| {
      format!(
        "OperationError: {} {error}",
        self.output.format.codec_string
      )
    })
  }
}

/// A reference to the visible part of a frame.
fn visible_part(frame: &Frame, rect: [u32; 4]) -> CodecResult<Frame> {
  let mut frame = frame.shallow_clone()?;
  let [x, y, width, height] = rect;
  if [0, 0, frame.width(), frame.height()] != rect {
    frame.crop(x, y, width, height)?;
  }
  Ok(frame)
}
