//! Safe wrapper around FFmpeg hardware frames context
//!
//! Copies frames from memory to a device and back: up for an encoder that only reads surfaces of
//! its device (VAAPI), down for what a hardware decoder gives.

use crate::ffi::{
  AVBufferRef, AVPixelFormat, FFmpegError,
  accessors::{
    ffframe_get_hw_frames_ctx, ffhwframes_set_format, ffhwframes_set_height,
    ffhwframes_set_sw_format, ffhwframes_set_width,
  },
  avutil::av_buffer_unref,
  hwaccel::{
    av_hwframe_ctx_alloc, av_hwframe_ctx_init, av_hwframe_get_buffer, av_hwframe_transfer_data,
  },
};
use std::ptr::NonNull;

use super::{CodecError, CodecResult, frame::Frame, hwdevice::HwDeviceContext};

/// A pool of surfaces of a VAAPI device
///
/// An encoder reads them where they are, but a frame from memory has to be copied into one first.
pub struct HwFrameContext {
  ptr: NonNull<AVBufferRef>,
}

impl HwFrameContext {
  /// The pixel format of the surfaces themselves
  pub const FORMAT: AVPixelFormat = AVPixelFormat::Vaapi;

  /// A pool of surfaces that take NV12 frames of the size. It grows with the surfaces that the
  /// encoder holds.
  pub fn new(device: &HwDeviceContext, width: u32, height: u32) -> CodecResult<Self> {
    let frames_ref = unsafe { av_hwframe_ctx_alloc(device.as_ptr()) };
    let frames = NonNull::new(frames_ref)
      .map(|ptr| Self { ptr })
      .ok_or_else(|| {
        CodecError::HardwareError("Failed to allocate hardware frames context".into())
      })?;

    let ret = unsafe {
      ffhwframes_set_format(frames_ref, Self::FORMAT.as_raw());
      ffhwframes_set_sw_format(frames_ref, AVPixelFormat::Nv12.as_raw());
      ffhwframes_set_width(frames_ref, width as i32);
      ffhwframes_set_height(frames_ref, height as i32);
      av_hwframe_ctx_init(frames_ref)
    };
    if ret < 0 {
      return Err(CodecError::HardwareError(format!(
        "Failed to initialize hardware frames context: {}",
        FFmpegError::from_code(ret)
      )));
    }
    Ok(frames)
  }

  /// Copies a frame from memory into a surface of the pool. It must have the size and the format
  /// that the pool takes.
  pub fn upload_frame(&self, sw_frame: &Frame) -> CodecResult<Frame> {
    let mut hw_frame = Frame::new()?;
    let ret = unsafe { av_hwframe_get_buffer(self.ptr.as_ptr(), hw_frame.as_mut_ptr(), 0) };
    if ret < 0 {
      return Err(CodecError::HardwareError(format!(
        "Failed to allocate hardware frame: {}",
        FFmpegError::from_code(ret)
      )));
    }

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
}

impl Drop for HwFrameContext {
  fn drop(&mut self) {
    unsafe {
      let mut ptr = self.ptr.as_ptr();
      av_buffer_unref(&mut ptr);
    }
  }
}

/// Copies what a hardware decoder gives from its device into memory.
pub fn download_hw_frame(hw_frame: &Frame) -> CodecResult<Frame> {
  // Validate hardware frame has required context before attempting transfer
  let hw_frames_ctx = unsafe { ffframe_get_hw_frames_ctx(hw_frame.as_ptr()) };
  if hw_frames_ctx.is_null() {
    return Err(CodecError::HardwareError(
      "Hardware frame has no hw_frames_ctx - cannot download".into(),
    ));
  }

  let mut sw_frame = Frame::new()?;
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

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::{AVColorRange, AVColorSpace};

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
}
