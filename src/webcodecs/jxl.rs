//! A reader for the structure of a JPEG XL file: its size, and the timing of every frame, without
//! decoding a picture. libjxl reads the codestream here, before FFmpeg's decoder gets it: that
//! decoder asks libjxl again and again, for ever, when a file ends where libjxl needs more bytes
//! and has not read the ones it has (a file of one byte, the start of a box after the image, bytes
//! after a codestream). A bare codestream with a header that libjxl has read, decoded up to its
//! last frame and no further, gives it no such place.

use crate::ffi::jxl::{
  JXL_DEC_BASIC_INFO, JXL_DEC_FRAME, JXL_DEC_NEED_MORE_INPUT, JXL_DEC_SUCCESS, JxlBasicInfo,
  JxlDecoder, JxlDecoderCreate, JxlDecoderDestroy, JxlDecoderGetBasicInfo,
  JxlDecoderGetFrameHeader, JxlDecoderProcessInput, JxlDecoderSetInput, JxlDecoderSubscribeEvents,
  JxlFrameHeader,
};
use std::borrow::Cow;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};

/// The signature box of a file in boxes (ISO 18181-2). Any other file is a bare codestream.
const CONTAINER: [u8; 12] = *b"\0\0\0\x0cJXL \r\n\x87\n";

/// What `parse` found
pub(crate) enum Jxl {
  /// The data ends before the first frame header
  Incomplete,
  /// libjxl does not read it, or it is larger than Chrome allows
  Bad,
  Ready(JxlImage),
}

/// A JPEG XL image as far as its data goes
#[derive(Debug, PartialEq)]
pub(crate) struct JxlImage {
  /// None for a still image. Else how often it plays after the first time, Infinity for ever.
  pub(crate) repetition: Option<f64>,
  /// How long each frame lasts, in microseconds. Hidden layers are no frames of their own.
  pub(crate) durations: Vec<i64>,
  /// Whether the header of the last frame is here. Its data may still be cut short.
  pub(crate) ended: bool,
}

/// The codestream of a file: all of it, or the parts in its 'jxlc' or 'jxlp' boxes, as much as is
/// here. None when the boxes are broken.
pub(crate) fn codestream(data: &[u8]) -> Option<Cow<'_, [u8]>> {
  if data.len() < CONTAINER.len() && CONTAINER.starts_with(data) {
    return Some(Cow::Borrowed(&[]));
  }
  let Some(mut rest) = data.strip_prefix(&CONTAINER) else {
    return Some(Cow::Borrowed(data));
  };
  let mut parts = Vec::new();
  let mut index = 0;
  while let Some((header, after)) = rest.split_first_chunk::<8>() {
    let [a, b, c, d, kind @ ..] = *header;
    let (size, body) = match u32::from_be_bytes([a, b, c, d]) {
      // to the end of the file
      0 => (None, after),
      1 => match after.split_first_chunk::<8>() {
        Some((size, body)) => (Some(u64::from_be_bytes(*size).checked_sub(16)?), body),
        None => break,
      },
      size => (Some(u64::from(size).checked_sub(8)?), after),
    };
    let end = size
      .and_then(|size| usize::try_from(size).ok())
      .map_or(body.len(), |size| size.min(body.len()));
    let (payload, next) = body.split_at(end);
    match &kind {
      b"jxlc" => return Some(Cow::Borrowed(payload)),
      b"jxlp" => {
        let Some((number, part)) = payload.split_first_chunk::<4>() else {
          break;
        };
        let number = u32::from_be_bytes(*number);
        if number & 0x7fff_ffff != index {
          return None;
        }
        index += 1;
        parts.extend_from_slice(part);
        // the last part
        if number >> 31 == 1 {
          break;
        }
      }
      _ => {}
    }
    rest = next;
  }
  Some(Cow::Owned(parts))
}

/// Read a codestream (see `codestream`)
pub(crate) fn parse(codestream: &[u8]) -> Jxl {
  // libjxl leaves a single byte unread
  if codestream.len() < 2 {
    return match codestream {
      [] | [0xff] => Jxl::Incomplete,
      _ => Jxl::Bad,
    };
  }
  // SAFETY: a null memory manager selects malloc
  let Some(decoder) = NonNull::new(unsafe { JxlDecoderCreate(ptr::null()) }).map(Decoder) else {
    return Jxl::Bad;
  };
  // SAFETY: the decoder is valid, and `codestream` outlives it
  if unsafe {
    JxlDecoderSubscribeEvents(decoder.0.as_ptr(), JXL_DEC_BASIC_INFO | JXL_DEC_FRAME)
      != JXL_DEC_SUCCESS
      || JxlDecoderSetInput(decoder.0.as_ptr(), codestream.as_ptr(), codestream.len())
        != JXL_DEC_SUCCESS
  } {
    return Jxl::Bad;
  }
  let mut info = None;
  let mut durations = Vec::new();
  loop {
    // SAFETY: the decoder is valid
    let status = unsafe { JxlDecoderProcessInput(decoder.0.as_ptr()) };
    match (status, &info) {
      (JXL_DEC_BASIC_INFO, _) => {
        let mut found = MaybeUninit::<JxlBasicInfo>::uninit();
        // SAFETY: the decoder is valid; libjxl fills `found` when it succeeds
        let found = unsafe {
          if JxlDecoderGetBasicInfo(decoder.0.as_ptr(), found.as_mut_ptr()) != JXL_DEC_SUCCESS {
            return Jxl::Bad;
          }
          found.assume_init()
        };
        // ImageDecoder::SetSize: 4 bytes a pixel must fit an int32
        if u64::from(found.xsize) * u64::from(found.ysize) * 4 > i32::MAX as u64 {
          return Jxl::Bad;
        }
        info = Some(found);
      }
      (JXL_DEC_FRAME, Some(info)) => {
        let mut header = MaybeUninit::<JxlFrameHeader>::uninit();
        // SAFETY: the decoder is valid; libjxl fills `header` when it succeeds
        let header = unsafe {
          if JxlDecoderGetFrameHeader(decoder.0.as_ptr(), header.as_mut_ptr()) != JXL_DEC_SUCCESS {
            return Jxl::Bad;
          }
          header.assume_init()
        };
        durations.push(micros(header.duration, info));
      }
      (JXL_DEC_SUCCESS | JXL_DEC_NEED_MORE_INPUT, Some(info)) if !durations.is_empty() => {
        return Jxl::Ready(JxlImage {
          repetition: (info.have_animation != 0).then(|| match info.num_loops {
            0 => f64::INFINITY,
            plays => f64::from(plays - 1),
          }),
          durations,
          ended: status == JXL_DEC_SUCCESS,
        });
      }
      (JXL_DEC_NEED_MORE_INPUT, _) => return Jxl::Incomplete,
      _ => return Jxl::Bad,
    }
  }
}

/// Ticks in microseconds, rounded down like Chrome's
fn micros(ticks: u32, info: &JxlBasicInfo) -> i64 {
  match (info.have_animation, info.tps_numerator) {
    (0, _) | (_, 0) => 0,
    (_, per_second) => {
      let micros = u128::from(ticks) * u128::from(info.tps_denominator) * 1_000_000;
      i64::try_from(micros / u128::from(per_second)).unwrap_or(i64::MAX)
    }
  }
}

struct Decoder(NonNull<JxlDecoder>);

impl Drop for Decoder {
  fn drop(&mut self) {
    // SAFETY: the decoder is valid, and used no more
    unsafe { JxlDecoderDestroy(self.0.as_ptr()) }
  }
}
