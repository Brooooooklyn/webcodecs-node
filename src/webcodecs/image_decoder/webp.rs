//! The frames of a WebP

use super::ffmpeg::decode_still;
use super::frame_cache::DecodedFrame;
use super::frames::{Base, Drawn, ImageFrames, Outcome, Work, decode_drawn, timestamps};
use super::pixels::{bgra_format, canvas, rows, tag_colors, tag_rgb};
use super::read::{Read, Unread, one_track};
use super::tracks::ImageTrackData;
use crate::codec::Frame;
use crate::ffi::{AVCodecID, AVColorSpace};
use crate::webcodecs::animation::FrameLink;
use crate::webcodecs::decoded_frame::{DecodedSource, decoded_frame_format};
use crate::webcodecs::icc;
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::webp::{self, ALPHA_FLAG, ANIMATION_FLAG, Demux, DemuxState};

/// What Blink's WEBPImageDecoder keeps between two reads of the data (UpdateDemuxer)
#[derive(Debug, Default)]
pub(super) struct WebpState {
  /// Read once the demuxer has a frame (IsDecodedSizeAvailable): then fixed
  header: Option<WebpHeader>,
  /// The last read found no demuxer (an error). Blink then reads the data again at its end
  /// (`consolidated_data_` is reset), and fails if it still finds none. Until then its frame
  /// count is 0 for a decode() (`Unread::Lost`).
  lost: bool,
  /// The data length of the last read. A read of the same data only reads it again when the
  /// last one was lost: Blink fails a file cut short only on a read of new data with all the
  /// data (`truncated_file`).
  parsed_len: usize,
}

/// A WebP header as Blink reads it, once
#[derive(Clone, Copy, Debug)]
pub(super) struct WebpHeader {
  /// The demuxer's format flags (WEBP_FF_FORMAT_FLAGS)
  flags: u32,
  /// The track's repetition count (Infinity, n, or 0 for kAnimationLoopOnce and
  /// kAnimationNone), or None for a still image
  repetition: Option<f64>,
  /// A simple lossy file (first chunk VP8): Chrome decodes it to YUV planes once all the data is
  /// here (IsSimpleLossyWebPImage)
  simple_lossy: bool,
}

/// Read a WebP like Chrome (Blink's WEBPImageDecoder::UpdateDemuxer over `webp::demux`)
pub(super) fn read_webp(
  data: &[u8],
  state: &mut WebpState,
  data_complete: bool,
) -> Result<Read, Unread> {
  let (demux, demux_state) = webp::demux(data);
  // A file that ends too early
  let cut_short = |state: &WebpState| match state.header {
    None => Unread::Rejected { at_end: true },
    Some(_) => Unread::DecoderFailed,
  };
  // A bare bitstream can be valid with fewer than 20 bytes; RIFF and raw chunks still wait for
  // their header and chunk header.
  if data.len() < 20
    && !demux
      .as_ref()
      .is_some_and(|demux| webp::bare_bitstream(data, demux))
  {
    return Err(if data_complete {
      cut_short(state)
    } else {
      Unread::Incomplete
    });
  }
  let fresh = data.len() != state.parsed_len || state.lost;
  state.parsed_len = data.len();
  let truncated = data_complete && fresh && demux_state != DemuxState::Done;
  let demux = match demux {
    Some(demux) if demux_state >= DemuxState::ParsedHeader && !truncated => demux,
    demux => {
      state.lost = demux.is_none();
      return Err(match state.header {
        // ImageDecoderCore: no header once all the data is here fails the metadata
        _ if truncated => cut_short(state),
        None if data_complete => cut_short(state),
        None => Unread::Incomplete,
        Some(_) if state.lost => Unread::Lost,
        Some(_) => Unread::Unchanged,
      });
    }
  };
  state.lost = false;
  if demux.frames.is_empty() {
    // the frame data has not arrived
    return Err(if state.header.is_none() && data_complete {
      cut_short(state)
    } else {
      Unread::Incomplete
    });
  }
  let header = match state.header {
    Some(header) => header,
    None => read_header(data, &demux).ok_or(Unread::Rejected {
      at_end: data_complete,
    })?,
  };
  state.header = Some(header);
  let track = ImageTrackData::new(demux.frames.len(), header.repetition);
  // Blink fails the decode of the last frame once all the data is here and the file is cut short
  // (WEBPImageDecoder::Decode), but not on its YUV path
  let truncated = data_complete && demux_state != DemuxState::Done;
  if header.flags & ANIMATION_FLAG == 0 {
    let still = WebpStill {
      demux,
      header,
      truncated,
    };
    return Ok(one_track(track, still));
  }
  let frames = WebpAnimation {
    links: webp::links(&demux, header.flags),
    timestamps: timestamps(demux.frames.iter().map(|f| i64::from(f.duration) * 1000)),
    demux,
    truncated,
  };
  Ok(one_track(track, frames))
}

/// None where Chrome fails the metadata
fn read_header(data: &[u8], demux: &Demux) -> Option<WebpHeader> {
  // ImageDecoder::SetSize: 4 bytes a pixel must fit an int32
  if demux.canvas_width * demux.canvas_height * 4 > i64::from(i32::MAX) {
    return None;
  }
  let flags = demux.flags;
  // a still image without alpha: the features of the data so far must read
  if flags & (ANIMATION_FLAG | ALPHA_FLAG) == 0 && webp::features(data).is_err() {
    return None;
  }
  Some(WebpHeader {
    flags,
    repetition: (flags & ANIMATION_FLAG != 0).then(|| match demux.loop_count {
      0 => f64::INFINITY,
      n => f64::from(n - 1),
    }),
    simple_lossy: webp_is_simple_lossy(data),
  })
}

struct WebpStill {
  demux: Demux,
  header: WebpHeader,
  /// All the data is here, and the file is cut short
  truncated: bool,
}

impl WebpStill {
  /// Whether the frame is YUV planes, as unless a decode() tried it while its data was not all here:
  /// like Chrome, it is RGB from then on, also after a reset() (image_decoder_core.cc
  /// have_completed_rgb_decode_). None: a close() or a reset() came.
  fn is_yuv(&self, work: &Work) -> Option<bool> {
    let mut decoder = work.decoder()?;
    let simple_lossy = self.header.simple_lossy;
    decoder.rgb_decode |= simple_lossy && !decoder.all_data;
    Some(simple_lossy && !decoder.rgb_decode)
  }
}

impl ImageFrames for WebpStill {
  fn known(&self, work: &Work, _: usize) -> Option<Outcome> {
    let Some(yuv) = self.is_yuv(work) else {
      return Some(Outcome::Stopped);
    };
    let complete = work.complete();
    // With the header of its image chunk only, libwebp's demuxer has the frame with number 0, so
    // Blink finds no frame 1 (WebPDemuxGetFrame) and fails a decode() made now. One made when
    // more data has come decodes.
    let fails = self.demux.frames[0].frame_num == 0 || (self.truncated && !yuv);
    if !fails && webp::image_complete(work.data(), &self.demux, complete) {
      return None;
    }
    Some(if fails || complete {
      Outcome::DecoderFailed
    } else {
      Outcome::Pending
    })
  }

  fn decode(&self, work: &Work, _: usize) -> Outcome {
    let Some(yuv) = self.is_yuv(work) else {
      return Outcome::Stopped;
    };
    let source = DecodedSource::Image {
      codec: AVCodecID::Webp,
      alpha: Some(self.header.flags & ALPHA_FLAG != 0),
      yuv: Some(yuv),
      pixels: PixelHint::None,
    };
    let still = webp::image_still(work.data(), &self.demux);
    let decoded = decode_still(AVCodecID::Webp, &still)
      .ok()
      .and_then(|frame| decoded_frame_format(frame, source).ok());
    let Some((mut frame, format)) = decoded else {
      return Outcome::DecoderFailed;
    };
    frame.set_pts(0);
    if yuv {
      // BT.470BG's is the same, and Chrome gives it this name
      frame.set_colorspace(AVColorSpace::Smpte170m);
    }
    let profile = self.demux.icc_profile(work.data());
    tag_colors(&mut frame, icc::colors(profile, |space| space == b"RGB "));
    work.only_frame(DecodedFrame::new(frame, format, None))
  }
}

struct WebpAnimation {
  demux: Demux,
  links: Vec<FrameLink>,
  timestamps: Vec<i64>,
  /// All the data is here, and the file is cut short
  truncated: bool,
}

impl ImageFrames for WebpAnimation {
  fn decode(&self, work: &Work, index: usize) -> Outcome {
    let canvas_bytes = (self.demux.canvas_width * self.demux.canvas_height * 4) as usize;
    let last = self.links.len() - 1;
    let outcome = decode_drawn(work, index, &self.links, canvas_bytes, |i, base| {
      // Blink fails a counted frame whose data is not complete (WebPIUpdate)
      if (self.truncated && i == last) || !self.demux.frames[i].complete {
        Drawn::Failed
      } else {
        self.draw(work, i, base).into()
      }
    });
    match outcome {
      // Like Chrome, a frame that fails fails the decoder
      Outcome::Failed(_) => Outcome::DecoderFailed,
      outcome => outcome,
    }
  }
}

impl WebpAnimation {
  fn draw(&self, work: &Work, i: usize, base: Option<Base>) -> Option<DecodedFrame> {
    // every frame's own alpha (an ALPH chunk, or VP8L's), blended by Blink
    let source = DecodedSource::Image {
      codec: AVCodecID::Webp,
      alpha: Some(true),
      yuv: Some(false),
      pixels: PixelHint::None,
    };
    let info = &self.demux.frames[i];
    let still = decode_still(AVCodecID::Webp, &webp::frame_still(work.data(), info)).ok()?;
    let (picture, _) = decoded_frame_format(still, source).ok()?;
    if (picture.width(), picture.height()) != (info.width, info.height) {
      return None;
    }
    let mut frame = self.compose(i, base, &picture)?;
    frame.set_pts(self.timestamps[i]);
    tag_rgb(&mut frame);
    // Chrome does not use the profile of an animation
    tag_colors(&mut frame, icc::SRGB);
    let duration = i64::from(info.duration) * 1000;
    let format = bgra_format(self.links[i].has_alpha);
    Some(DecodedFrame::new(frame, format, Some(duration)))
  }

  fn compose(&self, i: usize, base: Option<Base>, picture: &Frame) -> Option<Frame> {
    let (width, height) = (self.demux.canvas_width, self.demux.canvas_height);
    let info = &self.demux.frames[i];
    let blend = base.is_some() && !info.no_blend;
    let cleared = base.as_ref().and_then(|base| base.cleared);
    let mut frame = canvas(width as u32, height as u32, base)?;
    let stride = frame.linesize(0) as usize;
    let (to, from) = (frame.plane_data_mut(0)?, rows(picture)?);
    webp::draw(info, to, stride, from, blend, cleared);
    Some(frame)
  }
}

/// Whether a WebP is simple lossy: its first chunk is VP8, so it has no VP8X header (Blink's
/// IsSimpleLossyWebPImage). Chrome decodes only these to YUV planes.
pub(super) fn webp_is_simple_lossy(data: &[u8]) -> bool {
  data.len() >= 20 && data.starts_with(b"RIFF") && &data[8..16] == b"WEBPVP8 "
}

#[cfg(test)]
mod tests {
  use super::super::read::{FrameCall, read_data};
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{decode_elsewhere, reason, track_of, unread_decoder};
  use super::webp_is_simple_lossy;
  use crate::ffi::AVCodecID;
  use parking_lot::Mutex;
  use std::sync::Arc;
  use std::sync::atomic::Ordering;

  #[test]
  fn finds_simple_lossy_webps_like_blink() {
    assert!(webp_is_simple_lossy(b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0"));
    // 20 bytes at least, like Blink's IsSimpleLossyWebPImage
    assert!(!webp_is_simple_lossy(b"RIFF\0\0\0\0WEBPVP8 \0\0\0"));
    assert!(!webp_is_simple_lossy(b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0"));
    assert!(!webp_is_simple_lossy(b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0"));
    assert!(!webp_is_simple_lossy(b"RIFX\0\0\0\0WEBPVP8 \0\0\0\0"));
  }

  /// VP8X still WebPs and the bytes that end with their image chunk header or soon after it,
  /// before the image chunk's first bytes can be read (Chrome 155: a decode() made then fails;
  /// one made once the rest came decodes)
  const UNNUMBERED_CUTS: [(&str, &[u8], &[usize]); 2] = [
    (
      "craft_vp8x_opaque_33x17.webp",
      include_bytes!("../../../__test__/fixtures/png-webp/craft_vp8x_opaque_33x17.webp"),
      &[38, 39, 42, 47],
    ),
    (
      "vp8x-vp8l.webp",
      include_bytes!("../../../__test__/fixtures/png-webp/vp8x-vp8l.webp"),
      &[38, 39, 42],
    ),
  ];

  /// A WebP decoder on an open stream that has given the first `cut` bytes of `data`, read
  fn webp_stream_at(data: &[u8], cut: usize) -> Arc<Mutex<ImageDecoderInner>> {
    let inner = unread_decoder(&data[..cut], AVCodecID::Webp, true);
    assert_eq!(
      reason(read_data(&inner, FrameCall::Probe, false, false)),
      "ok"
    );
    inner
  }

  #[test]
  fn a_vp8x_still_webp_split_at_its_image_chunk_header_decodes_once_the_rest_comes() {
    for (name, data, cuts) in UNNUMBERED_CUTS {
      for &cut in cuts {
        let label = format!("{name} cut at {cut}");
        let inner = webp_stream_at(data, cut);
        assert_eq!(track_of(&inner), (false, 1, 0.0), "{label}");
        // the rest, then the end of the stream
        {
          let mut guard = inner.lock();
          guard.data = Arc::new(data.to_vec());
          guard.all_data = true;
        }
        assert_eq!(
          reason(read_data(&inner, FrameCall::Probe, false, false)),
          "ok",
          "{label}"
        );
        assert_eq!(
          reason(read_data(&inner, FrameCall::Probe, true, true)),
          "ok",
          "{label}"
        );
        inner.lock().complete.store(true, Ordering::Release);
        assert_eq!(decode_elsewhere(&inner, 0), "frame", "{label}");
        assert!(!inner.lock().closed, "{label}");
      }
    }
  }

  #[test]
  fn a_decode_made_while_a_vp8x_still_webp_has_only_its_image_chunk_header_fails_like_chrome() {
    for (name, data, cuts) in UNNUMBERED_CUTS {
      for &cut in cuts {
        let label = format!("{name} cut at {cut}");
        let inner = webp_stream_at(data, cut);
        assert_eq!(
          decode_elsewhere(&inner, 0),
          "Failed to decode frame at index 0",
          "{label}"
        );
        let guard = inner.lock();
        assert!(guard.closed && guard.frames_failed, "{label}");
      }
    }
  }
}
