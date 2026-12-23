//! The read of a PNG

use super::init::ImageDecoderData;
use super::layered::{
  LayeredDraw, LayeredPlan, LayeredRead, PlannedFrame, kept_frame, layered_track,
};
use super::state::{CachedFrame, ImageDecoderInner};
use crate::webcodecs::apng::{self, PngParse};

/// Read a PNG like Chrome (see `apng`), under the decoder's lock
pub(super) fn read_png(
  guard: &mut ImageDecoderInner,
  data_complete: bool,
  stream_ended: bool,
) -> LayeredRead {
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
  let mut layout = match apng::parse_with(data, &mut layered.crc) {
    // Chrome fails a header that the data ends before
    PngParse::Incomplete if data_complete => return LayeredRead::RejectMetadata { at_end: true },
    PngParse::Incomplete => return LayeredRead::Wait,
    PngParse::Bad => {
      return LayeredRead::RejectMetadata {
        at_end: stream_ended,
      };
    }
    PngParse::Ready(layout) => layout,
  };
  layout.resolve();
  let repetition = match layout.repetition {
    apng::Repetition::None => None,
    apng::Repetition::Once => Some(0.0),
    apng::Repetition::Infinite => Some(f64::INFINITY),
    apng::Repetition::Count(n) => Some(f64::from(n)),
  };
  let mut frames: Vec<PlannedFrame> = Vec::with_capacity(layout.frames.len());
  let failed = |frames: &[PlannedFrame], r: Option<usize>| {
    r.filter(|&r| matches!(frames[r], PlannedFrame::Ready(CachedFrame::Failed { .. })))
  };
  for (i, frame) in layout.frames.iter().enumerate() {
    let required = failed(&frames, frame.required);
    let planned = match frame.state {
      apng::DataState::Failed => CachedFrame::Failed { required },
      apng::DataState::Incomplete if data_complete => CachedFrame::Failed { required },
      apng::DataState::Incomplete => CachedFrame::Pending,
      apng::DataState::Complete => match kept_frame(cached_frames.as_ref(), i) {
        Some(kept) => kept,
        // drawn on a frame that fails: it fails too
        None if required.is_some() => CachedFrame::Failed { required },
        None => {
          frames.push(PlannedFrame::Decode(layout.still_png(data, i)));
          continue;
        }
      },
    };
    frames.push(PlannedFrame::Ready(planned));
  }
  LayeredRead::Frames(LayeredPlan {
    epoch: *cache_epoch,
    data_len: data.len(),
    track: layered_track(layout.frames.len(), repetition),
    frames,
    draw: LayeredDraw::Png(layout),
  })
}
