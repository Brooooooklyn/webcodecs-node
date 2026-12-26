//! Ties the encoder session to the process-wide limits on hardware encoders.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::codec::encoder::{
  EncoderBackend, EncoderCandidate, HardwareGate, HardwarePermit, HardwarePlan,
  VideoEncoderSettings,
};
use crate::codec::{CodecError, HwDeviceContext};
use crate::ffi::AVHWDeviceType;
use crate::ffi::error::AVERROR_ENOSYS;
use crate::webcodecs::HardwareAcceleration;
use crate::webcodecs::hw_fallback::{self, HardwareState};

/// The hardware encoders of the platform, best first.
const ENCODERS: &[EncoderBackend] = if cfg!(target_os = "macos") {
  &[EncoderBackend::VideoToolbox]
} else if cfg!(target_os = "linux") {
  &[
    EncoderBackend::Nvenc,
    EncoderBackend::Vaapi,
    EncoderBackend::Qsv,
  ]
} else if cfg!(target_os = "windows") {
  &[
    EncoderBackend::Nvenc,
    EncoderBackend::Amf,
    EncoderBackend::Qsv,
    // Whatever the driver has registered, so also what the ones above are for.
    EncoderBackend::MediaFoundation,
  ]
} else {
  &[]
};

/// Only the encoder of macOS has been validated with this package. Everywhere else hardware is for
/// those who ask for it with "prefer-hardware": "no-preference" means software there.
const VALIDATED: bool = cfg!(target_os = "macos");

/// The devices of those encoders, in the same order.
pub(crate) fn devices() -> impl Iterator<Item = AVHWDeviceType> {
  ENCODERS.iter().filter_map(|encoder| encoder.device())
}

/// The hardware encoders to try before the software one, if there are any.
///
/// isConfigSupported() does not depend on them: what no hardware takes is encoded in software, also
/// for "prefer-hardware", which is a hint in the specification.
pub(super) fn plan(
  settings: &VideoEncoderSettings,
  preference: HardwareAcceleration,
) -> Option<HardwarePlan> {
  plan_with(settings, preference, ENCODERS, VALIDATED)
}

fn plan_with(
  settings: &VideoEncoderSettings,
  preference: HardwareAcceleration,
  encoders: &[EncoderBackend],
  validated: bool,
) -> Option<HardwarePlan> {
  let preferred = match preference {
    HardwareAcceleration::PreferHardware => true,
    HardwareAcceleration::NoPreference if validated => false,
    HardwareAcceleration::NoPreference | HardwareAcceleration::PreferSoftware => return None,
  };
  let encoders: Vec<_> = encoders
    .iter()
    .filter_map(|backend| EncoderCandidate::hardware(settings, *backend))
    .collect();
  if encoders.is_empty() {
    return None;
  }
  // Where the encoder is known to work, a failure of the hardware that was asked for is an error, as
  // in Chrome. Elsewhere the software encoder steps in.
  let replay = !(preferred && validated);
  Some(HardwarePlan {
    encoders,
    gate: Arc::new(ProcessGate { preferred, replay }),
    replay,
  })
}

struct ProcessGate {
  /// The configuration says "prefer-hardware".
  preferred: bool,
  /// There is something else to use when hardware fails.
  replay: bool,
}

impl HardwareGate for ProcessGate {
  fn admit(&self, encoder: &EncoderCandidate, continues: bool) -> Option<HardwarePermit> {
    let backend = encoder.backend;
    let present = backend.device().is_none_or(HwDeviceContext::is_present);
    let state = hw_fallback::state(encoder.name);
    let is_off = self.replay && state == HardwareState::Off;
    if !continues && (!present || state == HardwareState::Missing || is_off) {
      tracing::debug!(target: "webcodecs", ?state, present, "Not using {}", encoder.name);
      return None;
    }
    if let Some(slot) = HardwareSlot::acquire() {
      return Some(Box::new(slot));
    }
    if self.preferred || continues {
      let reason = if self.preferred {
        "prefer-hardware"
      } else {
        "the stream started there"
      };
      tracing::warn!(
        target: "webcodecs",
        "Hardware encoder slots exhausted, attempting hardware anyway ({reason})"
      );
      return Some(Box::new(()));
    }
    tracing::info!(
      target: "webcodecs",
      "Hardware encoder slots exhausted, using software encoder"
    );
    None
  }

  fn refused(&self, encoder: &EncoderCandidate, error: &CodecError) {
    // Media Foundation has no device to look for. This is how it says that no driver has
    // registered an encoder for the codec.
    if encoder.backend == EncoderBackend::MediaFoundation
      && matches!(error, CodecError::Ffmpeg(error) if error.code == AVERROR_ENOSYS)
    {
      hw_fallback::record_missing(encoder.name);
    }
  }

  fn succeeded(&self, encoder: &EncoderCandidate) {
    hw_fallback::record_success(encoder.name);
  }

  fn failed(&self, encoder: &EncoderCandidate) {
    hw_fallback::record_failure(encoder.name);
  }
}

/// How many hardware encoders the process runs at once. VideoToolbox has a strict, undocumented
/// limit of 1 to 8 sessions and fails beyond it. Elsewhere the limit only decides about a warning,
/// because hardware is only used by those who prefer it.
const HARDWARE_SLOTS: u32 = if cfg!(target_os = "macos") { 2 } else { 4 };

static SLOTS_IN_USE: AtomicU32 = AtomicU32::new(0);

pub(super) fn is_slot_free() -> bool {
  SLOTS_IN_USE.load(Ordering::SeqCst) < HARDWARE_SLOTS
}

/// One of the `HARDWARE_SLOTS`, taken until it is dropped
struct HardwareSlot;

impl HardwareSlot {
  fn acquire() -> Option<Self> {
    let next = |in_use| (in_use < HARDWARE_SLOTS).then_some(in_use + 1);
    let in_use = SLOTS_IN_USE
      .try_update(Ordering::SeqCst, Ordering::SeqCst, next)
      .ok()?;
    tracing::debug!(
      target: "webcodecs",
      "Acquired hardware encoder slot ({}/{HARDWARE_SLOTS})",
      in_use + 1
    );
    Some(Self)
  }
}

impl Drop for HardwareSlot {
  fn drop(&mut self) {
    let in_use = SLOTS_IN_USE.fetch_sub(1, Ordering::SeqCst);
    tracing::debug!(
      target: "webcodecs",
      "Released hardware encoder slot ({}/{HARDWARE_SLOTS})",
      in_use - 1
    );
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::{VideoCodec, test_settings};
  use crate::ffi::FFmpegError;

  fn names(plan: &HardwarePlan) -> Vec<&'static str> {
    plan.encoders.iter().map(|encoder| encoder.name).collect()
  }

  #[test]
  fn hardware_is_for_those_who_ask_except_where_it_is_validated() {
    use HardwareAcceleration::{NoPreference, PreferHardware, PreferSoftware};
    let settings = test_settings(VideoCodec::H264);
    let all = [
      EncoderBackend::VideoToolbox,
      EncoderBackend::Nvenc,
      EncoderBackend::Vaapi,
      EncoderBackend::Qsv,
      EncoderBackend::Amf,
      EncoderBackend::MediaFoundation,
    ];
    let built: Vec<_> = all
      .iter()
      .filter_map(|backend| EncoderCandidate::hardware(&settings, *backend))
      .map(|encoder| encoder.name)
      .collect();
    // (preference, validated) -> replay
    for (preference, validated, expected) in [
      (PreferHardware, true, Some(false)),
      (PreferHardware, false, Some(true)),
      (NoPreference, true, Some(true)),
      (NoPreference, false, None),
      (PreferSoftware, true, None),
      (PreferSoftware, false, None),
    ] {
      let expected = expected.filter(|_| !built.is_empty());
      let plan = plan_with(&settings, preference, &all, validated);
      assert_eq!(plan.as_ref().map(|plan| plan.replay), expected);
      if let Some(plan) = plan {
        assert_eq!(names(&plan), built);
      }
    }
  }

  #[test]
  fn hardware_leaves_what_it_cannot_do_to_software() {
    let mut settings = test_settings(VideoCodec::Hevc);
    settings.alpha = true;
    let preference = HardwareAcceleration::PreferHardware;
    assert!(plan(&settings, preference).is_none());
  }

  /// Linux and x64 Windows have encoders in the archives of this package.
  #[test]
  #[cfg(any(
    target_os = "macos",
    all(
      target_env = "gnu",
      any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, target_arch = "x86_64")
  ))]
  fn prefer_hardware_reaches_an_encoder_of_the_published_archives() {
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
      let plan = plan(&test_settings(codec), HardwareAcceleration::PreferHardware);
      assert!(plan.is_some(), "{codec:?}");
    }
  }

  /// One test, because the slots are shared by the process.
  #[test]
  fn the_gate_counts_slots_and_remembers_what_does_not_work() {
    // An encoder without a device to look for, under a name no other test uses.
    let mut encoder = EncoderCandidate::software(&test_settings(VideoCodec::H264)).unwrap();
    encoder.backend = EncoderBackend::MediaFoundation;
    encoder.name = "test_mf";
    let gate = |preferred, replay| ProcessGate { preferred, replay };

    // Without a preference, no slot means no hardware. A dropped permit frees its slot.
    let optional = gate(false, true);
    let mut permits: Vec<_> = std::iter::from_fn(|| optional.admit(&encoder, false)).collect();
    assert_eq!(permits.len(), HARDWARE_SLOTS as usize);
    let preferred = gate(true, true).admit(&encoder, false);
    assert!(preferred.is_some());
    // That one had no slot, so dropping it frees none.
    drop(preferred);
    assert!(optional.admit(&encoder, false).is_none());
    assert!(optional.admit(&encoder, true).is_some());
    assert!(optional.admit(&encoder, false).is_none());
    permits.pop();
    assert!(optional.admit(&encoder, false).is_some());
    assert!(optional.admit(&encoder, false).is_some());
    drop(permits);

    // Three failures turn it off, except for those with nothing else to use.
    for _ in 0..3 {
      optional.failed(&encoder);
    }
    assert!(optional.admit(&encoder, false).is_none());
    assert!(gate(true, true).admit(&encoder, false).is_none());
    assert!(gate(true, false).admit(&encoder, false).is_some());
    // A stream that was on it goes on there.
    assert!(optional.admit(&encoder, true).is_some());

    // A refused configuration is not remembered, a missing encoder is.
    encoder.name = "test_mf_refused";
    optional.refused(&encoder, &CodecError::Ffmpeg(FFmpegError::from_code(-22)));
    assert!(optional.admit(&encoder, false).is_some());
    let missing = CodecError::Ffmpeg(FFmpegError::from_code(AVERROR_ENOSYS));
    optional.refused(&encoder, &missing);
    assert!(optional.admit(&encoder, false).is_none());
  }
}
