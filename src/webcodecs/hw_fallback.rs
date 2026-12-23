//! What this process has learned about its hardware encoders
//!
//! As in Chromium, a hardware encoder that fails GLOBAL_FAILURE_THRESHOLD (3) times in a row is
//! left alone for FORGIVENESS_INTERVAL (60s), and a success resets the count. A failure is an
//! encoder that opened and then gave an error, or nothing at all, instead of its first packet; one
//! that refuses a configuration has not failed. Every encoder has its own count, so that the
//! failures of one say nothing about the next one on the list.
//!
//! Decoders are not tracked: `no-preference` decodes in software, and a hardware decoder asked for
//! with `prefer-hardware` is replaced when it does not work (see `video_decoder/session.rs`).
//!
//! The state can be reset via `reset_hardware_fallback_state()` for testing
//! or error recovery scenarios.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use napi_derive::napi;

use crate::codec::hwdevice::forget_missing_devices;

const GLOBAL_FAILURE_THRESHOLD: u32 = 3;
const FORGIVENESS_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareState {
  Usable,
  /// Failed too often lately.
  Off,
  /// This machine does not have it.
  Missing,
}

/// The records of one FFmpeg encoder.
#[derive(Default)]
struct Record {
  encoder: &'static str,
  missing: bool,
  failures: u32,
  off_since: Option<Instant>,
}

#[derive(Default)]
struct Records(Vec<Record>);

static RECORDS: Mutex<Records> = Mutex::new(Records(Vec::new()));

fn records() -> MutexGuard<'static, Records> {
  RECORDS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Records {
  fn of(&mut self, encoder: &'static str) -> &mut Record {
    let position = self.0.iter().position(|record| record.encoder == encoder);
    let position = position.unwrap_or_else(|| {
      self.0.push(Record {
        encoder,
        ..Default::default()
      });
      self.0.len() - 1
    });
    &mut self.0[position]
  }
}

impl Record {
  fn state(&mut self, now: Instant) -> HardwareState {
    if self.missing {
      return HardwareState::Missing;
    }
    let Some(since) = self.off_since else {
      return HardwareState::Usable;
    };
    if now.duration_since(since) < FORGIVENESS_INTERVAL {
      return HardwareState::Off;
    }
    self.off_since = None;
    self.failures = 0;
    HardwareState::Usable
  }

  fn failed(&mut self, now: Instant) {
    self.failures = self.failures.saturating_add(1);
    // Failures while it is off do not start the interval again.
    if self.failures >= GLOBAL_FAILURE_THRESHOLD && self.off_since.is_none() {
      self.off_since = Some(now);
    }
  }

  fn succeeded(&mut self) {
    self.failures = 0;
  }
}

/// Reset all hardware fallback state.
///
/// This clears all failure counts, re-enables hardware acceleration, and
/// forgets which hardware was not there, so that it is looked for again.
/// Useful for:
/// - Test isolation (call in beforeEach)
/// - Error recovery after fixing hardware issues
/// - Manual reset by users
#[napi(catch_unwind)]
pub fn reset_hardware_fallback_state() {
  records().0.clear();
  forget_missing_devices();
}

/// Whether the FFmpeg encoder with this name is worth a try.
pub fn state(encoder: &'static str) -> HardwareState {
  records().of(encoder).state(Instant::now())
}

/// The encoder opened and then failed before its first packet.
pub fn record_failure(encoder: &'static str) {
  records().of(encoder).failed(Instant::now());
}

/// The encoder returned its first packet.
pub fn record_success(encoder: &'static str) {
  records().of(encoder).succeeded();
}

/// The machine has no such encoder.
pub fn record_missing(encoder: &'static str) {
  records().of(encoder).missing = true;
}

#[cfg(test)]
mod tests {
  use super::*;

  fn failed(times: u32, at: Instant) -> Record {
    let mut record = Record::default();
    for _ in 0..times {
      record.failed(at);
    }
    record
  }

  #[test]
  fn test_encoding_failure_threshold() {
    let now = Instant::now();
    let mut record = failed(GLOBAL_FAILURE_THRESHOLD - 1, now);
    assert_eq!(record.state(now), HardwareState::Usable);
    record.failed(now);
    assert_eq!(record.state(now), HardwareState::Off);
  }

  #[test]
  fn test_encoding_success_resets_count() {
    let now = Instant::now();
    let mut record = failed(2, now);
    record.succeeded();
    record.failed(now);
    record.failed(now);
    assert_eq!(record.state(now), HardwareState::Usable);
  }

  #[test]
  fn test_additional_failures_dont_restart_timer() {
    let start = Instant::now();
    let mut record = failed(GLOBAL_FAILURE_THRESHOLD, start);
    record.failed(start + FORGIVENESS_INTERVAL / 2);
    let almost = start + FORGIVENESS_INTERVAL - Duration::from_millis(1);
    assert_eq!(record.state(almost), HardwareState::Off);
    assert_eq!(
      record.state(start + FORGIVENESS_INTERVAL),
      HardwareState::Usable
    );
    // Forgiven means three new failures.
    record.failed(start + FORGIVENESS_INTERVAL);
    assert_eq!(
      record.state(start + FORGIVENESS_INTERVAL),
      HardwareState::Usable
    );
  }

  #[test]
  fn encoders_do_not_answer_for_each_other() {
    let now = Instant::now();
    let mut records = Records::default();
    for encoder in ["h264_nvenc", "h264_vaapi", "h264_qsv"] {
      records.of(encoder).failed(now);
    }
    // One session that went through all three is one failure each.
    assert_eq!(records.of("h264_nvenc").state(now), HardwareState::Usable);
    for _ in 0..2 {
      records.of("h264_nvenc").failed(now);
      records.of("h264_vaapi").succeeded();
    }
    assert_eq!(records.of("h264_nvenc").state(now), HardwareState::Off);
    assert_eq!(records.of("h264_vaapi").state(now), HardwareState::Usable);
  }

  #[test]
  fn test_reset_clears_state() {
    // Names no encoder has, because the other tests share this state.
    record_missing("test_missing");
    for _ in 0..GLOBAL_FAILURE_THRESHOLD {
      record_failure("test_failing");
    }
    assert_eq!(state("test_missing"), HardwareState::Missing);
    assert_eq!(state("test_failing"), HardwareState::Off);
    reset_hardware_fallback_state();
    assert_eq!(state("test_missing"), HardwareState::Usable);
    assert_eq!(state("test_failing"), HardwareState::Usable);
  }
}
