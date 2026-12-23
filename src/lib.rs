#![deny(clippy::all)]

//! WebCodecs API implementation for Node.js
//!
//! This crate provides a spec-compliant implementation of the WebCodecs API
//! using FFmpeg for video encoding/decoding.

// FFmpeg C bindings (hand-written, no bindgen)
pub mod ffi;

// Safe codec wrappers (RAII)
pub mod codec;

// WebCodecs API surface (NAPI classes)
pub mod webcodecs;

use napi_derive::module_init;
use std::ffi::CStr;
use std::io::Write;
use std::os::raw::{c_char, c_int, c_void};

/// FFmpeg log callback that redirects to tracing
///
/// This callback is called by FFmpeg for all log messages. It formats the message
/// using FFmpeg's internal formatter and then dispatches to the appropriate
/// tracing macro based on the log level.
///
/// Log messages are filtered by the `ffmpeg` target, so users can control
/// FFmpeg logging independently via tracing subscriber configuration.
unsafe extern "C" fn ffmpeg_log_callback(
  ptr: *mut c_void,
  level: c_int,
  fmt: *const c_char,
  vl: *mut c_void,
) {
  // Skip if level is below our threshold (higher number = more verbose)
  let current_level = unsafe { ffi::avutil::av_log_get_level() };
  if level > current_level {
    return;
  }

  // Format the message using FFmpeg's internal formatter
  // Buffer size of 1024 is standard for FFmpeg log lines
  let mut line_buf = [0u8; 1024];
  let mut print_prefix: c_int = 1;

  let len = unsafe {
    ffi::avutil::av_log_format_line2(
      ptr,
      level,
      fmt,
      vl,
      line_buf.as_mut_ptr() as *mut c_char,
      line_buf.len() as c_int,
      &mut print_prefix,
    )
  };

  if len <= 0 {
    return;
  }

  // Convert to string, trimming trailing newline
  let msg = match CStr::from_bytes_until_nul(&line_buf) {
    Ok(cstr) => cstr.to_string_lossy(),
    Err(_) => return,
  };
  let msg = msg.trim_end();

  if msg.is_empty() {
    return;
  }

  let level = if ffi::log::QuietLog::is_active() {
    level.max(ffi::avutil::log_level::VERBOSE)
  } else {
    level
  };

  // Dispatch to appropriate tracing level
  // FFmpeg log levels: QUIET=-8, PANIC=0, FATAL=8, ERROR=16, WARNING=24, INFO=32, VERBOSE=40, DEBUG=48, TRACE=56
  match level {
    l if l <= ffi::avutil::log_level::FATAL => {
      tracing::error!(target: "ffmpeg", "{}", msg);
    }
    l if l <= ffi::avutil::log_level::ERROR => {
      tracing::error!(target: "ffmpeg", "{}", msg);
    }
    l if l <= ffi::avutil::log_level::WARNING => {
      tracing::warn!(target: "ffmpeg", "{}", msg);
    }
    l if l <= ffi::avutil::log_level::INFO => {
      tracing::info!(target: "ffmpeg", "{}", msg);
    }
    l if l <= ffi::avutil::log_level::VERBOSE => {
      tracing::debug!(target: "ffmpeg", "{}", msg);
    }
    _ => {
      tracing::trace!(target: "ffmpeg", "{}", msg);
    }
  }
}

/// Module initialization - called when the native module is loaded
#[module_init]
fn init() {
  use tracing_subscriber::filter::Targets;
  use tracing_subscriber::prelude::*;
  use tracing_subscriber::util::SubscriberInitExt;

  // Set FFmpeg log level to allow all messages through to our callback
  // The tracing subscriber will handle actual filtering
  unsafe {
    ffi::avutil::av_log_set_level(ffi::avutil::log_level::INFO);
    ffi::avutil::av_log_set_callback(Some(ffmpeg_log_callback));
  }

  // `Targets` works without the `regex` feature.
  // <https://github.com/tokio-rs/tracing/issues/1436#issuecomment-918528013>
  let targets = std::env::var_os("WEBCODECS_LOG").map_or_else(Targets::new, |value| {
    let value = value.to_string_lossy();
    // A panic here would end the process, and JS could not catch it.
    value.parse().unwrap_or_else(|error| {
      // Fails if stderr is closed
      let _ = writeln!(
        std::io::stderr(),
        "WEBCODECS_LOG={value} is ignored ({error}). It takes a level or <target>=<level>, separated \
         by commas. Targets: ffmpeg, webcodecs. Levels: off, error, warn, info, debug, trace."
      );
      Targets::new()
    })
  });
  let _ = tracing_subscriber::registry()
    .with(targets)
    .with(tracing_subscriber::fmt::layer())
    .try_init();
}

// Re-export WebCodecs types at crate root
pub use webcodecs::{
  // Audio types
  AudioData,
  AudioDataCopyToOptions,
  AudioDataInit,
  AudioDecoder,
  AudioDecoderConfig,
  AudioDecoderConfigOutput,
  AudioDecoderSupport,
  AudioEncoder,
  AudioEncoderConfig,
  AudioEncoderEncodeOptions,
  AudioEncoderSupport,
  AudioSampleFormat,
  // Video types
  CodecState,
  // Demuxer types
  DemuxerAudioDecoderConfig,
  DemuxerTrackInfo,
  DemuxerVideoDecoderConfig,
  EncodedAudioChunk,
  EncodedAudioChunkInit,
  EncodedAudioChunkMetadata,
  EncodedAudioChunkType,
  EncodedVideoChunk,
  EncodedVideoChunkInit,
  EncodedVideoChunkMetadata,
  EncodedVideoChunkType,
  HardwareAccelerator,
  // Muxer types
  MkvAudioTrackConfig,
  MkvDemuxer,
  MkvDemuxerInit,
  MkvMuxer,
  MkvMuxerOptions,
  MkvVideoTrackConfig,
  Mp4AudioTrackConfig,
  Mp4Demuxer,
  Mp4DemuxerInit,
  Mp4Muxer,
  Mp4MuxerOptions,
  Mp4VideoTrackConfig,
  VideoColorPrimaries,
  VideoColorSpace,
  VideoColorSpaceInit,
  VideoDecoder,
  VideoDecoderConfig,
  VideoDecoderConfigOutput,
  VideoDecoderSupport,
  VideoEncoder,
  VideoEncoderConfig,
  VideoEncoderEncodeOptions,
  VideoEncoderSupport,
  VideoFrame,
  VideoFrameCopyToOptions,
  VideoFrameInit,
  VideoFrameRect,
  VideoMatrixCoefficients,
  VideoPixelFormat,
  VideoTransferCharacteristics,
  WebMAudioTrackConfig,
  WebMDemuxer,
  WebMDemuxerInit,
  WebMMuxer,
  WebMMuxerOptions,
  WebMVideoTrackConfig,
  // Hardware acceleration utilities
  get_available_hardware_accelerators,
  get_hardware_accelerators,
  get_preferred_hardware_accelerator,
  is_hardware_accelerator_available,
  reset_hardware_fallback_state,
};

#[cfg(test)]
mod tests {
  use std::sync::{Arc, Mutex};

  use napi::bindgen_prelude::{MaybeTypeTag, type_tag_from_ident};

  use super::*;

  #[derive(Clone, Default)]
  struct Log(Arc<Mutex<Vec<u8>>>);

  impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
      self.0.lock().unwrap().extend_from_slice(bytes);
      Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
      Ok(())
    }
  }

  /// What is logged at info level and above while `run` runs.
  fn log_of(run: impl FnOnce()) -> String {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
      .with_max_level(tracing::Level::INFO)
      .with_writer(move || writer.clone())
      .finish();
    tracing::subscriber::with_default(subscriber, run);
    String::from_utf8(log.0.lock().unwrap().clone()).unwrap()
  }

  #[test]
  fn looking_for_hardware_is_silent() {
    unsafe {
      ffi::avutil::av_log_set_callback(Some(ffmpeg_log_callback));
    }
    // Hardware of another platform is missing everywhere.
    let missing = if cfg!(target_os = "macos") {
      ffi::AVHWDeviceType::Cuda
    } else {
      ffi::AVHWDeviceType::Videotoolbox
    };
    let log = log_of(|| assert!(!codec::HwDeviceContext::is_available(missing)));
    assert_eq!(log, "");
    // A CUDA device that does not exist is an error of FFmpeg, unless nobody expects it to.
    let open = || {
      let mut device = std::ptr::null_mut();
      let result = unsafe {
        ffi::hwaccel::av_hwdevice_ctx_create(
          &mut device,
          ffi::AVHWDeviceType::Cuda.as_raw(),
          c"99".as_ptr(),
          std::ptr::null_mut(),
          0,
        )
      };
      assert!(result < 0);
    };
    let next_type = |previous| unsafe { ffi::hwaccel::av_hwdevice_iterate_types(previous) };
    let mut types =
      std::iter::successors(Some(next_type(0)), |previous| Some(next_type(*previous)))
        .take_while(|device_type| *device_type != 0);
    let built = types.any(|device_type| device_type == ffi::AVHWDeviceType::Cuda.as_raw());
    assert_eq!(log_of(open).contains("ERROR ffmpeg"), built);
    let quiet = log_of(|| {
      let _quiet = ffi::log::QuietLog::start();
      open();
    });
    assert_eq!(quiet, "");
  }

  /// The tag that objects of the class must have. Only the napi8 feature of napi-rs checks tags, and
  /// without it this does not compile.
  fn tag<T: MaybeTypeTag>() -> (u64, u64) {
    let tag = T::type_tag();
    (tag.lower, tag.upper)
  }

  /// Two releases in one process lay out their objects differently, so each has its own tags.
  /// build.ts gives the crate the version of the package.
  #[test]
  fn type_tags_contain_the_version_of_the_package() {
    let package = include_str!("../package.json");
    let (_, version) = package.split_once("\"version\": \"").unwrap();
    let (version, _) = version.split_once('"').unwrap();
    let class = "webcodecs_node::webcodecs::video_frame::VideoFrame";
    let expected = type_tag_from_ident(&format!("webcodecs-node@{version}::{class}"));
    assert_eq!(tag::<VideoFrame>(), (expected.lower, expected.upper));
  }

  /// The functions of a source file that JS calls and that do not catch panics
  fn functions_without_catch(source: &str) -> impl Iterator<Item = &str> {
    source.split("#[napi").skip(1).filter_map(|rest| {
      let end = match rest.as_bytes()[0] {
        b']' => 0,
        b'(' => rest.find(")]")?,
        _ => return None,
      };
      let (arguments, item) = rest.split_at(end);
      let item = item
        .lines()
        .skip(1)
        .map(str::trim)
        .find(|line| !line.starts_with("//") && !line.starts_with("#["))?;
      // napi-rs has no `catch_unwind` for the hook that runs while the module loads.
      let catches = arguments.contains("catch_unwind") || arguments.contains("module_exports");
      (item.contains("fn ") && !catches).then_some(item)
    })
  }

  /// Without `catch_unwind` a panic ends the process: it cannot unwind into JS.
  #[test]
  fn every_function_that_js_calls_catches_panics() {
    let mut directories = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/src").into()];
    let mut missing = Vec::new();
    while let Some(directory) = directories.pop() {
      for entry in std::fs::read_dir::<std::path::PathBuf>(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
          directories.push(path);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
          let source = std::fs::read_to_string(&path).unwrap();
          let functions = functions_without_catch(&source);
          missing.extend(functions.map(|function| format!("{}: {function}", path.display())));
        }
      }
    }
    assert!(missing.is_empty(), "add catch_unwind to {missing:#?}");
  }
}
