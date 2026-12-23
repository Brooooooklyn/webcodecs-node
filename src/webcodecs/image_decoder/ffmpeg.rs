//! Images that FFmpeg decodes

use super::frame_cache::DecodedFrame;
use super::frames::{FrameReader, ImageFrames, Outcome, Work, decode_in_order};
use super::pixels::frame_fits;
use super::read::{Read, Unread};
use super::tracks::ImageTrackData;
use crate::codec::demuxer::{DemuxerContext, InputContainer, MediaType, StreamInfo};
use crate::codec::{CodecContext, DecoderConfig, Frame, Packet};
use crate::ffi::avutil::{av_opt_set_int, av_rescale_q};
use crate::ffi::{AV_NOPTS_VALUE, AVCodecID, AVRational};
use crate::webcodecs::bitstream::av1::max_frame_sizes;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::image_hints::PixelHint;
use napi::bindgen_prelude::*;
use std::ffi::CStr;
use std::fmt::Display;

/// FFmpeg makes no larger frames (see `frame_fits`)
const MAX_PIXELS: i64 = 1 << 28;

fn decode_failed(error: impl Display) -> Error {
  Error::new(Status::GenericFailure, format!("Decode failed: {error}"))
}

/// Decode a still image (a PNG or a WebP of one frame) with FFmpeg, on this thread. Any error,
/// or anything but one frame, fails. A PNG whose image data ends early fails too, like the png
/// crate (FFmpeg keeps an image with up to 95% of its rows missing by default).
pub(super) fn decode_still(codec_id: AVCodecID, data: &[u8]) -> Result<Frame> {
  let mut context = CodecContext::new_decoder(codec_id).map_err(decode_failed)?;
  context
    .configure_decoder(&DecoderConfig {
      codec_id,
      thread_count: 1,
      extradata: None,
      low_latency: false,
      width: None,
      height: None,
    })
    .map_err(decode_failed)?;
  if codec_id == AVCodecID::Png {
    set_option(&mut context, c"discard_damaged_percentage", 0)?;
  }
  context.open().map_err(decode_failed)?;
  let mut packet = Packet::new().map_err(decode_failed)?;
  packet.copy_data_from(data).map_err(decode_failed)?;
  let mut frames = context.decode(Some(&packet)).map_err(decode_failed)?;
  frames.extend(context.flush_decoder().map_err(decode_failed)?);
  match <[Frame; 1]>::try_from(frames) {
    Ok([frame]) => Ok(frame),
    Err(_) => Err(decode_failed("not one frame")),
  }
}

/// Set an integer option of a context that is not opened yet
fn set_option(context: &mut CodecContext, name: &CStr, value: i64) -> Result<()> {
  // SAFETY: the context is a valid AVCodecContext, and the name a C string
  let set = unsafe { av_opt_set_int(context.as_mut_ptr().cast(), name.as_ptr(), value, 0) };
  if set < 0 {
    return Err(Error::new(
      Status::GenericFailure,
      "Failed to configure decoder",
    ));
  }
  Ok(())
}

/// A decoder that gives each frame as soon as it has its packet
pub(super) fn create_image_decoder(
  codec_id: AVCodecID,
  extradata: Option<Vec<u8>>,
) -> Result<CodecContext> {
  let mut context = CodecContext::new_decoder(codec_id).map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to create decoder: {}", e),
    )
  })?;

  context
    .configure_decoder(&DecoderConfig {
      codec_id,
      thread_count: 0,
      extradata,
      low_latency: true,
      width: None,
      height: None,
    })
    .map_err(|e| {
      Error::new(
        Status::GenericFailure,
        format!("Failed to configure decoder: {}", e),
      )
    })?;
  // dav1d takes the size of a frame header, which can be larger than the sequence header allows
  set_option(&mut context, c"max_pixels", MAX_PIXELS)?;
  context.open().map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!("Failed to open decoder: {}", e),
    )
  })?;
  Ok(context)
}

/// Decode a temporal unit. FFmpeg looks at the size of a frame once it is decoded, and a few hundred
/// bytes can hold one of 65536x65536 pixels: a sequence header that allows frames too large for
/// FFmpeg fails here, before the decoder allocates them.
pub(super) fn decode_av1(decoder: &mut CodecContext, packet: &Packet) -> Result<Vec<Frame>> {
  let fits =
    |size: Option<(u32, u32)>| size.is_some_and(|(width, height)| frame_fits(width, height));
  if !max_frame_sizes(packet.as_slice()).all(fits) {
    return Err(decode_failed("the picture is too large"));
  }
  decoder.decode(Some(packet)).map_err(decode_failed)
}

/// Read an AVIF that `avif::parse` declines with FFmpeg's mov demuxer: a frame for each packet of
/// its best video stream
pub(super) fn read_demuxed(data: &[u8], data_complete: bool) -> std::result::Result<Read, Unread> {
  let mut demuxed = Demuxed::open(data).map_err(|error| {
    if data_complete {
      Unread::Error(error)
    } else {
      Unread::Incomplete
    }
  })?;
  let mut count = 0;
  while let Ok(Some(_)) = demuxed.next_packet() {
    count += 1;
  }
  if count == 0 {
    return Err(if data_complete {
      Unread::Error(decode_failed("no frame"))
    } else {
      Unread::Incomplete
    });
  }
  Ok((
    ImageTrackData::new(count, (count > 1).then_some(f64::INFINITY)),
    Box::new(DemuxedFrames { count }),
  ))
}

struct Demuxed {
  demuxer: DemuxerContext,
  stream: StreamInfo,
}

impl Demuxed {
  fn open(data: &[u8]) -> Result<Self> {
    let demuxer =
      DemuxerContext::open_buffer(data.to_vec(), InputContainer::IsoBmff).map_err(decode_failed)?;
    let stream = demuxer
      .find_best_stream(MediaType::Video)
      .cloned()
      .ok_or_else(|| decode_failed("no picture"))?;
    if stream.codec_id != AVCodecID::Av1 {
      return Err(Error::new(
        Status::InvalidArg,
        format!(
          "Image data codec {:?} does not match the declared MIME type codec {:?}",
          stream.codec_id,
          AVCodecID::Av1
        ),
      ));
    }
    Ok(Self { demuxer, stream })
  }

  /// The next packet of the stream
  fn next_packet(&mut self) -> Result<Option<Packet>> {
    while let Some((packet, stream)) = self.demuxer.read_packet().map_err(decode_failed)? {
      if stream == self.stream.index {
        return Ok(Some(packet));
      }
    }
    Ok(None)
  }
}

struct DemuxedFrames {
  count: usize,
}

impl ImageFrames for DemuxedFrames {
  fn decode(&self, work: &Work, index: usize) -> Outcome {
    decode_in_order(
      work,
      index,
      |_| false,
      || {
        let open = || {
          let demuxed = Demuxed::open(work.data())?;
          let extradata = demuxed.stream.extradata.clone();
          Ok(Box::new(DemuxedReader {
            decoder: create_image_decoder(AVCodecID::Av1, extradata)?,
            demuxed,
            still: self.count == 1,
          }) as Box<dyn FrameReader>)
        };
        open().map_err(Outcome::Error)
      },
    )
  }
}

struct DemuxedReader {
  demuxed: Demuxed,
  decoder: CodecContext,
  /// The only frame
  still: bool,
}

impl FrameReader for DemuxedReader {
  fn takes_more_data(&self) -> bool {
    false
  }

  fn read(&mut self, work: &Work, _: usize, wanted: &dyn Fn(u32, u32) -> bool) -> Option<Outcome> {
    let frame = match self.next_frame() {
      Ok(frame) => frame,
      // the demuxer gives a sample as far as its data goes
      Err(_) if !work.complete() => return Some(Outcome::Pending),
      Err(error) => return Some(Outcome::Error(error)),
    };
    if !wanted(frame.width(), frame.height()) {
      return None;
    }
    // Give the frame a WebCodecs format that describes its bytes
    let source = DecodedSource::Image {
      codec: AVCodecID::Av1,
      alpha: None,
      yuv: Some(self.still),
      pixels: PixelHint::None,
    };
    Some(match decoded_frame_format(frame, source) {
      Ok((mut frame, format)) => {
        normalize_frame_timing(&mut frame, self.demuxed.stream.time_base);
        let duration = (!self.still && frame.duration() > 0).then(|| frame.duration());
        Outcome::Frame(DecodedFrame::new(frame, format, duration))
      }
      Err(error) => Outcome::Error(Error::new(
        Status::GenericFailure,
        format!("Failed to convert decoded image: {error}"),
      )),
    })
  }
}

impl DemuxedReader {
  fn next_frame(&mut self) -> Result<Frame> {
    let packet = self.demuxed.next_packet()?;
    let packet = packet.ok_or_else(|| decode_failed("no frame"))?;
    let mut frames = decode_av1(&mut self.decoder, &packet)?;
    if self.still {
      frames.extend(self.decoder.flush_decoder().map_err(decode_failed)?);
    }
    match <[Frame; 1]>::try_from(frames) {
      Ok([frame]) => Ok(frame),
      Err(_) => Err(decode_failed("not one frame")),
    }
  }
}

/// Convert the container's time-base ticks into the microseconds of WebCodecs
fn normalize_frame_timing(frame: &mut Frame, time_base: (i32, i32)) {
  let source = (time_base.0 > 0 && time_base.1 > 0).then_some(AVRational {
    num: time_base.0,
    den: time_base.1,
  });
  let pts = frame.pts();
  if pts == AV_NOPTS_VALUE {
    frame.set_pts(0);
  } else if let Some(source) = source {
    frame.set_pts(unsafe { av_rescale_q(pts, source, AVRational::MICROSECONDS) });
  }
  let duration = frame.duration();
  if duration > 0
    && let Some(source) = source
  {
    frame.set_duration(unsafe { av_rescale_q(duration, source, AVRational::MICROSECONDS) });
  }
}

#[cfg(test)]
mod tests {
  use super::normalize_frame_timing;
  use crate::codec::Frame;
  use crate::ffi::AV_NOPTS_VALUE;

  #[test]
  fn container_frame_without_pts_is_normalized_to_zero() {
    let mut frame = Frame::new().expect("allocate frame");
    frame.set_pts(AV_NOPTS_VALUE);
    normalize_frame_timing(&mut frame, (1, 1000));

    assert_eq!(frame.pts(), 0);
  }

  #[test]
  fn missing_pts_is_normalized_even_with_invalid_container_time_base() {
    let mut frame = Frame::new().expect("allocate frame");
    frame.set_pts(AV_NOPTS_VALUE);
    normalize_frame_timing(&mut frame, (0, 0));

    assert_eq!(frame.pts(), 0);
  }
}
