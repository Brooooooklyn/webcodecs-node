//! Safe wrapper around FFmpeg hardware device context
//!
//! Provides hardware acceleration device management for VideoToolbox, CUDA, VAAPI, etc.

use crate::ffi::{
  self, AVBufferRef, AVHWDeviceType,
  avutil::av_buffer_unref,
  hwaccel::{av_hwdevice_ctx_create, av_hwdevice_get_type_name},
  log::QuietLog,
};
use std::ffi::CStr;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

use super::{CodecError, CodecResult};

/// Safe wrapper around FFmpeg hardware device context
pub struct HwDeviceContext {
  ptr: NonNull<AVBufferRef>,
  device_type: AVHWDeviceType,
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
      .map(|ptr| Self { ptr, device_type })
      .ok_or(CodecError::HardwareError(
        "Failed to create hardware device context".into(),
      ))
  }

  /// Get the raw pointer
  #[inline]
  pub fn as_ptr(&self) -> *mut AVBufferRef {
    self.ptr.as_ptr()
  }

  /// Get the device type
  #[inline]
  pub fn device_type(&self) -> AVHWDeviceType {
    self.device_type
  }

  /// Get device type name
  pub fn device_name(&self) -> &'static str {
    let name_ptr = unsafe { av_hwdevice_get_type_name(self.device_type.as_raw()) };
    if name_ptr.is_null() {
      "unknown"
    } else {
      unsafe { CStr::from_ptr(name_ptr) }
        .to_str()
        .unwrap_or("unknown")
    }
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
  KNOWN_DEVICES
    .0
    .lock()
    .unwrap_or_else(PoisonError::into_inner)
    .retain(|(_, present)| *present);
}

/// Which devices this process has looked for, and whether they opened. Looking takes a driver
/// library up to a few hundred milliseconds, also when there is no device behind it.
struct KnownDevices(Mutex<Vec<(AVHWDeviceType, bool)>>);

static KNOWN_DEVICES: KnownDevices = KnownDevices(Mutex::new(Vec::new()));

impl KnownDevices {
  /// `opens` runs when nothing is known, and with `again` also for a device that opened before.
  fn check(&self, device_type: AVHWDeviceType, again: bool, opens: impl FnOnce() -> bool) -> bool {
    // Held while looking, so that two threads do not start the same driver at once.
    let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
}

impl Drop for HwDeviceContext {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      av_buffer_unref(&mut ptr);
    }
  }
}

// Hardware device contexts can be shared across threads
unsafe impl Send for HwDeviceContext {}
unsafe impl Sync for HwDeviceContext {}

impl std::fmt::Debug for HwDeviceContext {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("HwDeviceContext")
      .field("type", &self.device_type)
      .field("name", &self.device_name())
      .finish()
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
  #[cfg(target_os = "macos")]
  fn test_videotoolbox() {
    let result = HwDeviceContext::new(AVHWDeviceType::Videotoolbox);
    // VideoToolbox should be available on macOS
    assert!(result.is_ok(), "VideoToolbox should be available on macOS");
    if let Ok(ctx) = result {
      assert_eq!(ctx.device_name(), "videotoolbox");
    }
  }
}
