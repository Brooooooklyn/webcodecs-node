//! The worker thread of a VideoEncoder: runs the queued control messages in order.
//!
//! The encoder itself lives here and not in the shared state, so the JS thread never waits for
//! FFmpeg. close() and reset() can run during any FFmpeg call, so every result is published
//! through `current()`, which refuses once they did.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crossbeam::channel::{self, Receiver, Sender};
use napi::bindgen_prelude::{Error, Result, Status};
use parking_lot::RwLock;

use crate::codec::encoder::{EncodedPacket, EncoderSession, FrameParams};
use crate::codec::{CodecResult, Frame};
use crate::ffi::AVPixelFormat;
use crate::webcodecs::VideoColorSpaceInit;
use crate::webcodecs::codec_epoch::CancelToken;

use super::config::ResolvedConfig;
use super::output::{Orientation, Output, OutputStream, color_tags};
use super::state::VideoEncoderInner;
use super::types::{CodecState, VideoEncoderEncodeOptions};

pub(super) enum WorkerCommand {
  /// configure(): the resolved config, or why it is not supported
  Configure(Box<std::result::Result<ResolvedConfig, String>>),
  Encode(Box<EncodeRequest>),
  /// Flush the encoder and send result back via response channel
  Flush(Sender<Result<()>>),
  /// Wakes a cancelled worker, which then drops its encoder
  Release,
}

/// What encode() reads from a VideoFrame before JS can change or close it.
pub(super) struct EncodeRequest {
  /// The samples, shared with the VideoFrame. Consuming the frame belongs to the queue, so a
  /// frame without readable samples fails there.
  pub frame: Result<Arc<RwLock<Frame>>>,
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

pub(super) struct Worker {
  inner: Arc<Mutex<VideoEncoderInner>>,
  cancel: CancelToken,
  encoder: Option<Encoder>,
}

fn aborted() -> Error {
  Error::new(
    Status::GenericFailure,
    "AbortError: The operation was aborted",
  )
}

impl Worker {
  /// Starts a worker for the generation of `cancel`. It ends when the sender is dropped.
  pub fn spawn(
    inner: &Arc<Mutex<VideoEncoderInner>>,
    cancel: CancelToken,
  ) -> (Sender<WorkerCommand>, JoinHandle<()>) {
    let (sender, receiver) = channel::unbounded();
    let worker = Self {
      inner: inner.clone(),
      cancel,
      encoder: None,
    };
    (sender, std::thread::spawn(move || worker.run(receiver)))
  }

  fn run(mut self, receiver: Receiver<WorkerCommand>) {
    while let Ok(command) = receiver.recv() {
      if self.cancel.is_cancelled() {
        // close()/reset(): drop the encoder and the rest of the queue, but answer a flush.
        self.encoder = None;
        if let WorkerCommand::Flush(response) = command {
          let _ = response.send(Err(aborted()));
        }
        continue;
      }
      match command {
        WorkerCommand::Configure(config) => self.configure(*config),
        WorkerCommand::Encode(request) => self.encode(*request),
        WorkerCommand::Flush(response) => {
          let result = self.flush();
          if let Err(flush) = self.cancel.defer_flush(response, result) {
            flush.send();
          }
        }
        WorkerCommand::Release => {}
      }
    }
  }

  /// The codec state, unless close()/reset() moved it past this worker.
  fn current(&self) -> Option<MutexGuard<'_, VideoEncoderInner>> {
    let guard = self.inner.lock().ok()?;
    (!self.cancel.is_cancelled()).then_some(guard)
  }

  fn is_configured(&self) -> bool {
    self
      .current()
      .is_some_and(|inner| inner.state == CodecState::Configured)
  }

  /// An error closes the codec. Its encoder, buffered frames and hardware slot go first: close()
  /// rejects once JS sees the error, so nothing else would free them before garbage collection.
  fn fail(&mut self, message: &str) {
    self.encoder = None;
    if let Some(mut inner) = self.current() {
      inner.close_with_error(message);
    }
  }

  fn configure(&mut self, config: std::result::Result<ResolvedConfig, String>) {
    if !self.is_configured() {
      return;
    }
    let Some(encoder) = &mut self.encoder else {
      match config {
        Ok(ResolvedConfig { plan, format }) => {
          self.encoder = Some(Encoder {
            session: EncoderSession::new(plan),
            output: OutputStream::new(format),
          });
        }
        Err(message) => self.fail(&format!("NotSupportedError: {message}")),
      }
      return;
    };

    let mut outputs = Vec::new();
    let result = encoder.reconfigure(config, &mut outputs);
    if let Some(mut inner) = self.current() {
      inner.deliver(outputs);
    }
    if let Err(message) = result {
      self.fail(&message);
    }
  }

  fn encode(&mut self, request: EncodeRequest) {
    if !self.is_configured() {
      // The codec was closed by an error. Every encode still queued is discarded the same way,
      // so dequeue them all now: one dequeue event, as Chrome fires when it resets the queue.
      if let Some(mut inner) = self.current() {
        inner.dequeue_all();
      }
      return;
    }
    let mut outputs = Vec::new();
    let result = match &mut self.encoder {
      Some(encoder) => encoder.encode(request, &mut outputs),
      None => Err("OperationError: no encoder".into()),
    };
    if let Some(mut inner) = self.current() {
      if result.is_ok() {
        inner.dequeue_one();
      }
      inner.deliver(outputs);
    }
    if let Err(message) = result {
      self.fail(&message);
    }
  }

  fn flush(&mut self) -> Result<()> {
    {
      let inner = self.current().ok_or_else(aborted)?;
      // W3C spec: a flush pending when an error closed the encoder rejects with that error.
      if let Some(name) = inner.failure_name {
        return Err(Error::new(
          Status::GenericFailure,
          format!("{}: Encode error occurred", name.as_str()),
        ));
      }
      // flush() checked the state when it was called.
      if inner.state != CodecState::Configured {
        return Ok(());
      }
    }
    let mut outputs = Vec::new();
    let result = match &mut self.encoder {
      Some(encoder) => encoder.flush(&mut outputs),
      None => Ok(()),
    };
    // Always queued: the flush delivers them right before it settles.
    self
      .current()
      .ok_or_else(aborted)?
      .pending_chunks
      .extend(outputs);
    result.map_err(|message| {
      self.fail(&message);
      Error::new(Status::GenericFailure, message)
    })
  }
}

/// Every error message starts with the name of its DOMException.
impl Encoder {
  /// Chunks of the frames so far keep the old output format, and come out first when the new
  /// config is not supported.
  fn reconfigure(
    &mut self,
    config: std::result::Result<ResolvedConfig, String>,
    outputs: &mut Vec<Output>,
  ) -> std::result::Result<(), String> {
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
        Err(format!("NotSupportedError: {message}"))
      }
    }
  }

  fn encode(
    &mut self,
    request: EncodeRequest,
    outputs: &mut Vec<Output>,
  ) -> std::result::Result<(), String> {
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

  fn flush(&mut self, outputs: &mut Vec<Output>) -> std::result::Result<(), String> {
    self.run(outputs, EncoderSession::flush)
  }

  /// Run one session call and convert its packets, also when it fails.
  fn run<F>(&mut self, outputs: &mut Vec<Output>, call: F) -> std::result::Result<(), String>
  where
    F: FnOnce(
      &mut EncoderSession,
      &mut Vec<EncodedPacket>,
    ) -> std::result::Result<(), crate::codec::encoder::SessionError>,
  {
    let mut packets = Vec::new();
    let result = call(&mut self.session, &mut packets);
    let converted = packets
      .into_iter()
      .map(|packet| self.output.convert(packet));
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
