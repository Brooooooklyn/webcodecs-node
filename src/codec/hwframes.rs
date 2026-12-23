//! Safe wrapper around FFmpeg hardware frames context
//!
//! Copies frames from memory to a device and back: up for an encoder that only reads surfaces of
//! its device (VAAPI), down for what a hardware decoder gives.

use crate::ffi::{
  AVBufferRef, AVHWDeviceType, AVPixelFormat, FFmpegError,
  accessors::{
    ffframe_get_hw_frames_ctx, ffhwframes_get_format, ffhwframes_get_height,
    ffhwframes_get_sw_format, ffhwframes_get_width, ffhwframes_set_format, ffhwframes_set_height,
    ffhwframes_set_initial_pool_size, ffhwframes_set_sw_format, ffhwframes_set_width,
  },
  avutil::{av_buffer_ref, av_buffer_unref},
  hwaccel::{
    av_hwframe_ctx_alloc, av_hwframe_ctx_init, av_hwframe_get_buffer, av_hwframe_transfer_data,
  },
};
use std::ptr::NonNull;

use super::{CodecError, CodecResult, frame::Frame, hwdevice::HwDeviceContext};

/// Configuration for creating a hardware frames context
#[derive(Debug, Clone)]
pub struct HwFrameConfig {
  /// Width of frames in the pool
  pub width: u32,
  /// Height of frames in the pool
  pub height: u32,
  /// Software pixel format (format of CPU frames before upload)
  pub sw_format: AVPixelFormat,
  /// Hardware pixel format (format on GPU) - if None, auto-detected from device type
  pub hw_format: Option<AVPixelFormat>,
  /// Initial pool size (number of pre-allocated frames)
  pub pool_size: u32,
}

impl Default for HwFrameConfig {
  fn default() -> Self {
    Self {
      width: 1920,
      height: 1080,
      sw_format: AVPixelFormat::Nv12, // Most hardware encoders prefer NV12
      hw_format: None,                // Auto-detect
      pool_size: 20,                  // Pre-allocate 20 frames for smooth encoding
    }
  }
}

/// Safe wrapper around FFmpeg hardware frames context
///
/// Manages a pool of GPU-resident frames. An encoder reads them where they are, but a frame from
/// memory has to be copied into one first.
pub struct HwFrameContext {
  ptr: NonNull<AVBufferRef>,
  device_type: AVHWDeviceType,
  sw_format: AVPixelFormat,
  hw_format: AVPixelFormat,
  width: u32,
  height: u32,
}

impl HwFrameContext {
  /// Create a new hardware frames context
  ///
  /// # Arguments
  /// * `device` - The hardware device context to create frames for
  /// * `config` - Configuration for the frame pool
  ///
  /// # Returns
  /// A new hardware frames context on success
  pub fn new(device: &HwDeviceContext, config: HwFrameConfig) -> CodecResult<Self> {
    // Allocate the hardware frames context
    let frames_ref = unsafe { av_hwframe_ctx_alloc(device.as_ptr()) };
    if frames_ref.is_null() {
      return Err(CodecError::HardwareError(
        "Failed to allocate hardware frames context".into(),
      ));
    }

    let device_type = device.device_type();

    // Determine hardware pixel format based on device type if not specified
    let hw_format = config
      .hw_format
      .unwrap_or_else(|| get_hw_pixel_format(device_type));

    // Configure the frames context
    unsafe {
      ffhwframes_set_format(frames_ref, hw_format.as_raw());
      ffhwframes_set_sw_format(frames_ref, config.sw_format.as_raw());
      ffhwframes_set_width(frames_ref, config.width as i32);
      ffhwframes_set_height(frames_ref, config.height as i32);
      ffhwframes_set_initial_pool_size(frames_ref, config.pool_size as i32);
    }

    // Initialize the frames context
    // Note: FFmpeg may log warnings about unsupported pixel formats during probing.
    // These warnings are redirected to tracing and filtered appropriately.
    let ret = unsafe { av_hwframe_ctx_init(frames_ref) };

    if ret < 0 {
      // Free the context on failure
      unsafe {
        let mut ptr = frames_ref;
        av_buffer_unref(&mut ptr);
      }
      return Err(CodecError::HardwareError(format!(
        "Failed to initialize hardware frames context: {}",
        FFmpegError::from_code(ret)
      )));
    }

    Ok(Self {
      ptr: NonNull::new(frames_ref).unwrap(), // Safe: we checked for null above
      device_type,
      sw_format: config.sw_format,
      hw_format,
      width: config.width,
      height: config.height,
    })
  }

  /// Allocate a new frame from the hardware frame pool
  ///
  /// The returned frame is GPU-resident and can be used directly with hardware encoders.
  pub fn allocate_frame(&self) -> CodecResult<Frame> {
    let mut frame = Frame::new()?;

    let ret = unsafe { av_hwframe_get_buffer(self.ptr.as_ptr(), frame.as_mut_ptr(), 0) };
    if ret < 0 {
      return Err(CodecError::HardwareError(format!(
        "Failed to allocate hardware frame: {}",
        FFmpegError::from_code(ret)
      )));
    }

    Ok(frame)
  }

  /// Upload a CPU frame to GPU memory
  ///
  /// # Arguments
  /// * `sw_frame` - A software (CPU) frame with pixel data
  ///
  /// # Returns
  /// A hardware (GPU) frame containing the uploaded data
  ///
  /// The input frame must have the same dimensions and a compatible pixel format.
  /// Most hardware encoders expect NV12 format for optimal performance.
  pub fn upload_frame(&self, sw_frame: &Frame) -> CodecResult<Frame> {
    // Allocate a GPU frame from the pool
    let mut hw_frame = self.allocate_frame()?;

    // Transfer data from CPU to GPU
    let ret = unsafe { av_hwframe_transfer_data(hw_frame.as_mut_ptr(), sw_frame.as_ptr(), 0) };
    if ret < 0 {
      return Err(CodecError::HardwareError(format!(
        "Failed to upload frame to GPU: {}",
        FFmpegError::from_code(ret)
      )));
    }

    hw_frame.copy_props_from(sw_frame)?;
    Ok(hw_frame)
  }

  /// Get the raw pointer for attaching to encoder context
  #[inline]
  pub fn as_ptr(&self) -> *mut AVBufferRef {
    self.ptr.as_ptr()
  }

  /// Get the device type
  #[inline]
  pub fn device_type(&self) -> AVHWDeviceType {
    self.device_type
  }

  /// Get the software pixel format (CPU frame format)
  #[inline]
  pub fn sw_format(&self) -> AVPixelFormat {
    self.sw_format
  }

  /// Get the hardware pixel format (GPU frame format)
  #[inline]
  pub fn hw_format(&self) -> AVPixelFormat {
    self.hw_format
  }

  /// Get frame width
  #[inline]
  pub fn width(&self) -> u32 {
    self.width
  }

  /// Get frame height
  #[inline]
  pub fn height(&self) -> u32 {
    self.height
  }

  /// Get the actual configured width from the context
  #[inline]
  pub fn actual_width(&self) -> u32 {
    unsafe { ffhwframes_get_width(self.ptr.as_ptr()) as u32 }
  }

  /// Get the actual configured height from the context
  #[inline]
  pub fn actual_height(&self) -> u32 {
    unsafe { ffhwframes_get_height(self.ptr.as_ptr()) as u32 }
  }

  /// Get the actual software format from the context
  #[inline]
  pub fn actual_sw_format(&self) -> AVPixelFormat {
    let raw = unsafe { ffhwframes_get_sw_format(self.ptr.as_ptr()) };
    AVPixelFormat::from_raw(raw)
  }

  /// Get the actual hardware format from the context
  #[inline]
  pub fn actual_hw_format(&self) -> AVPixelFormat {
    let raw = unsafe { ffhwframes_get_format(self.ptr.as_ptr()) };
    AVPixelFormat::from_raw(raw)
  }
}

impl Clone for HwFrameContext {
  /// Clone the hardware frames context by creating a new reference.
  ///
  /// FFmpeg uses reference counting for AVBufferRef, so this creates
  /// a new reference to the same underlying hardware frames pool.
  fn clone(&self) -> Self {
    let new_ref = unsafe { av_buffer_ref(self.ptr.as_ptr()) };
    // SAFETY: av_buffer_ref returns a valid pointer if the input is valid,
    // and we know self.ptr is valid since it's in a valid HwFrameContext
    Self {
      ptr: NonNull::new(new_ref).expect(
        "Failed to create reference to hardware frames context: av_buffer_ref returned null",
      ),
      device_type: self.device_type,
      sw_format: self.sw_format,
      hw_format: self.hw_format,
      width: self.width,
      height: self.height,
    }
  }
}

impl Drop for HwFrameContext {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      av_buffer_unref(&mut ptr);
    }
  }
}

/// Download a hardware frame to CPU memory.
///
/// This function transfers pixel data from GPU memory to a software (CPU) frame.
/// Required for hardware decoding since decoded frames reside in GPU memory.
///
/// # Arguments
/// * `hw_frame` - A hardware (GPU) frame from the decoder
///
/// # Returns
/// A software (CPU) frame containing the downloaded pixel data
pub fn download_hw_frame(hw_frame: &Frame) -> CodecResult<Frame> {
  // Validate hardware frame has required context before attempting transfer
  let hw_frames_ctx = unsafe { ffframe_get_hw_frames_ctx(hw_frame.as_ptr()) };
  if hw_frames_ctx.is_null() {
    return Err(CodecError::HardwareError(
      "Hardware frame has no hw_frames_ctx - cannot download".into(),
    ));
  }

  let mut sw_frame = Frame::new()?;

  // Transfer data from GPU to CPU
  let ret = unsafe { av_hwframe_transfer_data(sw_frame.as_mut_ptr(), hw_frame.as_ptr(), 0) };

  if ret < 0 {
    return Err(CodecError::HardwareError(format!(
      "Failed to download frame from GPU: {}",
      FFmpegError::from_code(ret)
    )));
  }

  complete_download(&mut sw_frame, hw_frame)?;
  tracing::debug!(target: "webcodecs", "download_hw_frame: success, format={:?}", sw_frame.format());
  Ok(sw_frame)
}

/// A transfer only copies samples. Times, colours, side data and the tag of the chunk follow here,
/// and so does the cropping at the left and the top, which FFmpeg leaves undone on a surface.
fn complete_download(sw_frame: &mut Frame, hw_frame: &Frame) -> CodecResult<()> {
  sw_frame.copy_props_from(hw_frame)?;
  sw_frame.apply_crop()
}

// Hardware frames contexts can be shared across threads
unsafe impl Send for HwFrameContext {}
unsafe impl Sync for HwFrameContext {}

impl std::fmt::Debug for HwFrameContext {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("HwFrameContext")
      .field("device_type", &self.device_type)
      .field("sw_format", &self.sw_format)
      .field("hw_format", &self.hw_format)
      .field("width", &self.width)
      .field("height", &self.height)
      .finish()
  }
}

/// Get the hardware pixel format for a given device type
fn get_hw_pixel_format(device_type: AVHWDeviceType) -> AVPixelFormat {
  match device_type {
    AVHWDeviceType::Videotoolbox => AVPixelFormat::Videotoolbox,
    AVHWDeviceType::Cuda => AVPixelFormat::Cuda,
    AVHWDeviceType::Vaapi => AVPixelFormat::Vaapi,
    AVHWDeviceType::Qsv => AVPixelFormat::Qsv,
    AVHWDeviceType::D3d11va => AVPixelFormat::D3d11,
    AVHWDeviceType::Dxva2 => AVPixelFormat::Dxva2Vld,
    AVHWDeviceType::Vulkan => AVPixelFormat::Vulkan,
    _ => AVPixelFormat::None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::{AVColorRange, AVColorSpace};

  #[test]
  fn test_hwframe_config_default() {
    let config = HwFrameConfig::default();
    assert_eq!(config.width, 1920);
    assert_eq!(config.height, 1080);
    assert_eq!(config.sw_format, AVPixelFormat::Nv12);
    assert_eq!(config.pool_size, 20);
  }

  #[test]
  #[cfg(target_os = "macos")]
  fn test_hwframe_context_creation_macos() {
    // Try to create a VideoToolbox hardware frames context
    let device = match HwDeviceContext::new(AVHWDeviceType::Videotoolbox) {
      Ok(d) => d,
      Err(_) => {
        println!("VideoToolbox not available, skipping test");
        return;
      }
    };

    let config = HwFrameConfig {
      width: 1280,
      height: 720,
      sw_format: AVPixelFormat::Nv12,
      hw_format: None,
      pool_size: 8,
    };

    let frames_ctx = HwFrameContext::new(&device, config);
    if let Ok(ctx) = frames_ctx {
      assert_eq!(ctx.width(), 1280);
      assert_eq!(ctx.height(), 720);
      assert_eq!(ctx.device_type(), AVHWDeviceType::Videotoolbox);
    } else {
      println!("Hardware frames context creation failed (may not be supported)");
    }
  }

  #[test]
  fn a_downloaded_frame_is_the_picture_of_its_surface() {
    let mut surface = Frame::new_video(64, 48, AVPixelFormat::Nv12).unwrap();
    surface.set_pts(7);
    surface.set_duration(3);
    surface.set_opaque(11);
    surface.set_color_range(AVColorRange::Jpeg);
    surface.set_colorspace(AVColorSpace::Bt709);
    // What FFmpeg has not done for a surface when it gives it out.
    surface.set_crop(4, 2, 60, 46);

    let mut frame = Frame::new_video(64, 48, AVPixelFormat::Nv12).unwrap();
    let (luma, chroma) = (frame.data(0), frame.data(1));
    let (stride, chroma_stride) = (frame.linesize(0) as usize, frame.linesize(1) as usize);
    complete_download(&mut frame, &surface).unwrap();

    assert_eq!((frame.pts(), frame.duration(), frame.opaque()), (7, 3, 11));
    assert_eq!(frame.color_range(), AVColorRange::Jpeg);
    assert_eq!(frame.colorspace(), AVColorSpace::Bt709);
    assert_eq!((frame.width(), frame.height()), (60, 46));
    assert_eq!(frame.data(0) as usize - luma as usize, 2 * stride + 4);
    let chroma_offset = frame.data(1) as usize - chroma as usize;
    assert_eq!(chroma_offset, chroma_stride + 4);
  }

  #[test]
  fn test_hw_pixel_format_mapping() {
    assert_eq!(
      get_hw_pixel_format(AVHWDeviceType::Videotoolbox),
      AVPixelFormat::Videotoolbox
    );
    assert_eq!(
      get_hw_pixel_format(AVHWDeviceType::Cuda),
      AVPixelFormat::Cuda
    );
    assert_eq!(
      get_hw_pixel_format(AVHWDeviceType::Vaapi),
      AVPixelFormat::Vaapi
    );
  }
}
