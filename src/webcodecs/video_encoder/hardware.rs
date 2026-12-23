//! Ties the encoder session to the process-wide limits on hardware encoders.

use std::sync::Arc;

use crate::codec::encoder::{
  EncoderCandidate, HardwareGate, HardwarePermit, HardwarePlan, VideoEncoderSettings,
};
use crate::ffi::AVHWDeviceType;
use crate::webcodecs::HardwareAcceleration;
use crate::webcodecs::codec_pressure;
use crate::webcodecs::hw_fallback::{
  is_hw_encoding_disabled, record_hw_encoding_failure, record_hw_encoding_success,
};

/// The hardware encoder to try before the software one, if there is any.
pub(super) fn plan(
  settings: &VideoEncoderSettings,
  preference: HardwareAcceleration,
) -> Option<HardwarePlan> {
  let preferred = match preference {
    HardwareAcceleration::PreferHardware => true,
    HardwareAcceleration::NoPreference => false,
    HardwareAcceleration::PreferSoftware => return None,
  };
  Some(HardwarePlan {
    encoder: EncoderCandidate::hardware(settings, platform_device())?,
    gate: Arc::new(ProcessGate { preferred }),
    replay: !preferred,
  })
}

/// The hardware device type of the platform.
fn platform_device() -> AVHWDeviceType {
  if cfg!(target_os = "macos") {
    AVHWDeviceType::Videotoolbox
  } else if cfg!(target_os = "linux") {
    AVHWDeviceType::Vaapi
  } else if cfg!(target_os = "windows") {
    AVHWDeviceType::D3d11va
  } else {
    AVHWDeviceType::Cuda
  }
}

struct ProcessGate {
  /// The configuration says "prefer-hardware".
  preferred: bool,
}

impl HardwareGate for ProcessGate {
  fn admit(&self) -> Option<HardwarePermit> {
    if !self.preferred && is_hw_encoding_disabled() {
      return None;
    }
    if codec_pressure::gauge().try_acquire_hw_encoder() {
      return Some(Box::new(HardwareSlot));
    }
    if self.preferred {
      tracing::warn!(
        target: "webcodecs",
        "Hardware encoder slots exhausted, attempting hardware anyway (prefer-hardware)"
      );
      return Some(Box::new(()));
    }
    tracing::info!(
      target: "webcodecs",
      "Hardware encoder slots exhausted, using software encoder"
    );
    None
  }

  fn succeeded(&self) {
    record_hw_encoding_success();
  }

  fn failed(&self) {
    record_hw_encoding_failure();
  }
}

/// One slot of the pressure gauge.
struct HardwareSlot;

impl Drop for HardwareSlot {
  fn drop(&mut self) {
    codec_pressure::gauge().release_hw_encoder();
  }
}
