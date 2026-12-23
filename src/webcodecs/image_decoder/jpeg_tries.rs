//! When a decode() of a JPEG on an open stream tries the data so far

use super::failure::frame_failed;
use super::promises::clear_pending_exception;
use super::state::{ImageDecoderInner, update_loop};
use super::stream_reader::StreamItem;
use napi::bindgen_prelude::*;
use parking_lot::Mutex;
use std::sync::Arc;

/// A JPEG decode() that waits tries the data so far (`StreamItem::Decode`), unless the stream
/// ended or no byte came since the last try. Called on the JS thread, which sends the try to the
/// collector after the results it has sent so far: the try sees exactly the data the JS thread
/// had read, also when the collector runs it late. Chrome posts its decodes to the decoder thread
/// in the same order (ImageDecoderExternal::MaybeSatisfyPendingDecodes).
pub(super) fn post_jpeg_decode(guard: &mut ImageDecoderInner) {
  if guard.jpeg_requests == 0
    || guard.closed
    || guard.stream_ended
    || guard.stream_bytes <= guard.decode_posted_bytes
  {
    return;
  }
  if guard.send_item(StreamItem::Decode(guard.cache_epoch)) {
    guard.decode_posted_bytes = guard.stream_bytes;
  }
}

/// A JPEG decode() on an open stream, whose try `queue_jpeg_post` posts
#[derive(Clone, Copy)]
pub(super) struct JpegPost {
  /// `cache_epoch` at the decode()
  pub(super) epoch: u64,
  /// `stream_reads` at the decode()
  pub(super) decode_reads: u64,
  /// `stream_reads` at the last step
  pub(super) reads: u64,
  /// Whether the next step is the first
  pub(super) first: bool,
}

/// On the JS thread: post the try of a JPEG decode() made on an open stream (`post_jpeg_decode`)
/// from a microtask, once the JS thread has handled what the stream gave before the decode().
///
/// Chrome reads a stream inside controller.enqueue(), close() and error() when a read waits
/// (ReadableStreamBytesConsumer), so its decode() sees what came earlier in its task and nothing
/// that comes later. Here a read settles one microtask later, and the reaction of a read that
/// settled before the decode() is queued before the first step:
/// - The stream closed or failed before the decode() (`stream_closed`): no try. Like Chrome, the
///   decode() waits for the end and decodes all the data.
/// - No read was handled since the decode(): the try now. What comes later in the task comes
///   after it.
/// - Else a chunk came before the decode(). The next read, made in its reaction, gets at once what
///   the stream has queued, and its reaction comes before the next step. So each step waits one
///   more microtask while a read was handled since the last one, and posts when none was. When
///   the read made in that first reaction is the end, the end came after the decode() (else the
///   first step would have seen it): the try is posted before the end (`post_before_end`).
///   Promises cannot tell a second chunk (or a close behind it) that came after the decode() from
///   one that came before: both are read before the try.
///
/// Each step is the reaction to a promise made here and resolved at once. Its job goes to the end
/// of the microtask queue in the then() call, as a queueMicrotask() callback would, so the steps
/// keep their place among the reactions of the reads. Fake timers cannot hold them back: they
/// replace `queueMicrotask`, not promise jobs (Chrome's decoder does not use the page's globals).
/// Page code that replaces `Promise.prototype.then` can.
pub(super) fn queue_jpeg_post(env: &Env, inner: &Arc<Mutex<ImageDecoderInner>>, post: JpegPost) {
  let step_inner = inner.clone();
  let queued = PromiseRaw::<()>::resolve(env, ()).and_then(|resolved| {
    resolved
      .then(move |ctx| {
        jpeg_post_step(&ctx.env, &step_inner, post);
        Ok(())
      })
      .map(|_| ())
  });
  if queued.is_err() {
    // No microtask: post now
    clear_pending_exception(env);
    finish_jpeg_post(&mut inner.lock(), post);
  }
}

/// One step of `queue_jpeg_post`. A reset() or a close() since the decode() drops the try, as
/// Chrome's reset() aborts a decode it has not run yet.
fn jpeg_post_step(env: &Env, inner: &Arc<Mutex<ImageDecoderInner>>, post: JpegPost) {
  let next = next_jpeg_post(&mut inner.lock(), post);
  match next {
    Some(next) => queue_jpeg_post(env, inner, next),
    None => update_loop(env, inner),
  }
}

/// The step after this one, if any
fn next_jpeg_post(guard: &mut ImageDecoderInner, post: JpegPost) -> Option<JpegPost> {
  if guard.closed || guard.cache_epoch != post.epoch {
    return None;
  }
  if post.first {
    if guard.stream_closed {
      guard.jpeg_unposted = guard.jpeg_unposted.saturating_sub(1);
      return None;
    }
    if guard.stream_reads == post.decode_reads || guard.stream_ended {
      finish_jpeg_post(guard, post);
      return None;
    }
    guard.jpeg_drains.push(post.decode_reads);
  } else if guard.stream_reads == post.reads || guard.stream_ended {
    finish_jpeg_post(guard, post);
    return None;
  }
  Some(JpegPost {
    reads: guard.stream_reads,
    first: false,
    ..post
  })
}

/// The last step of `queue_jpeg_post`: post the try, unless `post_before_end` did
pub(super) fn finish_jpeg_post(guard: &mut ImageDecoderInner, post: JpegPost) {
  if guard.closed || guard.cache_epoch != post.epoch {
    return;
  }
  if !post.first {
    let Some(i) = guard
      .jpeg_drains
      .iter()
      .position(|&reads| reads == post.decode_reads)
    else {
      return;
    };
    guard.jpeg_drains.swap_remove(i);
  }
  guard.jpeg_unposted = guard.jpeg_unposted.saturating_sub(1);
  post_jpeg_decode(guard);
}

/// On the JS thread, as it reads the end (or an error) of a JPEG stream: the decode() calls whose
/// try waits for the reads after a chunk that came before them (`queue_jpeg_post`), when this is
/// the read made in that chunk's reaction. The end then came after the decode(): their try comes
/// before it, as in Chrome.
pub(super) fn post_before_end(guard: &mut ImageDecoderInner) {
  let end_read = guard.stream_reads;
  let before = guard.jpeg_drains.len();
  guard
    .jpeg_drains
    .retain(|&decode_reads| decode_reads + 2 != end_read);
  let posted = (before - guard.jpeg_drains.len()) as u32;
  if posted > 0 && !guard.closed {
    guard.jpeg_unposted = guard.jpeg_unposted.saturating_sub(posted);
    post_jpeg_decode(guard);
  }
}

/// Whether the try of the data so far for a JPEG decode() that waits, made when `cache_epoch` was
/// `epoch`, still runs. Like Chrome, whose reset() sets the abort flag of the tries it posted
/// (image_decoder_core.cc Decode), not after a reset(), also when the collector takes it late.
pub(super) fn jpeg_try_wanted(inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> bool {
  let guard = inner.lock();
  guard.cache_epoch == epoch && guard.jpeg_requests > 0 && !guard.closed && !guard.all_data
}

/// Which wanted tries of a JPEG stream's data so far run (`StreamItem::Decode`,
/// `FrameCall::Arrival`). decode_jpeg() reads the data from its first byte each time, so a try for
/// every chunk of a stream that trickles in, while a decode() waits, decodes ever longer prefixes:
/// the work grows with the square of the chunk count (Chrome keeps one Blink JPEGImageDecoder,
/// which reads each byte once). A try that can only give what the last one gave (no frame, no
/// failure) is skipped. One runs when it is the first of its epoch (a reset() dropped what the
/// last one found), when a frame failure is recorded (those paths stay as they are), or when
/// bytes that can change what libjpeg reports came since the last one (`JpegScan`).
#[derive(Default)]
pub(super) struct JpegRetries {
  pub(super) scan: JpegScan,
  /// The epoch of the last try that ran
  pub(super) last: Option<u64>,
  /// Whether bytes that can change a try's result came since then
  pub(super) changed: bool,
}

impl JpegRetries {
  /// A chunk of the stream, before the collector appends it
  pub(super) fn chunk(&mut self, chunk: &[u8]) {
    self.changed |= self.scan.feed(chunk);
  }

  /// Whether a wanted try (`jpeg_try_wanted`) made when `cache_epoch` was `epoch` runs
  pub(super) fn run(&mut self, inner: &Arc<Mutex<ImageDecoderInner>>, epoch: u64) -> bool {
    if !self.changed && self.last == Some(epoch) && !frame_failed(inner) {
      return false;
    }
    self.last = Some(epoch);
    self.changed = false;
    true
  }
}

/// Reads the markers of a JPEG stream as its chunks come, to tell which bytes can change what a
/// try of the data so far reports (`jpeg_frame`: a frame, rows started, a failure):
/// - The frame is complete only at the EOI marker, and Blink reads nothing after it.
/// - Blink gets to output rows only at the start of a scan (a multi-scan sequential file: at the
///   EOI marker).
/// - libjpeg fails on markers, at the start of a scan (jdmarker.c, jdinput.c, the start_pass of
///   jdhuff.c and jdphuff.c) and on the 100th scan (`progress_monitor` in jpeg_blink.c). In the
///   entropy-coded data of a scan, with its restart markers and stuffed bytes, it only warns (a
///   progressive decode then stops reading, `num_corrupt_warnings` in jpeg_blink.c), with one
///   exception: a DC value that overflows in a progressive DC first scan (jdphuff.c
///   decode_mcu_DC_first, JERR_BAD_DCT_COEF). That takes more than 65536 DC differences of 15
///   bits, 16 bits each with their code, so at least 128 KiB of the scan.
///
/// So the bytes of a scan's data (only the first 128 KiB of a progressive DC first scan) and the
/// bytes after the EOI marker change nothing; every other byte, garbage too, does.
#[derive(Default)]
pub(super) struct JpegScan {
  pub(super) state: ScanState,
  /// Whether any input byte has been seen; the first byte must establish a
  /// baseline libjpeg result before quiet segments can be skipped.
  pub(super) started: bool,
  /// A progressive frame (SOF2, or SOF6, SOF10, SOF14, which libjpeg fails)
  pub(super) progressive: bool,
  /// The SOS segment read so far
  pub(super) sos: Vec<u8>,
  /// How many more bytes of the current scan's data change nothing
  pub(super) quiet: usize,
}

#[derive(Default, Clone, Copy)]
pub(super) enum ScanState {
  /// Between marker segments, or after 0xFF there
  #[default]
  Between,
  Ff,
  /// The two length bytes of a marker's segment (with the first once read)
  Length(u8, Option<u8>),
  /// In a marker's segment, with the bytes left
  Segment(u8, usize),
  /// In the entropy-coded data of a scan, or after 0xFF there
  Scan,
  ScanFf,
  /// After the EOI marker
  Done,
}

/// How many bytes of a progressive DC first scan's data cannot fail (see `JpegScan`)
pub(super) const DC_FIRST_QUIET: usize = 1 << 17;

/// APP1, APP2 and APP11 are saved opaque metadata, not a reason to re-read the
/// accumulated image for every arriving chunk. Their complete segments are
/// quiet; structural markers and the final parse still retain their bytes.
pub(super) fn saved_app(code: u8) -> bool {
  matches!(code, 0xE1 | 0xE2 | 0xEB)
}

impl JpegScan {
  /// The next bytes of the stream. Returns whether any of them can change a try's result.
  pub(super) fn feed(&mut self, bytes: &[u8]) -> bool {
    let mut changed = false;
    for &byte in bytes {
      let first = !self.started;
      self.started = true;
      let quiet = match self.state {
        ScanState::Done => true,
        ScanState::Scan => {
          if byte == 0xFF {
            self.state = ScanState::ScanFf;
          }
          self.scan_byte()
        }
        // A stuffed 0xFF, a restart marker, a fill byte, or the marker that ends the scan
        ScanState::ScanFf => match byte {
          0x00 | 0xD0..=0xD7 => {
            self.state = ScanState::Scan;
            self.scan_byte()
          }
          0xFF => self.scan_byte(),
          code => {
            self.marker(code);
            false
          }
        },
        ScanState::Between => {
          if byte == 0xFF {
            self.state = ScanState::Ff;
            // Wait for the marker code: a saved APP segment is quiet, while a
            // structural marker still makes the try significant.
            true
          } else {
            false
          }
        }
        ScanState::Ff => match byte {
          0xFF => true,
          0x00 => {
            self.state = ScanState::Between;
            false
          }
          code => {
            self.marker(code);
            saved_app(code)
          }
        },
        ScanState::Length(code, None) => {
          self.state = ScanState::Length(code, Some(byte));
          saved_app(code)
        }
        ScanState::Length(code, Some(high)) => {
          let length = usize::from(high) << 8 | usize::from(byte);
          self.segment(code, length.saturating_sub(2));
          // A malformed segment length still needs libjpeg's error path.
          saved_app(code) && length >= 2
        }
        ScanState::Segment(code, left) => {
          if code == 0xDA {
            self.sos.push(byte);
          }
          self.segment(code, left - 1);
          saved_app(code)
        }
      };
      changed |= first || !quiet;
    }
    changed
  }

  pub(super) fn marker(&mut self, code: u8) {
    self.state = match code {
      // EOI
      0xD9 => ScanState::Done,
      // SOI, TEM, RSTn: no segment
      0xD8 | 0x01 | 0xD0..=0xD7 => ScanState::Between,
      _ => {
        if matches!(code, 0xC2 | 0xC6 | 0xCA | 0xCE) {
          self.progressive = true;
        }
        self.sos.clear();
        ScanState::Length(code, None)
      }
    };
  }

  pub(super) fn segment(&mut self, code: u8, left: usize) {
    self.state = if left > 0 {
      ScanState::Segment(code, left)
    } else if code == 0xDA {
      // SOS: Ns, two bytes per component, Ss, Se, Ah and Al
      let components = usize::from(self.sos.first().copied().unwrap_or(0));
      let ss = self.sos.get(1 + 2 * components);
      let ah_al = self.sos.get(3 + 2 * components);
      self.quiet = match (ss, ah_al) {
        (Some(0), Some(ah_al)) if self.progressive && ah_al >> 4 == 0 => DC_FIRST_QUIET,
        (Some(_), Some(_)) => usize::MAX,
        _ => 0,
      };
      ScanState::Scan
    } else {
      ScanState::Between
    };
  }

  /// A byte of a scan's data: whether it changes nothing
  pub(super) fn scan_byte(&mut self) -> bool {
    let quiet = self.quiet > 0;
    self.quiet = self.quiet.saturating_sub(1);
    quiet
  }
}

#[cfg(test)]
mod tests {
  use super::super::testing::{TWELVE_BIT_JPEG, jpeg_decoder};
  use super::{JpegPost, finish_jpeg_post, post_before_end};
  use crate::codec::jpeg::{JpegDecode, decode_jpeg};

  #[test]
  fn the_end_read_right_after_a_first_chunk_lets_the_decode_after_that_chunk_post_first() {
    let inner = jpeg_decoder(TWELVE_BIT_JPEG);
    let mut guard = inner.lock();
    // Two decode() calls whose try waits for the reads after a chunk that came first: one made
    // when the JS thread had handled 0 reads, one at 1
    guard.jpeg_requests = 2;
    guard.jpeg_unposted = 2;
    guard.jpeg_drains = vec![0, 1];
    let post = |decode_reads| JpegPost {
      epoch: 0,
      decode_reads,
      reads: 2,
      first: false,
    };
    // The 2nd read is the end: it is the read made right after the first decode()'s chunk, so
    // that try goes first. The other decode() saw that read come after it.
    guard.stream_reads = 2;
    post_before_end(&mut guard);
    assert_eq!(guard.jpeg_drains, vec![1]);
    assert_eq!(guard.jpeg_unposted, 1);
    // Its last step posts nothing more; the other one posts once
    finish_jpeg_post(&mut guard, post(0));
    assert_eq!(guard.jpeg_unposted, 1);
    finish_jpeg_post(&mut guard, post(1));
    assert!(guard.jpeg_drains.is_empty());
    assert_eq!(guard.jpeg_unposted, 0);
    // A reset() drops the steps of the decode() calls made before it
    guard.jpeg_drains = vec![0];
    guard.jpeg_unposted = 1;
    guard.reset();
    assert!(guard.jpeg_drains.is_empty());
    assert_eq!(guard.jpeg_unposted, 0);
    finish_jpeg_post(&mut guard, post(0));
    assert_eq!(guard.jpeg_unposted, 0);
  }

  /// What a try of the data so far reports (`jpeg_frame` on a stream that has not ended): a
  /// frame and its bytes, the data ends before the image does (with or without rows), or a
  /// failure
  fn jpeg_try(data: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    match decode_jpeg(data, 8, false) {
      Ok(JpegDecode::Frame { frame, .. }) => {
        let mut bytes = vec![0u8; frame.width() as usize * frame.height() as usize * 4];
        let size = frame.copy_to_buffer(&mut bytes).unwrap();
        let mut hasher = DefaultHasher::new();
        bytes[..size].hash(&mut hasher);
        format!("frame {:016x}", hasher.finish())
      }
      Ok(JpegDecode::Incomplete { rows_started }) => format!("incomplete, rows {rows_started}"),
      Err(error) => format!("failed: {error:?}"),
    }
  }

  /// The JPEG fixtures, read at run time so that new ones are checked too
  fn jpeg_fixtures() -> Vec<(String, Vec<u8>)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/__test__/fixtures/jpeg");
    let mut files: Vec<_> = std::fs::read_dir(dir)
      .unwrap()
      .map(|entry| {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        (name, std::fs::read(&path).unwrap())
      })
      .collect();
    files.sort();
    assert!(files.len() >= 17);
    files
  }

  // `JpegRetries` skips a try whose new bytes `JpegScan` calls quiet. Such a try must report what
  // the try before it reported: for every fixture (good, cut, failing, progressive, 99 and 100
  // scans, two images) and chunk size, the bytes it calls quiet never change what libjpeg reports.
  #[test]
  fn a_jpeg_try_on_quiet_bytes_reports_what_the_last_try_reported() {
    for (name, data) in jpeg_fixtures() {
      for chunk in [1, 13, 64] {
        let mut scan = super::JpegScan::default();
        let mut last: Option<String> = None;
        let mut quiet = 0;
        let mut start = 0;
        while start < data.len() {
          let end = (start + chunk).min(data.len());
          let changed = scan.feed(&data[start..end]);
          let report = jpeg_try(&data[..end]);
          if !changed {
            quiet += end - start;
            assert_eq!(
              Some(&report),
              last.as_ref(),
              "{name}, chunks of {chunk}, at {end}"
            );
          }
          last = Some(report);
          start = end;
        }
        // The data of a scan is quiet: most of the bytes of these files
        if name == "cmyk-33x17.jpg" {
          assert!(
            quiet > 1400,
            "{name}, chunks of {chunk}: {quiet} quiet bytes"
          );
        }
      }
    }
  }

  #[test]
  fn jpeg_scan_counts_markers_segments_and_the_dc_first_limit() {
    let mut scan = super::JpegScan::default();
    // SOI, a COM segment whose payload looks like markers, then SOF2 and a DC first SOS
    assert!(scan.feed(&[0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x06, 0xFF, 0xD9, 0xFF, 0xDA]));
    assert!(scan.feed(&[0xFF, 0xC2, 0x00, 0x02]));
    assert!(scan.feed(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x01]));
    // Its data, stuffed bytes, fill bytes and restart markers: quiet up to 128 KiB
    assert!(!scan.feed(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xFF, 0xD3, 0x56]));
    assert!(!scan.feed(&vec![0x55; super::DC_FIRST_QUIET - 8]));
    assert!(scan.feed(&[0x55]));
    // A marker that ends the scan, then an AC scan (Ss 1): quiet however long
    assert!(scan.feed(&[0xFF, 0xC4, 0x00, 0x02]));
    assert!(scan.feed(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x01]));
    assert!(!scan.feed(&vec![0x55; super::DC_FIRST_QUIET * 2]));
    // A marker split across chunks counts in the chunk that ends it
    assert!(!scan.feed(&[0x55, 0xFF]));
    assert!(scan.feed(&[0xD9]));
    // Nothing after EOI is read
    assert!(!scan.feed(&[0xFF, 0xD8, 0xFF, 0xDA, 0x00]));
  }

  #[test]
  fn jpeg_scan_quiets_complete_saved_app_segments() {
    let inner = jpeg_decoder(include_bytes!(
      "../../../__test__/fixtures/jpeg/420-37x9.jpg"
    ));
    let mut retries = super::JpegRetries::default();
    retries.chunk(&[0xFF, 0xD8]);
    assert!(retries.run(&inner, 0));

    // Split every byte, including the marker prefix, length, and payload. The
    // payload deliberately contains bytes that look like structural markers.
    for code in [0xE1, 0xE2, 0xEB] {
      for byte in [0xFF, code, 0x00, 0x06, 0xFF, 0xD9, 0x00, 0x11] {
        retries.chunk(&[byte]);
        assert!(
          !retries.run(&inner, 0),
          "saved APP {code:02X} was not quiet"
        );
      }
    }

    // A malformed saved-APP length still reports libjpeg's failure.
    retries.chunk(&[0xFF, 0xE2, 0x00, 0x01]);
    assert!(retries.run(&inner, 0));

    // An empty saved APP is quiet, but a following structural marker is not.
    retries.chunk(&[0xFF, 0xE2, 0x00, 0x02]);
    assert!(!retries.run(&inner, 0));
    retries.chunk(&[0xFF]);
    assert!(!retries.run(&inner, 0));
    retries.chunk(&[0xD9]);
    assert!(retries.run(&inner, 0));
  }

  #[test]
  fn jpeg_retries_run_once_per_epoch_and_change() {
    let inner = jpeg_decoder(include_bytes!(
      "../../../__test__/fixtures/jpeg/420-37x9.jpg"
    ));
    let mut retries = super::JpegRetries::default();
    // SOI and a baseline SOS (Ns 1, Ss 0, Se 63)
    retries.chunk(&[
      0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
    ]);
    assert!(retries.run(&inner, 0));
    assert!(!retries.run(&inner, 0));
    // Scan data changes nothing
    retries.chunk(&[0x11; 100]);
    assert!(!retries.run(&inner, 0));
    // A new epoch (a reset()) runs again
    assert!(retries.run(&inner, 1));
    assert!(!retries.run(&inner, 1));
    // So does a marker, also one split across chunks
    retries.chunk(&[0xFF]);
    assert!(!retries.run(&inner, 1));
    retries.chunk(&[0xD9]);
    assert!(retries.run(&inner, 1));
    assert!(!retries.run(&inner, 1));
    // And any try while a frame failure is recorded
    inner.lock().frame_failed = Some(1);
    assert!(retries.run(&inner, 1));
    assert!(retries.run(&inner, 1));
  }
}
