//! Byte sources and sinks behind FFmpeg's custom I/O (see `avio_context`).
//!
//! FFmpeg never opens anything itself: input comes from an owned buffer or an
//! already open file, output goes to a memory buffer or a streaming queue.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Lock a buffer. A panic elsewhere cannot leave plain bytes half updated, so
/// a poisoned lock stays usable, and the FFmpeg callbacks never unwind.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The position that `pos` names in a stream of `len` bytes.
///
/// Containers carry 64-bit offsets that an attacker chooses, so every step is
/// checked. A position past the end is valid: a read there returns EOF.
fn seek_position(pos: SeekFrom, current: u64, len: u64) -> io::Result<u64> {
  match pos {
    SeekFrom::Start(offset) => Some(offset),
    SeekFrom::Current(offset) => current.checked_add_signed(offset),
    SeekFrom::End(offset) => len.checked_add_signed(offset),
  }
  .filter(|&position| i64::try_from(position).is_ok())
  .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))
}

/// Copy the bytes of `data` from `position` on into `buf`.
fn read_at(data: &[u8], position: u64, buf: &mut [u8]) -> usize {
  let start = usize::try_from(position).map_or(data.len(), |start| start.min(data.len()));
  let count = buf.len().min(data.len() - start);
  buf[..count].copy_from_slice(&data[start..start + count]);
  count
}

// ============================================================================
// Input
// ============================================================================

/// A byte stream that a demuxer reads.
pub trait InputStream: Read + Seek + Send {
  /// The total number of bytes.
  fn size(&mut self) -> io::Result<u64>;

  /// Whether `seek` and `size` work. A pipe has neither.
  fn is_seekable(&self) -> bool {
    true
  }
}

/// A buffer that a demuxer reads.
///
/// It must own its bytes: a pointer into a JS ArrayBuffer does not stay valid,
/// because JS can detach or resize it while the demuxer still reads it on a
/// worker thread.
pub struct BufferInput {
  data: Vec<u8>,
  position: u64,
}

impl BufferInput {
  pub fn new(data: Vec<u8>) -> Self {
    Self { data, position: 0 }
  }
}

impl Read for BufferInput {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    let count = read_at(&self.data, self.position, buf);
    self.position += count as u64;
    Ok(count)
  }
}

impl Seek for BufferInput {
  fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
    self.position = seek_position(pos, self.position, self.data.len() as u64)?;
    Ok(self.position)
  }
}

impl InputStream for BufferInput {
  fn size(&mut self) -> io::Result<u64> {
    Ok(self.data.len() as u64)
  }
}

/// An input whose reads fail once `is_cancelled` says so.
pub struct Cancellable<I, F> {
  input: I,
  is_cancelled: F,
}

impl<I, F: Fn() -> bool> Cancellable<I, F> {
  pub fn new(input: I, is_cancelled: F) -> Self {
    Self {
      input,
      is_cancelled,
    }
  }
}

impl<I: Read, F: Fn() -> bool> Read for Cancellable<I, F> {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    if (self.is_cancelled)() {
      return Err(io::Error::other("the reader is closed"));
    }
    self.input.read(buf)
  }
}

impl<I: Seek, F> Seek for Cancellable<I, F> {
  fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
    self.input.seek(pos)
  }
}

impl<I: InputStream, F: Fn() -> bool + Send> InputStream for Cancellable<I, F> {
  fn size(&mut self) -> io::Result<u64> {
    self.input.size()
  }

  fn is_seekable(&self) -> bool {
    self.input.is_seekable()
  }
}

/// A file that a demuxer reads.
///
/// The operating system opens it by name, so a path that looks like an FFmpeg
/// URL ("concat:", "subfile:", "http:") is only an odd file name.
pub struct FileInput {
  file: File,
  seekable: bool,
}

impl FileInput {
  pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
    let mut file = File::open(path)?;
    if file.metadata()?.is_dir() {
      return Err(io::Error::new(
        io::ErrorKind::IsADirectory,
        "Is a directory",
      ));
    }
    let seekable = file.stream_position().is_ok();
    Ok(Self { file, seekable })
  }
}

impl Read for FileInput {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    self.file.read(buf)
  }
}

impl Seek for FileInput {
  fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
    self.file.seek(pos)
  }
}

impl InputStream for FileInput {
  fn size(&mut self) -> io::Result<u64> {
    let len = self.file.metadata()?.len();
    if len > 0 {
      return Ok(len);
    }
    // A block device reports no length but can seek to its end.
    let position = self.file.stream_position()?;
    let end = self.file.seek(SeekFrom::End(0))?;
    self.file.seek(SeekFrom::Start(position))?;
    Ok(end)
  }

  fn is_seekable(&self) -> bool {
    self.seekable
  }
}

// ============================================================================
// Memory output
// ============================================================================

/// The bytes a muxer has written, and a position in them.
///
/// Clones share the bytes but not the position: a muxer that moves its own
/// data (MP4 `faststart`) reads through a second one while it writes.
#[derive(Clone, Default)]
pub struct MemoryBuffer {
  data: Arc<Mutex<Vec<u8>>>,
  position: u64,
}

impl MemoryBuffer {
  pub fn new() -> Self {
    Self::default()
  }

  /// A second stream over the same bytes, at their start.
  pub fn reader(&self) -> Self {
    Self {
      data: Arc::clone(&self.data),
      position: 0,
    }
  }

  /// Take the bytes and leave the buffer empty.
  pub fn take_bytes(&mut self) -> Vec<u8> {
    self.position = 0;
    std::mem::take(&mut lock(&self.data))
  }
}

impl Write for MemoryBuffer {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    let mut data = lock(&self.data);
    let too_large = || io::Error::from(io::ErrorKind::OutOfMemory);
    let start = usize::try_from(self.position).map_err(|_| too_large())?;
    let end = start.checked_add(buf.len()).ok_or_else(too_large)?;
    if end > data.len() {
      // An allocation failure must become an error, not abort the process.
      let additional = end - data.len();
      data.try_reserve(additional).map_err(|_| too_large())?;
      data.resize(end, 0);
    }
    data[start..end].copy_from_slice(buf);
    self.position = end as u64;
    Ok(buf.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

impl Read for MemoryBuffer {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    let count = read_at(&lock(&self.data), self.position, buf);
    self.position += count as u64;
    Ok(count)
  }
}

impl Seek for MemoryBuffer {
  fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
    let len = self.size()?;
    self.position = seek_position(pos, self.position, len)?;
    Ok(self.position)
  }
}

impl InputStream for MemoryBuffer {
  fn size(&mut self) -> io::Result<u64> {
    Ok(lock(&self.data).len() as u64)
  }
}

// ============================================================================
// Streaming output
// ============================================================================

struct StreamingState {
  buffer: VecDeque<u8>,
  finished: bool,
}

/// Growable queue between a muxer and JavaScript.
///
/// The muxer and `read()` run on the same thread, so a write never waits for
/// room: a full queue would never drain. Clones share the queue.
#[derive(Clone)]
pub struct StreamingBuffer {
  state: Arc<Mutex<StreamingState>>,
  /// The most bytes one read returns.
  chunk_size: usize,
}

impl StreamingBuffer {
  pub fn new(chunk_size: usize) -> Self {
    Self {
      state: Arc::new(Mutex::new(StreamingState {
        buffer: VecDeque::new(),
        finished: false,
      })),
      chunk_size: chunk_size.max(1),
    }
  }

  /// Signal that no more data will be written.
  pub fn finish(&self) {
    lock(&self.state).finished = true;
  }

  /// The next chunk: `None` when there is no data yet, an empty chunk when
  /// everything was read after `finish`.
  pub fn read_available(&self) -> Option<Vec<u8>> {
    let mut state = lock(&self.state);
    if state.buffer.is_empty() && !state.finished {
      return None;
    }
    let count = state.buffer.len().min(self.chunk_size);
    Some(state.buffer.drain(..count).collect())
  }

  /// Whether everything was written and read.
  pub fn is_eof(&self) -> bool {
    let state = lock(&self.state);
    state.finished && state.buffer.is_empty()
  }
}

impl Write for StreamingBuffer {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    let mut state = lock(&self.state);
    state
      .buffer
      .try_reserve(buf.len())
      .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    state.buffer.extend(buf);
    Ok(buf.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn memory_buffer_overwrites_and_fills_gaps() {
    let mut buffer = MemoryBuffer::new();
    buffer.write_all(b"AAAA").unwrap();
    buffer.seek(SeekFrom::Start(2)).unwrap();
    buffer.write_all(b"BB").unwrap();
    buffer.seek(SeekFrom::End(2)).unwrap();
    buffer.write_all(b"C").unwrap();
    assert_eq!(buffer.take_bytes(), b"AABB\0\0C");
    assert_eq!(buffer.size().unwrap(), 0);
    assert_eq!(buffer.stream_position().unwrap(), 0);
  }

  #[test]
  fn memory_buffer_reader_has_its_own_position() {
    let mut buffer = MemoryBuffer::new();
    buffer.write_all(b"0123").unwrap();
    let mut reader = buffer.reader();
    let mut two = [0; 2];
    reader.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"01");
    buffer.write_all(b"45").unwrap();
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"2345");
  }

  #[test]
  fn seek_rejects_positions_out_of_range() {
    let mut input = BufferInput::new(vec![1, 2, 3]);
    assert!(input.seek(SeekFrom::Current(-1)).is_err());
    assert!(input.seek(SeekFrom::End(-4)).is_err());
    assert!(input.seek(SeekFrom::Start(u64::MAX)).is_err());
    assert_eq!(
      input.seek(SeekFrom::Start(i64::MAX as u64)).unwrap(),
      i64::MAX as u64
    );
    assert!(input.seek(SeekFrom::Current(1)).is_err());
    assert_eq!(input.read(&mut [0; 4]).unwrap(), 0);
    // a failed seek keeps the position
    input.seek(SeekFrom::Start(1)).unwrap();
    assert!(input.seek(SeekFrom::Current(i64::MIN)).is_err());
    let mut rest = Vec::new();
    input.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, [2, 3]);
  }

  #[test]
  fn file_input_rejects_a_directory() {
    let error = FileInput::open(std::env::temp_dir()).err().unwrap();
    assert!(!error.to_string().is_empty());
  }

  #[test]
  fn streaming_buffer_reads_chunks_until_eof() {
    let mut buffer = StreamingBuffer::new(8);
    assert_eq!(buffer.read_available(), None);
    buffer.write_all(b"123456789ABC").unwrap();
    assert_eq!(buffer.read_available().unwrap(), b"12345678");
    buffer.finish();
    assert!(!buffer.is_eof());
    assert_eq!(buffer.read_available().unwrap(), b"9ABC");
    assert!(buffer.is_eof());
    assert_eq!(buffer.read_available(), Some(Vec::new()));
  }
}
