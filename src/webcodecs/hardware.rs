//! Hardware acceleration utilities
//!
//! Provides JavaScript-accessible functions for querying hardware acceleration support.
//!
//! An accelerator is available when its device opens here and now. That still says nothing about a
//! codec or a size: only an encoder or a decoder that is opened for them can tell.

use crate::codec::HwDeviceContext;
use crate::ffi::AVHWDeviceType;
use crate::webcodecs::{video_decoder, video_encoder};
use napi_derive::napi;

/// Hardware accelerator information
#[napi(object)]
pub struct HardwareAccelerator {
  /// Internal name (e.g., "videotoolbox", "cuda", "vaapi")
  pub name: String,
  /// Human-readable description
  pub description: String,
  /// Whether this accelerator is available on this system
  pub available: bool,
}

const ACCELERATORS: [(AVHWDeviceType, &str, &str); 9] = [
  (
    AVHWDeviceType::Videotoolbox,
    "videotoolbox",
    "Apple VideoToolbox (macOS)",
  ),
  (AVHWDeviceType::Cuda, "cuda", "NVIDIA CUDA/NVENC"),
  (
    AVHWDeviceType::Vaapi,
    "vaapi",
    "Video Acceleration API (Linux)",
  ),
  (
    AVHWDeviceType::D3d11va,
    "d3d11va",
    "Direct3D 11 Video Acceleration (Windows)",
  ),
  (AVHWDeviceType::Qsv, "qsv", "Intel Quick Sync Video"),
  (
    AVHWDeviceType::Amf,
    "amf",
    "AMD Advanced Media Framework (Windows)",
  ),
  (
    AVHWDeviceType::Dxva2,
    "dxva2",
    "DirectX Video Acceleration 2 (Windows)",
  ),
  (AVHWDeviceType::Vdpau, "vdpau", "NVIDIA VDPAU (Linux)"),
  (AVHWDeviceType::Vulkan, "vulkan", "Vulkan Video"),
];

fn name_of(device: AVHWDeviceType) -> Option<&'static str> {
  ACCELERATORS
    .iter()
    .find(|(known, _, _)| *known == device)
    .map(|(_, name, _)| *name)
}

/// Get list of all known hardware accelerators and their availability
///
/// "available" means that the device opens. Some of them are only reported:
/// VideoEncoder and VideoDecoder do not use "dxva2", "vdpau" and "vulkan".
#[napi(catch_unwind)]
// Only napi's registration refers to it, and `cargo test` builds leave that out.
#[cfg_attr(test, allow(dead_code))]
pub fn get_hardware_accelerators() -> Vec<HardwareAccelerator> {
  ACCELERATORS
    .iter()
    .map(|(device, name, description)| HardwareAccelerator {
      name: name.to_string(),
      description: description.to_string(),
      available: HwDeviceContext::is_available(*device),
    })
    .collect()
}

/// Get available hardware accelerators (only those that can be used)
#[napi(catch_unwind)]
#[cfg_attr(test, allow(dead_code))]
pub fn get_available_hardware_accelerators() -> Vec<String> {
  get_hardware_accelerators()
    .into_iter()
    .filter(|a| a.available)
    .map(|a| a.name)
    .collect()
}

/// Check if a specific hardware accelerator is available
#[napi(catch_unwind)]
#[cfg_attr(test, allow(dead_code))]
pub fn is_hardware_accelerator_available(name: String) -> bool {
  let name = match name.as_str() {
    "nvenc" => "cuda",
    name => name,
  };
  ACCELERATORS
    .iter()
    .find(|(_, known, _)| *known == name)
    .is_some_and(|(device, _, _)| HwDeviceContext::is_available(*device))
}

/// Get the preferred hardware accelerator for the current platform
///
/// The first available one that "prefer-hardware" makes a VideoDecoder try, or
/// else a VideoEncoder. The two have the same order, except that on Windows
/// decoders start with Direct3D and encoders with the interface of the GPU's
/// vendor.
#[napi(catch_unwind)]
#[cfg_attr(test, allow(dead_code))]
pub fn get_preferred_hardware_accelerator() -> Option<String> {
  devices_in_use()
    .find(|device| HwDeviceContext::is_available(*device))
    .and_then(name_of)
    .map(str::to_string)
}

fn devices_in_use() -> impl Iterator<Item = AVHWDeviceType> {
  let decoders = video_decoder::DEVICES.iter().copied();
  decoders.chain(video_encoder::hardware_devices())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn everything_in_use_has_a_name() {
    assert_eq!(
      devices_in_use().find(|device| name_of(*device).is_none()),
      None
    );
    let names: Vec<_> = devices_in_use().filter_map(name_of).collect();
    let expected: &[&str] = if cfg!(target_os = "macos") {
      &["videotoolbox", "videotoolbox"]
    } else if cfg!(target_os = "linux") {
      &["cuda", "vaapi", "cuda", "vaapi", "qsv"]
    } else if cfg!(target_os = "windows") {
      &["d3d11va", "cuda", "cuda", "amf", "qsv"]
    } else {
      &[]
    };
    assert_eq!(names, expected);
  }
}
