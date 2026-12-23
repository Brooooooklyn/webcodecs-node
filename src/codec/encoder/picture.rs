//! Brings pictures into the size, format and sample range an encoder takes.

use crate::codec::scaler::ScaleAlgorithm;
use crate::codec::{CodecResult, Frame, Scaler};
use crate::ffi::{AVColorRange, AVPixelFormat};

use super::settings::{Chroma, ColorTags, VideoEncoderSettings};

pub fn is_rgb(format: AVPixelFormat) -> bool {
  use AVPixelFormat::{
    Abgr, Argb, Bgr0, Bgr24, Bgra, Gbrp, Gbrp10le, Gbrp12le, Rgb0, Rgb24, Rgb48be, Rgba, Rgba64be,
  };
  matches!(
    format,
    Rgba
      | Bgra
      | Rgb0
      | Bgr0
      | Argb
      | Abgr
      | Rgb24
      | Bgr24
      | Rgb48be
      | Rgba64be
      | Gbrp
      | Gbrp10le
      | Gbrp12le
  )
}

/// Keeps the scaler of the last conversion.
#[derive(Default)]
pub struct PictureConverter {
  cached: Option<(Scaler, ColorTags)>,
}

impl PictureConverter {
  /// A reference to `frame` in the size and format the encoder takes, converted only if needed.
  pub fn convert(
    &mut self,
    frame: &Frame,
    color: ColorTags,
    settings: &VideoEncoderSettings,
    format: AVPixelFormat,
  ) -> CodecResult<Frame> {
    let from = (frame.format(), frame.width(), frame.height());
    let to = (format, settings.width, settings.height);
    if from == to {
      let mut frame = frame.shallow_clone()?;
      if settings.bit_depth > 8 {
        clamp_samples(&mut frame, settings)?;
      }
      return Ok(frame);
    }
    if let Some((scaler, scaler_color)) = &self.cached
      && *scaler_color == color
      && from == (scaler.src_format(), scaler.src_width(), scaler.src_height())
      && to == (scaler.dst_format(), scaler.dst_width(), scaler.dst_height())
    {
      return scaler.scale_alloc(frame);
    }
    let mut scaler = Scaler::new(
      from.1,
      from.2,
      from.0,
      to.1,
      to.2,
      to.0,
      ScaleAlgorithm::Bilinear,
    )?;
    let full = color.range == AVColorRange::Jpeg;
    scaler.set_color(color.matrix, full || is_rgb(from.0), full)?;
    let converted = scaler.scale_alloc(frame);
    self.cached = Some((scaler, color));
    converted
  }
}

/// Bring samples of a planar picture back into the range of their bit depth. Applications may
/// leave anything in the upper bits, and x264 then loops forever on costs that are not numbers.
fn clamp_samples(frame: &mut Frame, settings: &VideoEncoderSettings) -> CodecResult<()> {
  let limit = (1u16 << settings.bit_depth) - 1;
  let (width, height) = (settings.width as usize, settings.height as usize);
  let chroma = match settings.chroma {
    Chroma::Yuv420 => (width.div_ceil(2), height.div_ceil(2)),
    Chroma::Yuv422 => (width.div_ceil(2), height),
    Chroma::Yuv444 => (width, height),
  };
  let rows = [(width, height), chroma, chroma, (width, height)]
    .into_iter()
    .take(if settings.alpha { 4 } else { 3 })
    .enumerate()
    .flat_map(|(plane, (width, height))| (0..height).map(move |row| (plane, row, width)));

  let in_range = |(plane, row, width): (usize, usize, usize)| {
    // The planes of a frame in this format have these sizes.
    let samples = unsafe {
      let start = frame
        .data(plane)
        .offset(row as isize * frame.linesize(plane) as isize);
      std::slice::from_raw_parts(start.cast::<u16>(), width)
    };
    samples.iter().fold(0, |bits, sample| bits | sample) <= limit
  };
  if rows.clone().all(in_range) {
    return Ok(());
  }

  frame.make_writable()?;
  for (plane, row, width) in rows {
    let stride = frame.linesize(plane) as isize;
    let samples = unsafe {
      let start = frame.data_mut(plane).offset(row as isize * stride);
      std::slice::from_raw_parts_mut(start.cast::<u16>(), width)
    };
    for sample in samples {
      *sample = (*sample).min(limit);
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::{VideoCodec, test_settings};

  fn samples(frame: &mut Frame, plane: usize, row: usize, width: usize) -> &mut [u16] {
    let stride = frame.linesize(plane) as usize;
    unsafe { std::slice::from_raw_parts_mut(frame.data_mut(plane).add(row * stride).cast(), width) }
  }

  #[test]
  fn samples_stay_inside_their_bit_depth() {
    for (bit_depth, chroma, chroma_width, chroma_height) in [
      (10, Chroma::Yuv420, 17, 9),
      (10, Chroma::Yuv422, 17, 18),
      (12, Chroma::Yuv444, 34, 18),
    ] {
      let settings = VideoEncoderSettings {
        width: 34,
        height: 18,
        profile: 2,
        bit_depth,
        chroma,
        ..test_settings(VideoCodec::Av1)
      };
      let format = settings.pixel_format();
      let limit = (1 << bit_depth) - 1;
      let mut frame = Frame::new_video(34, 18, format).unwrap();
      for (plane, width, height) in [
        (0, 34, 18),
        (1, chroma_width, chroma_height),
        (2, chroma_width, chroma_height),
      ] {
        for row in 0..height {
          samples(&mut frame, plane, row, width).fill(limit);
        }
      }
      let mut converter = PictureConverter::default();
      let mut convert = |frame: &Frame| {
        converter
          .convert(frame, ColorTags::default(), &settings, format)
          .unwrap()
      };
      assert_eq!(convert(&frame).data(0), frame.data(0), "nothing to copy");

      for (plane, row, width) in [(0, 17, 34), (2, chroma_height - 1, chroma_width)] {
        samples(&mut frame, plane, row, width)[width - 1] = limit + 1;
        let mut converted = convert(&frame);
        assert_eq!(samples(&mut converted, plane, row, width)[width - 1], limit);
        assert_eq!(samples(&mut frame, plane, row, width)[width - 1], limit + 1);
        samples(&mut frame, plane, row, width)[width - 1] = limit;
      }
    }
  }
}
