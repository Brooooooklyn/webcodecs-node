//! What the JS thread and the worker of a VideoEncoder share.

use std::sync::{Arc, RwLock, Weak};

use crossbeam::channel::Sender;
use napi::bindgen_prelude::*;

use crate::webcodecs::codec_epoch::{CodecEpoch, ErrorOrigin, GatedOutput, buffered_output};
use crate::webcodecs::error::DOMExceptionName;
use crate::webcodecs::event_target::CodecEventState;
use crate::webcodecs::flush_tracker::FlushTracker;
use crate::webcodecs::output_delivery::OutputDelivery;

use super::output::{Orientation, Output};
use super::types::CodecState;
use super::worker::WorkerCommand;

pub(super) struct VideoEncoderInner {
  pub state: CodecState,
  /// Number of pending encode operations (for encodeQueueSize)
  pub encode_queue_size: u32,
  /// Carries outputs and errors to JS, in order
  pub output_callback: GatedOutput,
  /// The codec's event state: report_error orders the error callback before
  /// the dequeue events that come due meanwhile.
  pub event_state: Arc<RwLock<CodecEventState>>,
  /// Retains the native failure category for pending and later flush rejections.
  pub failure_name: Option<DOMExceptionName>,
  /// Pending flush operations, tracked independently for overlapping calls.
  pub flushes: FlushTracker,
  /// Outputs sent through the threadsafe output callback, awaited by flush().
  pub output_delivery: Arc<OutputDelivery>,
  /// Outputs of a pending flush, which delivers them right before it settles.
  pub pending_chunks: Vec<Output>,
  /// Orientation of the first frame encoded after configure(). Encoding a frame with a
  /// different one throws a non-fatal DataError.
  pub session_orientation: Option<Orientation>,
  /// Shared with the codec, its workers and its gated callbacks
  pub epoch: CodecEpoch,
  /// Generation this state serves. Outputs and errors are tagged with it;
  /// dequeue events are not (see `CodecEventState::clear_queue`). reset()
  /// moves it to the new generation once it holds the lock.
  pub generation: u32,
  /// The queue of the current worker
  pub worker: Weak<Sender<WorkerCommand>>,
}

impl VideoEncoderInner {
  /// close()/reset() moved the codec past the generation this state serves.
  /// A worker still finishing old work leaves the codec to them.
  fn is_stale(&self) -> bool {
    !self.epoch.is_current(self.generation)
  }

  /// Worker: one queued encode finished; fire its dequeue event.
  pub fn dequeue_one(&mut self) {
    if self.is_stale() {
      return;
    }
    let old_size = self.encode_queue_size;
    self.encode_queue_size = old_size.saturating_sub(1);
    if old_size > 0 {
      CodecEventState::fire(&self.event_state);
    }
  }

  /// Worker: every queued encode is dropped at once; one dequeue event covers
  /// them all.
  pub fn dequeue_all(&mut self) {
    if self.is_stale() {
      return;
    }
    CodecEventState::dequeue_all(&self.event_state, &mut self.encode_queue_size);
  }

  /// JS thread: close the encoder. `failure` is the error that closed it: pending
  /// flushes reject with it, or with AbortError when close() ran.
  pub fn close_codec(&mut self, env: &Env, failure: Option<DOMExceptionName>) {
    match failure {
      Some(name) => self.flushes.fail_all(name),
      None => self.flushes.abort_all(),
    }
    if let Some(worker) = self.worker.upgrade() {
      let _ = worker.send(WorkerCommand::Release);
    }
    self.pending_chunks.clear();
    self.session_orientation = None;
    self.state = CodecState::Closed;
    self.failure_name = failure;
    let cleared_queue = self.encode_queue_size as usize;
    self.encode_queue_size = 0;
    CodecEventState::clear_queue(&self.event_state, env, cleared_queue);
  }

  /// Worker: hand over encoded chunks. While a flush is pending they join its batch.
  pub fn deliver(&mut self, outputs: Vec<Output>) {
    if self.flushes.should_buffer_outputs() {
      self.pending_chunks.extend(outputs);
    } else if !self.is_stale() {
      for (chunk, metadata) in outputs {
        self.epoch.send_output(
          &self.output_callback,
          self.generation,
          buffered_output(FnArgs::from((chunk, metadata))),
          &self.output_delivery,
        );
      }
    }
  }

  /// Report an error configure() found on the JS thread, and close the encoder.
  pub fn report_configure_error(&mut self, message: &str) {
    self.report_error(message, ErrorOrigin::of_configure_error(message));
  }

  /// Worker: an error closes the encoder and drops every queued encode. As in
  /// Chrome, encodeQueueSize is already 0 when the error callback runs, and one
  /// dequeue event follows for all the dropped encodes.
  pub fn close_with_error(&mut self, message: &str) {
    self.report_error(message, ErrorOrigin::Work);
    self.dequeue_all();
  }

  /// `origin` decides whether reset() drops the error.
  fn report_error(&mut self, message: &str, origin: ErrorOrigin) {
    // A worker cancelled by close()/reset() leaves the codec to them.
    if self.is_stale() {
      return;
    }

    // Log the error at warn level for debugging (visible even if JS callback fails)
    tracing::warn!(target: "webcodecs", codec = "VideoEncoder", error = message, "Codec error reported");

    // A flush issued before the error callback runs fails with this same error.
    self.failure_name = Some(DOMExceptionName::from_error_message(message));
    self.state = CodecState::Closed;

    for (chunk, metadata) in std::mem::take(&mut self.pending_chunks) {
      self.epoch.send_flush_output(
        &self.output_callback,
        self.generation,
        buffered_output(FnArgs::from((chunk, metadata))),
        &self.output_delivery,
      );
    }
    self.epoch.send_error(
      &self.output_callback,
      &self.event_state,
      self.generation,
      origin,
      Error::new(Status::GenericFailure, message),
    );
  }
}
