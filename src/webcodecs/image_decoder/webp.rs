//! The read of a WebP

use super::init::ImageDecoderData;
use super::layered::{
  LayeredDraw, LayeredPlan, LayeredRead, PlannedFrame, kept_frame, layered_track,
};
use super::state::{CachedFrame, ImageDecoderInner, WebpHeader, WebpState};
use crate::webcodecs::webp::{self, DemuxState};

/// Read a WebP like Chrome (Blink's WEBPImageDecoder::UpdateDemuxer over `webp::demux`), under
/// the decoder's lock
pub(super) fn read_webp(guard: &mut ImageDecoderInner, data_complete: bool) -> LayeredRead {
  let rgb_decode = guard.rgb_decode;
  let ImageDecoderInner {
    data,
    layered,
    cached_frames,
    cache_epoch,
    ..
  } = guard;
  let ImageDecoderData::Vec(data) = data else {
    return LayeredRead::Wait;
  };
  let state = &mut layered.webp;
  let fail = |state: &WebpState| match state.header {
    None => LayeredRead::RejectMetadata { at_end: true },
    Some(_) => LayeredRead::FailDecoder,
  };
  let (demux, demux_state) = webp::demux(data);
  // A bare bitstream can be valid with fewer than 20 bytes; RIFF and raw chunks still wait for
  // their header and chunk header.
  if data.len() < 20
    && !demux
      .as_ref()
      .is_some_and(|demux| webp::bare_bitstream(data, demux))
  {
    return if data_complete {
      fail(state)
    } else {
      LayeredRead::Wait
    };
  }
  let fresh = data.len() != state.parsed_len || state.lost;
  state.parsed_len = data.len();
  let truncated = data_complete && fresh && demux_state != DemuxState::Done;
  let demux = match demux {
    Some(demux) if demux_state >= DemuxState::ParsedHeader && !truncated => demux,
    demux => {
      state.lost = demux.is_none();
      if truncated {
        return fail(state);
      }
      // ImageDecoderCore: no header once all the data is here fails the metadata
      if state.header.is_none() && data_complete {
        return LayeredRead::RejectMetadata { at_end: true };
      }
      return if state.header.is_some() {
        LayeredRead::Keep
      } else {
        LayeredRead::Wait
      };
    }
  };
  state.lost = false;
  state.unnumbered = false;
  if demux.frames.is_empty() {
    // the frame data has not arrived
    if state.header.is_none() && data_complete {
      return LayeredRead::RejectMetadata { at_end: true };
    }
    return LayeredRead::Wait;
  }
  let (width, height) = (demux.canvas_width as u32, demux.canvas_height as u32);
  let header = match state.header {
    Some(header) => header,
    None => {
      // ImageDecoder::SetSize: 4 bytes a pixel must fit an int32
      if u64::from(width) * u64::from(height) * 4 > i32::MAX as u64 {
        return LayeredRead::RejectMetadata {
          at_end: data_complete,
        };
      }
      let flags = demux.flags;
      let repetition = (flags & webp::ANIMATION_FLAG != 0).then(|| match demux.loop_count {
        0 => f64::INFINITY,
        n => f64::from(n - 1),
      });
      // a still image without alpha: the features of the data so far must read
      if flags & (webp::ANIMATION_FLAG | webp::ALPHA_FLAG) == 0 && webp::features(data).is_err() {
        return LayeredRead::RejectMetadata {
          at_end: data_complete,
        };
      }
      let header = WebpHeader {
        flags,
        repetition,
        simple_lossy: webp_is_simple_lossy(data),
      };
      state.header = Some(header);
      header
    }
  };
  let count = demux.frames.len();
  let track = layered_track(count, header.repetition);
  let epoch = *cache_epoch;
  let data_len = data.len();
  // Blink fails the decode of the last frame once all the data is here and the file is cut short
  // (WEBPImageDecoder::Decode), but not on its YUV path
  let truncated_last = data_complete && demux_state != DemuxState::Done;
  if header.flags & webp::ANIMATION_FLAG == 0 {
    let yuv = header.simple_lossy && !rgb_decode;
    let frame = &demux.frames[0];
    let planned = if frame.frame_num == 0 && !data_complete {
      // The image chunk header only: Blink finds no frame 1 in the demuxer (WebPDemuxGetFrame),
      // and fails a decode() made now (`WebpState::unnumbered`). The frame waits for more data.
      state.unnumbered = true;
      PlannedFrame::Ready(CachedFrame::Pending)
    } else if frame.frame_num == 0 || (truncated_last && !yuv) {
      PlannedFrame::Ready(CachedFrame::Failed { required: None })
    } else if webp::image_complete(data, &demux, data_complete) {
      match kept_frame(cached_frames.as_ref(), 0) {
        Some(kept) => PlannedFrame::Ready(kept),
        None => PlannedFrame::Decode(webp::image_still(data, &demux)),
      }
    } else if data_complete {
      PlannedFrame::Ready(CachedFrame::Failed { required: None })
    } else {
      PlannedFrame::Ready(CachedFrame::Pending)
    };
    return LayeredRead::Frames(LayeredPlan {
      epoch,
      data_len,
      track,
      frames: vec![planned],
      draw: LayeredDraw::WebpStill {
        alpha: header.flags & webp::ALPHA_FLAG != 0,
        yuv,
      },
    });
  }
  let anim = webp::anim_frames(&demux);
  let alpha = webp::frame_alpha(&anim, header.flags, width, height);
  let mut frames: Vec<PlannedFrame> = Vec::with_capacity(count);
  for (i, frame) in demux.frames.iter().enumerate() {
    let required = anim[i]
      .required
      .filter(|&r| matches!(frames[r], PlannedFrame::Ready(CachedFrame::Failed { .. })));
    let planned = if (truncated_last && i + 1 == count) || !frame.complete {
      // Blink fails a counted frame whose data is not complete (WebPIUpdate)
      CachedFrame::Failed { required }
    } else if let Some(kept) = kept_frame(cached_frames.as_ref(), i) {
      kept
    } else if required.is_some() {
      CachedFrame::Failed { required }
    } else {
      frames.push(PlannedFrame::Decode(webp::frame_still(data, frame)));
      continue;
    };
    frames.push(PlannedFrame::Ready(planned));
  }
  LayeredRead::Frames(LayeredPlan {
    epoch,
    data_len,
    track,
    frames,
    draw: LayeredDraw::WebpAnim {
      width,
      height,
      frames: anim,
      alpha,
    },
  })
}

/// Whether a WebP is simple lossy: its first chunk is VP8, so it has no VP8X header (Blink's
/// IsSimpleLossyWebPImage). Chrome decodes only these to YUV planes.
pub(super) fn webp_is_simple_lossy(data: &[u8]) -> bool {
  data.len() >= 20 && data.starts_with(b"RIFF") && &data[8..16] == b"WEBPVP8 "
}

#[cfg(test)]
mod tests {
  use super::super::decode::{FrameCall, cache_decoded_frames};
  use super::super::init::ImageDecoderData;
  use super::super::state::ImageDecoderInner;
  use super::super::testing::{decode_elsewhere, layered_decoder, reason, track_of};
  use super::webp_is_simple_lossy;
  use crate::ffi::AVCodecID;
  use std::sync::atomic::Ordering;
  use std::sync::{Arc, Mutex};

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
    let inner = layered_decoder(&data[..cut], AVCodecID::Webp, true);
    assert_eq!(
      reason(cache_decoded_frames(&inner, FrameCall::Probe, false, false)),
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
          let mut guard = inner.lock().unwrap();
          guard.data = ImageDecoderData::Vec(data.to_vec());
          guard.all_data = true;
        }
        assert_eq!(
          reason(cache_decoded_frames(&inner, FrameCall::Probe, false, false)),
          "ok",
          "{label}"
        );
        assert_eq!(
          reason(cache_decoded_frames(&inner, FrameCall::Probe, true, true)),
          "ok",
          "{label}"
        );
        inner
          .lock()
          .unwrap()
          .complete
          .store(true, Ordering::Release);
        assert_eq!(decode_elsewhere(&inner, 0), "frame", "{label}");
        assert!(!inner.lock().unwrap().closed, "{label}");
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
        let guard = inner.lock().unwrap();
        assert!(guard.closed && guard.frames_failed, "{label}");
      }
    }
  }
}
