//! The worker thread of a VideoDecoder: runs the queued control messages in order.
//!
//! The decoder itself lives here, not in the shared state, so the JS thread never waits for
//! FFmpeg. close() and reset() can run during any FFmpeg call, so every result is published
//! through `current()`, which refuses once they did.

use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::thread::JoinHandle;

use crossbeam::channel::{self, Receiver, Sender};
use napi::bindgen_prelude::{Error, Result, Status};

use crate::webcodecs::CodecState;
use crate::webcodecs::codec_epoch::CancelToken;
use crate::webcodecs::event_target::CodecEventState;

use super::VideoDecoderInner;
use super::config::DecoderPlan;
use super::session::{DecoderSession, SharedChunk};

pub(super) enum WorkerCommand {
  /// configure(): the resolved config, or why it is not supported
  Configure(Box<std::result::Result<DecoderPlan, String>>),
  /// Decode a video chunk
  Decode(SharedChunk),
  /// Flush the decoder and send result back via response channel
  Flush(Sender<Result<()>>),
  /// Wakes a cancelled worker, which then drops its decoder
  Release,
}

pub(super) struct Worker {
  inner: Arc<Mutex<VideoDecoderInner>>,
  event_state: Arc<RwLock<CodecEventState>>,
  cancel: CancelToken,
  session: Option<DecoderSession>,
}

fn aborted() -> Error {
  Error::new(
    Status::GenericFailure,
    "AbortError: The operation was aborted",
  )
}

impl Worker {
  /// Starts a worker for the generation of `cancel`. It ends when the sender is dropped.
  pub(super) fn spawn(
    inner: &Arc<Mutex<VideoDecoderInner>>,
    event_state: &Arc<RwLock<CodecEventState>>,
    cancel: CancelToken,
  ) -> (Sender<WorkerCommand>, JoinHandle<()>) {
    let (sender, receiver) = channel::unbounded();
    let worker = Self {
      inner: inner.clone(),
      event_state: event_state.clone(),
      cancel,
      session: None,
    };
    (sender, std::thread::spawn(move || worker.run(receiver)))
  }

  fn run(mut self, receiver: Receiver<WorkerCommand>) {
    while let Ok(command) = receiver.recv() {
      if self.cancel.is_cancelled() {
        // close()/reset(): drop the decoder and the rest of the queue, but answer a flush.
        self.session = None;
        if let WorkerCommand::Flush(response) = command {
          let _ = response.send(Err(aborted()));
        }
        continue;
      }
      match command {
        WorkerCommand::Configure(plan) => self.configure(*plan),
        WorkerCommand::Decode(chunk) => self.decode(&chunk),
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
  fn current(&self) -> Option<MutexGuard<'_, VideoDecoderInner>> {
    let guard = self.inner.lock().ok()?;
    (!self.cancel.is_cancelled()).then_some(guard)
  }

  fn is_configured(&self) -> bool {
    self
      .current()
      .is_some_and(|inner| inner.state == CodecState::Configured)
  }

  /// An error closes the codec, and nothing can be decoded any more.
  fn fail(&mut self, message: &str) {
    self.session = None;
    if let Some(mut inner) = self.current() {
      inner.close_with_error(&self.event_state, message);
    }
  }

  /// Like Chrome, the old decoder gives out every frame it still holds before the new config
  /// takes effect, also when that config is not supported.
  fn configure(&mut self, plan: std::result::Result<DecoderPlan, String>) {
    if !self.is_configured() {
      return;
    }
    if let Some(mut session) = self.session.take() {
      let mut frames = Vec::new();
      let drained = session.drain(&mut frames);
      drop(session);
      let Some(mut inner) = self.current() else {
        return;
      };
      inner.deliver(frames);
      drop(inner);
      if let Err(message) = drained {
        self.fail(&format!("EncodingError: {message}"));
        return;
      }
    }
    let opened = plan.and_then(|plan| {
      DecoderSession::open(plan).map_err(|error| format!("Failed to open decoder: {error}"))
    });
    match opened {
      Ok(session) => self.session = Some(session),
      Err(message) => self.fail(&format!("NotSupportedError: {message}")),
    }
  }

  fn decode(&mut self, chunk: &SharedChunk) {
    if !self.is_configured() {
      // The codec was closed by an error. Every decode still queued is discarded the same way,
      // so dequeue them all now: one dequeue event, as Chrome fires when it resets the queue.
      if let Some(mut inner) = self.current() {
        inner.dequeue_all(&self.event_state);
      }
      return;
    }
    let mut frames = Vec::new();
    let decoded = match self.session.as_mut() {
      Some(session) => session.decode(chunk, &mut frames),
      None => Err("No decoder".into()),
    };
    let Some(mut inner) = self.current() else {
      return;
    };
    if decoded.is_ok() {
      inner.dequeue_one(&self.event_state);
    }
    inner.deliver(frames);
    drop(inner);
    if let Err(message) = decoded {
      self.fail(&format!("EncodingError: {message}"));
    }
  }

  fn flush(&mut self) -> Result<()> {
    {
      let inner = self.current().ok_or_else(aborted)?;
      // W3C spec: a flush pending when an error closed the decoder rejects with that error.
      if let Some(name) = inner.failure_name {
        return Err(Error::new(
          Status::GenericFailure,
          format!("{}: Decode error occurred", name.as_str()),
        ));
      }
      // flush() checked the state when it was called.
      if inner.state != CodecState::Configured {
        return Ok(());
      }
    }
    let mut frames = Vec::new();
    let drained = match self.session.as_mut() {
      Some(session) => session.drain(&mut frames),
      None => Ok(()),
    };
    // Always queued: the flush delivers them right before it settles.
    self
      .current()
      .ok_or_else(aborted)?
      .pending_frames
      .extend(frames);
    drained.map_err(|message| {
      let message = format!("EncodingError: {message}");
      self.fail(&message);
      Error::new(Status::GenericFailure, message)
    })
  }
}
