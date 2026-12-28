//! Safe wrapper around FFmpeg hardware device context
//!
//! Provides hardware acceleration device management for VideoToolbox, CUDA, VAAPI, etc.

use crate::ffi::{
  self, AVBufferRef, AVHWDeviceType, avutil::av_buffer_unref, hwaccel::av_hwdevice_ctx_create,
  log::QuietLog,
};
use parking_lot::Mutex;
use std::ptr::NonNull;

use super::{CodecError, CodecResult};

/// Safe wrapper around FFmpeg hardware device context
pub struct HwDeviceContext {
  ptr: NonNull<AVBufferRef>,
}

impl HwDeviceContext {
  /// Create a new hardware device context
  pub fn new(device_type: AVHWDeviceType) -> CodecResult<Self> {
    let mut device_ctx: *mut AVBufferRef = std::ptr::null_mut();

    let ret = unsafe {
      av_hwdevice_ctx_create(
        &mut device_ctx,
        device_type.as_raw(),
        std::ptr::null(),     // Use default device
        std::ptr::null_mut(), // No options
        0,                    // Flags
      )
    };

    ffi::check_error(ret)?;

    NonNull::new(device_ctx)
      .map(|ptr| Self { ptr })
      .ok_or(CodecError::HardwareError(
        "Failed to create hardware device context".into(),
      ))
  }

  /// Get the raw pointer
  #[inline]
  pub fn as_ptr(&self) -> *mut AVBufferRef {
    self.ptr.as_ptr()
  }

  /// Whether a device of this type opens now. One that did not open before counts as missing until
  /// `forget_missing_devices()`.
  pub fn is_available(device_type: AVHWDeviceType) -> bool {
    KNOWN_DEVICES.check(device_type, true, || Self::opens(device_type))
  }

  /// The same, but a device that has opened once is not opened again to find out.
  pub fn is_present(device_type: AVHWDeviceType) -> bool {
    KNOWN_DEVICES.check(device_type, false, || Self::opens(device_type))
  }

  /// Opens a hardware device once, using the discovery cache to skip devices known to be missing
  /// and recording availability on the first attempt.
  pub fn open_if_present(device_type: AVHWDeviceType) -> CodecResult<Self> {
    KNOWN_DEVICES.open(device_type, || {
      let _quiet = QuietLog::start();
      Self::new(device_type).inspect_err(|error| {
        tracing::debug!(target: "webcodecs", ?device_type, %error, "No such hardware device");
      })
    })
  }

  fn opens(device_type: AVHWDeviceType) -> bool {
    // A missing device is the normal case, not an error to report.
    let _quiet = QuietLog::start();
    Self::new(device_type)
      .inspect_err(|error| {
        tracing::debug!(target: "webcodecs", ?device_type, %error, "No such hardware device");
      })
      .is_ok()
  }
}

/// Look for missing hardware devices again the next time they are asked for.
pub fn forget_missing_devices() {
  KNOWN_DEVICES.0.lock().retain(|(_, present)| *present);
}

/// Which devices this process has looked for, and whether they opened. Looking takes a driver
/// library up to a few hundred milliseconds, also when there is no device behind it.
struct KnownDevices(Mutex<Vec<(AVHWDeviceType, bool)>>);

static KNOWN_DEVICES: KnownDevices = KnownDevices(Mutex::new(Vec::new()));

impl KnownDevices {
  /// `opens` runs when nothing is known, and with `again` also for a device that opened before.
  fn check(&self, device_type: AVHWDeviceType, again: bool, opens: impl FnOnce() -> bool) -> bool {
    // Held while looking, so that two threads do not start the same driver at once.
    let mut known = self.0.lock();
    match known.iter().find(|(known, _)| *known == device_type) {
      Some((_, true)) if again => opens(),
      Some((_, present)) => *present,
      None => {
        let present = opens();
        known.push((device_type, present));
        present
      }
    }
  }

  /// Opens a device if it is not known to be missing, recording availability on first attempt so
  /// callers do not open+drop once to check presence and immediately open a second time.
  fn open<T>(
    &self,
    device_type: AVHWDeviceType,
    open: impl FnOnce() -> CodecResult<T>,
  ) -> CodecResult<T> {
    {
      let mut known = self.0.lock();
      match known.iter().find(|(known, _)| *known == device_type) {
        Some((_, false)) => {
          return Err(CodecError::HardwareError(format!(
            "No {device_type:?} device"
          )));
        }
        Some((_, true)) => {
          // Already known present; release the discovery lock before creating a new context.
        }
        None => {
          let result = open();
          known.push((device_type, result.is_ok()));
          return result;
        }
      }
    }
    open()
  }
}

impl Drop for HwDeviceContext {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      av_buffer_unref(&mut ptr);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_missing_device_is_looked_for_once() {
    let known = KnownDevices(Mutex::new(Vec::new()));
    let mut looked = 0;
    for again in [false, true, false] {
      assert!(!known.check(AVHWDeviceType::Cuda, again, || {
        looked += 1;
        false
      }));
    }
    assert_eq!(looked, 1);
    // Every type has its own answer.
    assert!(known.check(AVHWDeviceType::Vaapi, false, || true));
    assert!(!known.check(AVHWDeviceType::Cuda, false, || true));
  }

  #[test]
  fn a_present_device_is_only_opened_again_to_report_it() {
    let known = KnownDevices(Mutex::new(Vec::new()));
    assert!(known.check(AVHWDeviceType::Cuda, false, || true));
    assert!(known.check(AVHWDeviceType::Cuda, false, || unreachable!()));
    assert!(!known.check(AVHWDeviceType::Cuda, true, || false));
    // It was there, so an encoder may still try it.
    assert!(known.check(AVHWDeviceType::Cuda, false, || unreachable!()));
  }

  #[test]
  fn open_if_present_opens_once_and_caches_availability() {
    let known = KnownDevices(Mutex::new(Vec::new()));
    let mut opens = 0;
    let first = known
      .open(AVHWDeviceType::Vaapi, || {
        opens += 1;
        Ok(42)
      })
      .unwrap();
    assert_eq!((first, opens), (42, 1));
    // Cached as present: check(false) does not re-probe.
    assert!(known.check(AVHWDeviceType::Vaapi, false, || unreachable!()));
    // Subsequent open creates a fresh context.
    let second = known
      .open(AVHWDeviceType::Vaapi, || {
        opens += 1;
        Ok(99)
      })
      .unwrap();
    assert_eq!((second, opens), (99, 2));

    // A missing device is tried once, then rejected from cache.
    let mut missing_opens = 0;
    for _ in 0..3 {
      let err = known
        .open::<()>(AVHWDeviceType::Cuda, || {
          missing_opens += 1;
          Err(CodecError::HardwareError("absent".into()))
        })
        .unwrap_err();
      assert!(matches!(err, CodecError::HardwareError(_)));
    }
    assert_eq!(missing_opens, 1);
  }

  #[test]
  #[cfg(target_os = "macos")]
  fn test_videotoolbox() {
    // Every Mac has it.
    HwDeviceContext::new(AVHWDeviceType::Videotoolbox).unwrap();
  }
}
