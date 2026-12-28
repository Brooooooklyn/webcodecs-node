#![deny(clippy::all)]

//! WebCodecs API implementation for Node.js
//!
//! This crate provides a spec-compliant implementation of the WebCodecs API
//! using FFmpeg for video encoding/decoding.

// FFmpeg C bindings (hand-written, no bindgen)
mod ffi;

// Safe codec wrappers (RAII)
mod codec;

// WebCodecs API surface (NAPI classes)
mod webcodecs;

use napi_derive::module_init;
use std::io::Write;
use std::os::raw::{c_char, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// FFmpeg log callback that redirects to tracing.
///
/// Invoked by the C trampoline in `src/ffi/accessors.c`, which filters by
/// `av_log_get_level()` and formats the real C `va_list` via `av_log_format_line2`.
///
/// Log messages are filtered by the `ffmpeg` target, so users can control
/// FFmpeg logging independently via tracing subscriber configuration.
unsafe extern "C" fn ffmpeg_log_callback(level: c_int, msg: *const c_char, len: usize) {
  let _ = catch_unwind(AssertUnwindSafe(|| {
    if msg.is_null() || len == 0 {
      return;
    }
    // SAFETY: `ff_av_log_trampoline` passes a valid stack buffer of `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(msg.cast::<u8>(), len) };
    let msg = String::from_utf8_lossy(bytes);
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
  }));
}

/// Module initialization - called when the native module is loaded
#[module_init]
fn init() {
  use tracing_subscriber::filter::Targets;
  use tracing_subscriber::prelude::*;
  use tracing_subscriber::util::SubscriberInitExt;

  // `WEBCODECS_LOG= node app.js` turns the log off, but an empty filter is `error`.
  let value = std::env::var_os("WEBCODECS_LOG").filter(|value| !value.is_empty());
  // `Targets` works without the `regex` feature.
  // <https://github.com/tokio-rs/tracing/issues/1436#issuecomment-918528013>
  let targets = value.map_or_else(Targets::new, |value| {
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
  // The finest level that the filter lets through, so that FFmpeg formats nothing for nobody.
  let ffmpeg_level = if targets.would_enable("ffmpeg", &tracing::Level::TRACE) {
    ffi::avutil::log_level::TRACE
  } else if targets.would_enable("ffmpeg", &tracing::Level::DEBUG) {
    ffi::avutil::log_level::VERBOSE
  } else {
    ffi::avutil::log_level::INFO
  };
  unsafe {
    ffi::avutil::av_log_set_level(ffmpeg_level);
    ffi::accessors::ff_set_log_callback(Some(ffmpeg_log_callback));
  }
  // stdout belongs to the application, which may write media to it.
  let log = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
  let _ = tracing_subscriber::registry()
    .with(targets)
    .with(log)
    .try_init();
}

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
      ffi::accessors::ff_set_log_callback(Some(ffmpeg_log_callback));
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
    assert_eq!(
      tag::<webcodecs::VideoFrame>(),
      (expected.lower, expected.upper)
    );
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

  /// The path and the text of each source file
  fn sources() -> Vec<(std::path::PathBuf, String)> {
    let mut directories = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/src").into()];
    let mut sources = Vec::new();
    while let Some(directory) = directories.pop() {
      for entry in std::fs::read_dir::<std::path::PathBuf>(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
          directories.push(path);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
          let source = std::fs::read_to_string(&path).unwrap();
          sources.push((path, source));
        }
      }
    }
    sources
  }

  /// Without `catch_unwind` a panic ends the process: it cannot unwind into JS.
  #[test]
  fn every_function_that_js_calls_catches_panics() {
    let mut missing = Vec::new();
    for (path, source) in &sources() {
      let functions = functions_without_catch(source);
      missing.extend(functions.map(|function| format!("{}: {function}", path.display())));
    }
    assert!(missing.is_empty(), "add catch_unwind to {missing:#?}");
  }

  #[test]
  fn ffmpeg_log_callback_handles_edge_inputs_without_unwinding() {
    let output = log_of(|| unsafe {
      ffmpeg_log_callback(ffi::avutil::log_level::ERROR, std::ptr::null(), 5);
      ffmpeg_log_callback(ffi::avutil::log_level::ERROR, c"   \n".as_ptr(), 4);
      let line = b"hello from ffmpeg\n";
      ffmpeg_log_callback(
        ffi::avutil::log_level::WARNING,
        line.as_ptr().cast(),
        line.len(),
      );
      let _quiet = ffi::log::QuietLog::start();
      ffmpeg_log_callback(
        ffi::avutil::log_level::ERROR,
        line.as_ptr().cast(),
        line.len(),
      );
    });
    assert!(output.contains("WARN ffmpeg"));
    assert!(output.contains("hello from ffmpeg"));
    assert!(!output.contains("ERROR ffmpeg"));
  }

  /// These functions of napi-rs leak what they get when a worker is terminated. The memory of the
  /// buffers can also be freed too early (`new_array_buffer()`).
  #[test]
  fn unsafe_functions_of_napi_are_not_used() {
    let instead = [
      (
        concat!(".create_function_from_", "closure"),
        "closure::function()",
      ),
      (
        concat!("Uint8Array", "::new("),
        "buffer_source::NewUint8Array",
      ),
      (
        concat!("Uint16Array", "::new("),
        "buffer_source::uint16_array_of()",
      ),
      (
        concat!("ArrayBuffer", "::from_data("),
        "buffer_source::new_array_buffer()",
      ),
    ];
    for (path, source) in &sources() {
      for (function, instead) in instead {
        assert!(!source.contains(function), "use {instead} in {path:?}");
      }
    }
  }
}
