//! Byte sources and sinks behind FFmpeg's custom I/O (see `avio_context`).
//!
//! FFmpeg never opens anything itself: input comes from an owned buffer or an
//! already open file, output goes to a memory buffer or a streaming queue.

use super::avio_context::BUFFER_SIZE;
use parking_lot::Mutex;
use std::collections::{TryReserveError, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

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

/// The most that is kept of a pipe. The header of a film of some hours has about 20 MB.
const MAX_KEPT: usize = 64 << 20;

/// An input that can be read again from its start once, also when it is a pipe.
pub struct Rereadable<I> {
  input: I,
  /// The start of a pipe
  kept: Vec<u8>,
  position: u64,
  is_keeping: bool,
}

impl<I: InputStream> Rereadable<I> {
  pub fn new(input: I) -> Self {
    Self {
      is_keeping: !input.is_seekable(),
      input,
      kept: Vec::new(),
      position: 0,
    }
  }

  /// Go to the start. A pipe can do that once, and from then on it cannot seek.
  pub fn start_again(&mut self) -> io::Result<()> {
    if self.is_keeping {
      self.is_keeping = false;
      self.position = 0;
      return Ok(());
    }
    self.input.rewind()
  }
}

impl<I: InputStream> Read for Rereadable<I> {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    if !self.is_keeping && self.position >= self.kept.len() as u64 {
      self.kept = Vec::new();
      return self.input.read(buf);
    }
    while self.position >= self.kept.len() as u64 && self.kept.len() < MAX_KEPT {
      // FFmpeg can go back in a pipe by what it read at once
      let mut next = [0; BUFFER_SIZE];
      let count = self.input.read(&mut next)?;
      if count == 0 {
        break;
      }
      self.kept.extend(&next[..count]);
    }
    let count = read_at(&self.kept, self.position, buf);
    self.position += count as u64;
    Ok(count)
  }
}

impl<I: InputStream> Seek for Rereadable<I> {
  fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
    if !self.is_keeping {
      return self.input.seek(pos);
    }
    self.position = seek_position(pos, self.position, MAX_KEPT as u64)?;
    Ok(self.position)
  }
}

impl<I: InputStream> InputStream for Rereadable<I> {
  /// How much can be read at most, while the start of a pipe is kept
  fn size(&mut self) -> io::Result<u64> {
    if self.is_keeping {
      return Ok(MAX_KEPT as u64);
    }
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

/// The size of all blocks of a [`MemoryBuffer`] but the last one. glibc gives blocks back to the
/// system at once from this size on, smaller ones it may keep.
const BLOCK: usize = if cfg!(test) { 1 << 12 } else { 32 << 20 };

/// The bytes a muxer has written, and a position in them.
///
/// They are in blocks, so that a large file never takes its size twice of the memory of the computer:
/// not when it grows, and not when it goes to JS, which frees one block after the other.
///
/// Clones share the bytes but not the position: a muxer that moves its own
/// data (MP4 `faststart`) reads through a second one while it writes.
#[derive(Clone, Default)]
pub struct MemoryBuffer {
  blocks: Arc<Mutex<Vec<Vec<u8>>>>,
  position: u64,
}

fn length_of(blocks: &[Vec<u8>]) -> usize {
  let full = blocks.len().saturating_sub(1);
  full * BLOCK + blocks.last().map_or(0, Vec::len)
}

/// Appends zeros until there are `length` bytes
fn extend_to(blocks: &mut Vec<Vec<u8>>, length: usize) -> Result<(), TryReserveError> {
  extend_to_with(blocks, length, |block, additional| {
    block.try_reserve_exact(additional)
  })
}

fn extend_to_with(
  blocks: &mut Vec<Vec<u8>>,
  length: usize,
  mut reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
) -> Result<(), TryReserveError> {
  while length_of(blocks) < length {
    let missing = length - length_of(blocks);
    if blocks.last().is_none_or(|block| block.len() == BLOCK) {
      let filled = missing.min(BLOCK);
      // A small file has a small block. It grows to powers of two, and `BLOCK` is one.
      let capacity = if blocks.is_empty() {
        filled.next_power_of_two()
      } else {
        BLOCK
      };
      blocks.try_reserve(1)?;
      let mut block = Vec::new();
      reserve(&mut block, capacity)?;
      block.resize(filled, 0);
      blocks.push(block);
    } else {
      let is_first = blocks.len() == 1;
      if let Some(block) = blocks.last_mut() {
        let filled = (block.len() + missing).min(BLOCK);
        if filled > block.capacity() {
          let capacity = if is_first {
            filled.next_power_of_two()
          } else {
            BLOCK
          };
          reserve(block, capacity - block.len())?;
        }
        block.resize(filled, 0);
      }
    }
  }
  Ok(())
}

impl MemoryBuffer {
  pub fn new() -> Self {
    Self::default()
  }

  /// A second stream over the same bytes, at their start.
  pub fn reader(&self) -> Self {
    Self {
      blocks: Arc::clone(&self.blocks),
      position: 0,
    }
  }

  /// The number of bytes
  pub fn len(&self) -> usize {
    length_of(&self.blocks.lock())
  }

  /// Take the bytes, in blocks, and leave the buffer empty.
  pub fn take_blocks(&mut self) -> Vec<Vec<u8>> {
    self.position = 0;
    std::mem::take(&mut self.blocks.lock())
  }
}

/// Writes up to the end of a block at once
impl Write for MemoryBuffer {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    if buf.is_empty() {
      return Ok(0);
    }
    // An allocation failure must become an error, not abort the process.
    let too_large = || io::Error::from(io::ErrorKind::OutOfMemory);
    let start = usize::try_from(self.position).map_err(|_| too_large())?;
    let offset = start % BLOCK;
    let count = buf.len().min(BLOCK - offset);
    let end = start.checked_add(count).ok_or_else(too_large)?;
    let mut blocks = self.blocks.lock();
    extend_to(&mut blocks, end).map_err(|_| too_large())?;
    blocks[start / BLOCK][offset..offset + count].copy_from_slice(&buf[..count]);
    self.position = end as u64;
    Ok(count)
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

/// Reads up to the end of a block at once
impl Read for MemoryBuffer {
  fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
    let index = usize::try_from(self.position / BLOCK as u64).unwrap_or(usize::MAX);
    let blocks = self.blocks.lock();
    let block = blocks.get(index).map_or(&[][..], Vec::as_slice);
    let count = read_at(block, self.position % BLOCK as u64, buf);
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
    Ok(self.len() as u64)
  }
}

// ============================================================================
// Streaming output
// ============================================================================

/// The size of all blocks of a [`StreamingBuffer`] but the last one
const STREAMING_BLOCK: usize = if cfg!(test) { 8 } else { 1 << 20 };

/// What was written and not read
#[derive(Default)]
struct StreamingState {
  /// They go as they are read, so that a reader that was slow once does not cost memory for ever.
  blocks: VecDeque<Vec<u8>>,
  /// How much of the first block was read
  read: usize,
  /// The bytes that are left
  length: usize,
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
      state: Arc::default(),
      chunk_size: chunk_size.max(1),
    }
  }

  /// Signal that no more data will be written.
  pub fn finish(&self) {
    self.state.lock().finished = true;
  }

  /// The bytes that nobody read
  pub fn len(&self) -> usize {
    self.state.lock().length
  }

  /// The size of the next chunk: `None` when there is no data yet, 0 when everything was read after
  /// `finish`.
  pub fn next_chunk(&self) -> Option<usize> {
    let state = self.state.lock();
    (state.length > 0 || state.finished).then(|| state.length.min(self.chunk_size))
  }

  /// Take as many bytes as `chunk` has. There must be so many.
  pub fn read_exact(&self, chunk: &mut [u8]) {
    let mut state = self.state.lock();
    state.length -= chunk.len();
    let mut rest = chunk;
    while !rest.is_empty() {
      let unread = &state.blocks[0][state.read..];
      let count = unread.len().min(rest.len());
      let (now, later) = rest.split_at_mut(count);
      now.copy_from_slice(&unread[..count]);
      rest = later;
      state.read += count;
      if state.read == state.blocks[0].len() {
        state.blocks.pop_front();
        state.read = 0;
      }
    }
  }

  /// Whether everything was written and read.
  pub fn is_eof(&self) -> bool {
    self.next_chunk() == Some(0)
  }
}

/// Writes up to the end of a block at once
impl Write for StreamingBuffer {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    if buf.is_empty() {
      return Ok(0);
    }
    let too_large = |_| io::Error::from(io::ErrorKind::OutOfMemory);
    let state = &mut *self.state.lock();
    let last = state.blocks.back_mut();
    let count = match last.filter(|block| block.len() < STREAMING_BLOCK) {
      Some(block) => {
        let count = buf.len().min(STREAMING_BLOCK - block.len());
        block.try_reserve(count).map_err(too_large)?;
        block.extend_from_slice(&buf[..count]);
        count
      }
      None => {
        let count = buf.len().min(STREAMING_BLOCK);
        let mut block = Vec::new();
        block.try_reserve(count).map_err(too_large)?;
        block.extend_from_slice(&buf[..count]);
        state.blocks.try_reserve(1).map_err(too_large)?;
        state.blocks.push_back(block);
        count
      }
    };
    state.length += count;
    Ok(count)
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
    assert_eq!(buffer.take_blocks().concat(), b"AABB\0\0C");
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
  fn memory_buffer_is_the_same_as_a_vec_at_any_size() {
    let bytes: Vec<u8> = (0..3 * BLOCK + 100).map(|i| (i % 251) as u8).collect();
    for step in [1000, BLOCK / 2 + 1, BLOCK, bytes.len()] {
      let mut buffer = MemoryBuffer::new();
      for part in bytes.chunks(step) {
        buffer.write_all(part).unwrap();
      }
      assert_eq!(buffer.size().unwrap(), bytes.len() as u64);
      // Over the end of a block, and past the end of the file
      for at in [BLOCK - 2, bytes.len() - 2, bytes.len() + 2 * BLOCK] {
        buffer.seek(SeekFrom::Start(at as u64)).unwrap();
        buffer.write_all(b"1234").unwrap();
      }
      let mut expected = bytes.clone();
      expected[BLOCK - 2..BLOCK + 2].copy_from_slice(b"1234");
      expected.truncate(bytes.len() - 2);
      expected.extend(b"1234");
      expected.resize(bytes.len() + 2 * BLOCK, 0);
      expected.extend(b"1234");
      let mut read = Vec::new();
      buffer.reader().read_to_end(&mut read).unwrap();
      assert!(read == expected, "step {step}");
      let blocks = buffer.take_blocks();
      assert!(blocks.iter().all(|block| block.capacity() <= BLOCK));
      assert!(blocks.concat() == expected, "step {step}");
    }
  }

  #[test]
  fn extend_to_leaves_no_empty_block_after_oom() {
    let oom = || Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err();
    let mut blocks = Vec::new();
    // OOM on the first block leaves blocks empty
    assert!(extend_to_with(&mut blocks, 16, |_, _| Err(oom())).is_err());
    assert!(blocks.is_empty());
    assert_eq!(length_of(&blocks), 0);

    // Retry succeeds up to a full block
    extend_to(&mut blocks, BLOCK).unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(length_of(&blocks), BLOCK);

    // OOM on the second block must not leave a 0-len trailing Vec that corrupts length_of()
    assert!(extend_to_with(&mut blocks, BLOCK + 100, |_, _| Err(oom())).is_err());
    assert_eq!(blocks.len(), 1);
    assert_eq!(length_of(&blocks), BLOCK);
    assert!(blocks.iter().all(|block| !block.is_empty()));

    // Retrying after OOM produces exact length and valid blocks
    extend_to(&mut blocks, BLOCK + 100).unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(length_of(&blocks), BLOCK + 100);
    assert_eq!(blocks[1].len(), 100);
  }

  /// A pipe that never has more than some bytes
  struct Pipe(io::Cursor<Vec<u8>>);

  impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
      let count = buf.len().min(7);
      self.0.read(&mut buf[..count])
    }
  }

  impl Seek for Pipe {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
      Err(io::ErrorKind::NotSeekable.into())
    }
  }

  impl InputStream for Pipe {
    fn size(&mut self) -> io::Result<u64> {
      Err(io::ErrorKind::NotSeekable.into())
    }

    fn is_seekable(&self) -> bool {
      false
    }
  }

  #[test]
  fn the_start_of_a_pipe_can_be_read_twice() {
    let bytes: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
    let mut input = Rereadable::new(Pipe(io::Cursor::new(bytes.clone())));
    assert!(!input.is_seekable());
    let mut four = [0; 4];
    for start in [0, 300, 20, 900] {
      input.seek(SeekFrom::Start(start)).unwrap();
      input.read_exact(&mut four).unwrap();
      assert_eq!(four, bytes[start as usize..][..4]);
    }
    // Only as much as was asked for was read, in case that no more comes
    assert_eq!(input.kept.len(), 910);
    input.seek(SeekFrom::Start(5000)).unwrap();
    assert_eq!(input.read(&mut four).unwrap(), 0);
    input.start_again().unwrap();
    assert!(input.seek(SeekFrom::Start(0)).is_err());
    let mut read = Vec::new();
    input.read_to_end(&mut read).unwrap();
    assert_eq!(read, bytes);
    assert_eq!(input.kept.capacity(), 0);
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

  fn next_chunk(buffer: &StreamingBuffer) -> Option<Vec<u8>> {
    let mut chunk = vec![0; buffer.next_chunk()?];
    buffer.read_exact(&mut chunk);
    Some(chunk)
  }

  #[test]
  fn streaming_buffer_reads_chunks_until_eof() {
    let mut buffer = StreamingBuffer::new(8);
    assert_eq!(next_chunk(&buffer), None);
    buffer.write_all(b"123456789ABC").unwrap();
    assert_eq!(buffer.len(), 12);
    assert_eq!(next_chunk(&buffer).unwrap(), b"12345678");
    buffer.finish();
    assert!(!buffer.is_eof());
    assert_eq!(next_chunk(&buffer).unwrap(), b"9ABC");
    assert!(buffer.is_eof());
    assert_eq!(next_chunk(&buffer), Some(Vec::new()));
  }

  #[test]
  fn streaming_buffer_keeps_only_what_was_not_read() {
    let bytes: Vec<u8> = (0..10 * STREAMING_BLOCK).map(|i| i as u8).collect();
    for step in [1, 3, STREAMING_BLOCK, bytes.len()] {
      let mut buffer = StreamingBuffer::new(5);
      let mut read = Vec::new();
      for part in bytes.chunks(step) {
        buffer.write_all(part).unwrap();
        // A reader that is slower than the muxer
        read.extend(next_chunk(&buffer).unwrap_or_default());
      }
      while let Some(chunk) = next_chunk(&buffer) {
        read.extend(chunk);
        let state = buffer.state.lock();
        assert!(state.blocks.len() <= state.length.div_ceil(STREAMING_BLOCK) + 1);
      }
      assert!(read == bytes, "step {step}");
      assert!(buffer.state.lock().blocks.is_empty());
    }
  }
}
