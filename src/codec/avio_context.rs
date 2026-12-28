//! FFmpeg AVIOContext over the byte sources and sinks of `io_buffer`.

use super::io_buffer::{InputStream, MemoryBuffer, StreamingBuffer};
use crate::ffi::AVDictionary;
use crate::ffi::accessors::{
  fffio_free, fffio_get_error, fffio_get_opaque, fffio_is_at_end, fffio_set_seekable, fffmt_get_pb,
  fffmt_set_io_callbacks,
};
use crate::ffi::avformat::{
  AVFormatContext, AVIOContext, avio_alloc_context, avio_flag, avio_flush, seek_whence,
};
use crate::ffi::avutil::{av_free, av_malloc};
use crate::ffi::error::{AVERROR_EINVAL, AVERROR_ENOMEM, AVERROR_EOF};
use std::ffi::CStr;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr::{self, NonNull};

/// Size of FFmpeg's buffer in front of the callbacks (32KB)
pub const BUFFER_SIZE: usize = 32 * 1024;

const AVIO_SEEKABLE_NORMAL: c_int = 1;

const AVERROR_EIO: c_int = -5;
const AVERROR_EACCES: c_int = -13;

/// What an AVIOContext reads or writes.
enum IoTarget {
  Input(Input),
  Memory(MemoryBuffer),
  Streaming(StreamingBuffer),
}

struct Input {
  stream: Box<dyn InputStream>,
  /// Where `stream` reads to. FFmpeg's own buffer may not be initialized, and
  /// has to stay as it is at the end of the file: FFmpeg seeks back in it.
  buffer: Box<[u8]>,
  /// How many bytes `stream` has given
  bytes_read: u64,
}

/// An AVIOContext and the target behind it.
pub struct CustomIOContext {
  ptr: NonNull<AVIOContext>,
  /// Owned; the AVIOContext's opaque pointer points to it too.
  target: NonNull<IoTarget>,
}

impl CustomIOContext {
  /// Read from `input`.
  pub fn reader(input: impl InputStream + 'static) -> Result<Self, &'static str> {
    let seekable = input.is_seekable();
    let input = Input {
      stream: Box::new(input),
      buffer: vec![0; 2 * BUFFER_SIZE].into(),
      bytes_read: 0,
    };
    Self::new(IoTarget::Input(input), false, seekable)
  }

  /// Write to memory. The muxer can seek back.
  pub fn memory_writer() -> Result<Self, &'static str> {
    Self::new(IoTarget::Memory(MemoryBuffer::new()), true, true)
  }

  /// Write to a queue that is read while the muxer still writes.
  pub fn streaming_writer(chunk_size: usize) -> Result<Self, &'static str> {
    let target = IoTarget::Streaming(StreamingBuffer::new(chunk_size));
    Self::new(target, true, false)
  }

  fn new(target: IoTarget, write: bool, seekable: bool) -> Result<Self, &'static str> {
    let buffer = unsafe { av_malloc(BUFFER_SIZE) } as *mut u8;
    if buffer.is_null() {
      return Err("AVIO buffer");
    }
    let target = Box::into_raw(Box::new(target));
    let ptr = unsafe {
      avio_alloc_context(
        buffer,
        BUFFER_SIZE as c_int,
        c_int::from(write),
        target.cast(),
        (!write).then_some(read_callback as _),
        write.then_some(write_callback as _),
        seekable.then_some(seek_callback as _),
      )
    };
    let Some(ptr) = NonNull::new(ptr) else {
      unsafe {
        av_free(buffer.cast());
        drop(Box::from_raw(target));
      }
      return Err("AVIOContext");
    };
    let seekable = if seekable { AVIO_SEEKABLE_NORMAL } else { 0 };
    unsafe { fffio_set_seekable(ptr.as_ptr(), seekable) };
    // SAFETY: Box::into_raw never returns null
    let target = unsafe { NonNull::new_unchecked(target) };
    Ok(Self { ptr, target })
  }

  /// The AVIOContext, valid while `self` lives.
  pub fn as_ptr(&self) -> *mut AVIOContext {
    self.ptr.as_ptr()
  }

  /// The error that a read or write met, which FFmpeg may have reported as a
  /// plain end of file.
  pub fn error(&self) -> Option<c_int> {
    let code = unsafe { fffio_get_error(self.as_ptr()) };
    (code < 0 && code != AVERROR_EOF).then_some(code)
  }

  /// Whether a read met the end of the input. What came before it can still be in the buffer.
  pub fn is_at_end(&self) -> bool {
    unsafe { fffio_is_at_end(self.as_ptr()) != 0 }
  }

  /// How many bytes were read of the input so far, some of them again and again. 0 for an output.
  pub fn bytes_read(&mut self) -> u64 {
    match self.target() {
      IoTarget::Input(input) => input.bytes_read,
      _ => 0,
    }
  }

  /// Write what FFmpeg still buffers to the target.
  pub fn flush(&mut self) {
    unsafe { avio_flush(self.as_ptr()) };
  }

  fn target(&mut self) -> &mut IoTarget {
    // SAFETY: `self` owns the target, and FFmpeg only uses it inside a call
    // that was given the AVIOContext.
    unsafe { self.target.as_mut() }
  }

  /// The first bytes of the input, as far as it can be read again.
  pub fn input_head(&mut self) -> Option<Vec<u8>> {
    let IoTarget::Input(input) = self.target() else {
      return None;
    };
    let mut head = Vec::new();
    input.stream.rewind().ok()?;
    let read = input.stream.as_mut().take(16).read_to_end(&mut head);
    read.ok().map(|_| head)
  }

  /// How many bytes [`Self::take_memory`] has. 0 unless this writes to memory.
  pub fn memory_len(&mut self) -> usize {
    match self.target() {
      IoTarget::Memory(buffer) => buffer.len(),
      _ => 0,
    }
  }

  /// Take the written bytes, in blocks. `None` unless this writes to memory.
  pub fn take_memory(&mut self) -> Option<Vec<Vec<u8>>> {
    match self.target() {
      IoTarget::Memory(buffer) => Some(buffer.take_blocks()),
      _ => None,
    }
  }

  /// The queue. `None` unless this writes to one.
  pub fn streaming_buffer(&mut self) -> Option<StreamingBuffer> {
    match self.target() {
      IoTarget::Streaming(buffer) => Some(buffer.clone()),
      _ => None,
    }
  }

  /// Hand the AVIOContext to FFmpeg, which gives it back to `close_stream`.
  fn into_raw(self) -> *mut AVIOContext {
    std::mem::ManuallyDrop::new(self).as_ptr()
  }

  /// # Safety
  /// `ptr` must come from `into_raw`, once.
  unsafe fn from_raw(ptr: NonNull<AVIOContext>) -> Option<Self> {
    let target = NonNull::new(unsafe { fffio_get_opaque(ptr.as_ptr()) }.cast())?;
    Some(Self { ptr, target })
  }
}

impl Drop for CustomIOContext {
  fn drop(&mut self) {
    let mut ptr = self.ptr.as_ptr();
    unsafe {
      fffio_free(&mut ptr);
      drop(Box::from_raw(self.target.as_ptr()));
    }
  }
}

/// Make `ctx` open no file or URL by itself, whatever the media names.
///
/// The one thing it may open is its own output, for reading: the MP4 muxer
/// moves its data that way to make room for the `moov` atom.
///
/// # Safety
/// `ctx` must be a valid format context.
pub unsafe fn restrict_io(ctx: *mut AVFormatContext) {
  unsafe { fffmt_set_io_callbacks(ctx, open_stream, close_stream) };
}

unsafe extern "C" fn open_stream(
  ctx: *mut AVFormatContext,
  pb: *mut *mut AVIOContext,
  url: *const c_char,
  flags: c_int,
  _options: *mut *mut AVDictionary,
) -> c_int {
  let own_url = url.is_null() || unsafe { *url } == 0;
  let own = unsafe { fffmt_get_pb(ctx) };
  if own_url && flags == avio_flag::READ && !own.is_null() {
    // SAFETY: every format context of this crate has an AVIOContext made by
    // `CustomIOContext::new`, whose opaque pointer is an IoTarget.
    let target = unsafe { fffio_get_opaque(own).cast::<IoTarget>().as_ref() };
    if let Some(IoTarget::Memory(buffer)) = target {
      return match CustomIOContext::reader(buffer.reader()) {
        Ok(reader) => {
          unsafe { *pb = reader.into_raw() };
          0
        }
        Err(_) => AVERROR_ENOMEM,
      };
    }
  }
  if !own_url {
    let url = unsafe { CStr::from_ptr(url) };
    tracing::warn!(target: "webcodecs", "Refused to open {url:?}, which the media refers to");
  }
  AVERROR_EACCES
}

unsafe extern "C" fn close_stream(_ctx: *mut AVFormatContext, pb: *mut AVIOContext) -> c_int {
  // SAFETY: FFmpeg only closes what `open_stream` opened
  drop(NonNull::new(pb).and_then(|pb| unsafe { CustomIOContext::from_raw(pb) }));
  0
}

/// The AVERROR code for `error`.
fn error_code(error: &io::Error) -> c_int {
  match error.kind() {
    ErrorKind::OutOfMemory => AVERROR_ENOMEM,
    ErrorKind::InvalidInput => AVERROR_EINVAL,
    // Windows codes are not errno values
    _ if cfg!(unix) => error.raw_os_error().map_or(AVERROR_EIO, |code| -code),
    _ => AVERROR_EIO,
  }
}

unsafe extern "C" fn read_callback(opaque: *mut c_void, buf: *mut u8, buf_size: c_int) -> c_int {
  // SAFETY: opaque is the IoTarget that `CustomIOContext::new` set
  let target = unsafe { opaque.cast::<IoTarget>().as_mut() };
  let (Some(IoTarget::Input(input)), Ok(len @ 1..)) = (target, usize::try_from(buf_size)) else {
    return AVERROR_EINVAL;
  };
  let Input {
    stream,
    buffer,
    bytes_read,
  } = input;
  let len = len.min(buffer.len());
  loop {
    match stream.read(&mut buffer[..len]) {
      Ok(0) => return AVERROR_EOF,
      Ok(count) => {
        *bytes_read += count as u64;
        // SAFETY: FFmpeg gives a buffer of buf_size bytes, and count <= len
        unsafe { ptr::copy_nonoverlapping(buffer.as_ptr(), buf, count.min(len)) };
        return count.min(len) as c_int;
      }
      Err(error) if error.kind() == ErrorKind::Interrupted => {}
      Err(error) => return error_code(&error),
    }
  }
}

unsafe extern "C" fn write_callback(opaque: *mut c_void, buf: *const u8, buf_size: c_int) -> c_int {
  // SAFETY: opaque is the IoTarget that `CustomIOContext::new` set
  let target = unsafe { opaque.cast::<IoTarget>().as_mut() };
  let (Some(target), Ok(len @ 1..)) = (target, usize::try_from(buf_size)) else {
    return AVERROR_EINVAL;
  };
  // SAFETY: FFmpeg gives buf_size initialized bytes
  let data = unsafe { std::slice::from_raw_parts(buf, len) };
  let result = match target {
    IoTarget::Memory(buffer) => buffer.write_all(data),
    IoTarget::Streaming(buffer) => buffer.write_all(data),
    IoTarget::Input(_) => return AVERROR_EINVAL,
  };
  result.map_or_else(|error| error_code(&error), |()| buf_size)
}

unsafe extern "C" fn seek_callback(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
  // SAFETY: opaque is the IoTarget that `CustomIOContext::new` set
  let stream: &mut dyn InputStream = match unsafe { opaque.cast::<IoTarget>().as_mut() } {
    Some(IoTarget::Input(input)) => input.stream.as_mut(),
    Some(IoTarget::Memory(buffer)) => buffer,
    _ => return AVERROR_EINVAL.into(),
  };
  let result = match whence & !seek_whence::AVSEEK_FORCE {
    seek_whence::AVSEEK_SIZE => stream.size(),
    seek_whence::SEEK_SET => match u64::try_from(offset) {
      Ok(offset) => stream.seek(SeekFrom::Start(offset)),
      Err(_) => return AVERROR_EINVAL.into(),
    },
    seek_whence::SEEK_CUR => stream.seek(SeekFrom::Current(offset)),
    seek_whence::SEEK_END => stream.seek(SeekFrom::End(offset)),
    _ => return AVERROR_EINVAL.into(),
  };
  result.map_or_else(
    |error| error_code(&error).into(),
    |position| i64::try_from(position).unwrap_or(AVERROR_EINVAL.into()),
  )
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::io_buffer::BufferInput;
  use crate::ffi::avformat::{avformat_alloc_context, avformat_free_context};

  #[test]
  fn callbacks_check_their_arguments() {
    let mut io = CustomIOContext::reader(BufferInput::new(vec![1, 2, 3])).unwrap();
    let opaque = (io.target() as *mut IoTarget).cast();
    let mut buf = [0; 8];
    unsafe {
      assert_eq!(read_callback(opaque, buf.as_mut_ptr(), 0), AVERROR_EINVAL);
      assert_eq!(read_callback(opaque, buf.as_mut_ptr(), 8), 3);
      assert_eq!(read_callback(opaque, buf.as_mut_ptr(), 8), AVERROR_EOF);
      // FFmpeg still seeks back in it
      assert_eq!(buf[..3], [1, 2, 3]);
      assert_eq!(write_callback(opaque, buf.as_ptr(), 8), AVERROR_EINVAL);
      assert_eq!(seek_callback(opaque, 0, seek_whence::AVSEEK_SIZE), 3);
      assert_eq!(seek_callback(opaque, 1, seek_whence::SEEK_SET), 1);
      assert!(seek_callback(opaque, -1, seek_whence::SEEK_SET) < 0);
      assert!(seek_callback(opaque, i64::MAX, seek_whence::SEEK_END) < 0);
      assert_eq!(read_callback(opaque, buf.as_mut_ptr(), 1), 1);
    }
    assert_eq!(buf[0], 2);
  }

  #[test]
  fn restricted_context_opens_only_its_own_memory() {
    unsafe {
      let ctx = avformat_alloc_context();
      restrict_io(ctx);
      let mut pb = ptr::null_mut();
      let open = |url: &CStr, flags, pb: &mut *mut AVIOContext| {
        open_stream(ctx, pb, url.as_ptr(), flags, ptr::null_mut())
      };
      // no I/O of its own
      assert_eq!(open(c"", avio_flag::READ, &mut pb), AVERROR_EACCES);

      let input = CustomIOContext::reader(BufferInput::new(vec![0; 4])).unwrap();
      crate::ffi::accessors::fffmt_set_pb(ctx, input.as_ptr());
      assert_eq!(open(c"", avio_flag::READ, &mut pb), AVERROR_EACCES);
      assert_eq!(
        open(c"/etc/hostname", avio_flag::READ, &mut pb),
        AVERROR_EACCES
      );

      let memory = CustomIOContext::memory_writer().unwrap();
      crate::ffi::accessors::fffmt_set_pb(ctx, memory.as_ptr());
      assert_eq!(
        open(c"/etc/hostname", avio_flag::READ, &mut pb),
        AVERROR_EACCES
      );
      assert_eq!(open(c"", avio_flag::WRITE, &mut pb), AVERROR_EACCES);
      assert!(pb.is_null());
      assert_eq!(open(c"", avio_flag::READ, &mut pb), 0);
      assert_eq!(close_stream(ctx, pb), 0);

      crate::ffi::accessors::fffmt_set_pb(ctx, ptr::null_mut());
      avformat_free_context(ctx);
    }
  }
}
