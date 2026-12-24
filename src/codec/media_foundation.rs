//! Keeps the encoders of Media Foundation on Windows from taking the platform away from each other.
//!
//! `MFStartup()` and `CoInitializeEx()` count, and their counterparts have to be called as often.
//! FFmpeg's `mfenc.c` gives one of each too many back when the machine has no encoder for a codec: in
//! `ff_instantiate_mf()` and again in `mf_close()`. The count of Media Foundation is that of the
//! process, so this shuts it down below an encoder on another thread, which then waits for ever.

use super::{CodecContext, CodecError, CodecResult};
use crate::ffi::error::AVERROR_ENOSYS;

/// Open an encoder of Media Foundation.
pub fn open(context: &mut CodecContext) -> CodecResult<()> {
  let platform = platform::Reference::take();
  let result = context.open();
  if let Err(CodecError::Ffmpeg(error)) = &result
    && error.code == AVERROR_ENOSYS
    && let Some(platform) = platform
  {
    platform.was_given_back();
  }
  result
}

#[cfg(windows)]
mod platform {
  use std::ffi::{c_char, c_void};
  use std::marker::PhantomData;
  use std::ptr;
  use std::sync::OnceLock;

  type HResult = i32;

  const COINIT_MULTITHREADED: u32 = 0;
  const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
  /// `MF_SDK_VERSION << 16 | MF_API_VERSION`
  const MF_VERSION: u32 = 0x0002_0070;
  const MFSTARTUP_FULL: u32 = 0;

  #[link(name = "ole32")]
  unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, model: u32) -> HResult;
    fn CoUninitialize();
  }

  #[link(name = "kernel32")]
  unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
  }

  #[derive(Clone, Copy)]
  struct Functions {
    startup: unsafe extern "system" fn(version: u32, flags: u32) -> HResult,
    shutdown: unsafe extern "system" fn() -> HResult,
  }

  /// `None` on the editions of Windows that come without Media Foundation. The library is never
  /// unloaded.
  fn functions() -> Option<Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    *FUNCTIONS.get_or_init(|| {
      let name: Vec<u16> = "mfplat.dll\0".encode_utf16().collect();
      // SAFETY: both names end with a zero, and the types are those of mfapi.h
      unsafe {
        let library = LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
          return None;
        }
        let startup = GetProcAddress(library, c"MFStartup".as_ptr());
        let shutdown = GetProcAddress(library, c"MFShutdown".as_ptr());
        if startup.is_null() || shutdown.is_null() {
          return None;
        }
        Some(Functions {
          startup: std::mem::transmute::<
            *mut c_void,
            unsafe extern "system" fn(u32, u32) -> HResult,
          >(startup),
          shutdown: std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> HResult>(
            shutdown,
          ),
        })
      }
    })
  }

  /// One count of COM on this thread and one of Media Foundation, given back when it is dropped
  pub struct Reference {
    functions: Functions,
    /// COM counts for each thread.
    _not_send: PhantomData<*const ()>,
  }

  impl Reference {
    pub fn take() -> Option<Self> {
      let functions = functions()?;
      // SAFETY: every count that is taken here is given back once, in `drop` or right below
      unsafe {
        if CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) < 0 {
          return None;
        }
        if (functions.startup)(MF_VERSION, MFSTARTUP_FULL) < 0 {
          CoUninitialize();
          return None;
        }
      }
      Some(Self {
        functions,
        _not_send: PhantomData,
      })
    }

    /// FFmpeg did it. If a later version does not, the platform stays up, which costs a few idle
    /// threads.
    pub fn was_given_back(self) {
      std::mem::forget(self);
    }
  }

  impl Drop for Reference {
    fn drop(&mut self) {
      // SAFETY: `take` has taken both on this thread
      unsafe {
        (self.functions.shutdown)();
        CoUninitialize();
      }
    }
  }
}

#[cfg(not(windows))]
mod platform {
  /// There is no Media Foundation.
  pub struct Reference;

  impl Reference {
    pub fn take() -> Option<Self> {
      None
    }

    pub fn was_given_back(self) {}
  }
}
