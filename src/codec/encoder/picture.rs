//! Brings pictures into the size, format and sample range an encoder takes.

use pixel_simd::yuv420::{ChromaRow, RgbToYuv, fourth_bytes};

use crate::codec::{CodecResult, Frame, Scaler};
use crate::ffi::{AVColorRange, AVColorSpace, AVPixelFormat};

use super::settings::{ColorTags, VideoEncoderSettings};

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

/// What takes `from` to the 8-bit 4:2:0 format `to` without swscale, which needs five times as long
/// for this. `None` for other formats.
fn direct_matrix(from: AVPixelFormat, to: AVPixelFormat, color: ColorTags) -> Option<RgbToYuv> {
  use AVPixelFormat::{Bgr0, Bgra, Nv12, Rgb0, Rgba, Yuv420p, Yuva420p};
  let bgr = match from {
    Rgba | Rgb0 => false,
    Bgra | Bgr0 => true,
    _ => return None,
  };
  let (red, blue) = match color.matrix {
    AVColorSpace::Bt709 => (0.2126, 0.0722),
    AVColorSpace::Smpte170m => (0.299, 0.114),
    AVColorSpace::Bt2020Ncl => (0.2627, 0.0593),
    _ => return None,
  };
  matches!(to, Yuv420p | Yuva420p | Nv12)
    .then(|| RgbToYuv::new(red, blue, color.range == AVColorRange::Jpeg, bgr))
}

/// `frame`, in a format of `direct_matrix`, in `format`.
fn convert_rgb(frame: &Frame, matrix: &RgbToYuv, format: AVPixelFormat) -> CodecResult<Frame> {
  let (width, height) = (frame.width() as usize, frame.height() as usize);
  let has_alpha = matches!(frame.format(), AVPixelFormat::Rgba | AVPixelFormat::Bgra);
  let mut out = Frame::new_video(frame.width(), frame.height(), format)?;
  let planes = [0, 1, 2, 3].map(|plane| (out.data_mut(plane), out.linesize(plane) as isize));
  // SAFETY (of both): the frames have these rows, and no two of them overlap. The stride of
  // the source can be negative.
  let source = |row: usize| unsafe {
    let start = frame
      .data(0)
      .offset(row as isize * frame.linesize(0) as isize);
    std::slice::from_raw_parts(start, 4 * width)
  };
  let target = |plane: usize, row: usize, len: usize| unsafe {
    let (data, stride) = planes[plane];
    std::slice::from_raw_parts_mut(data.offset(row as isize * stride), len)
  };

  for top in (0..height).step_by(2) {
    let rows = [top, (top + 1).min(height - 1)];
    for row in rows[0]..=rows[1] {
      matrix.luma(source(row), target(0, row, width));
      if format == AVPixelFormat::Yuva420p {
        let alpha = target(3, row, width);
        if has_alpha {
          fourth_bytes(source(row), alpha);
        } else {
          alpha.fill(255);
        }
      }
    }
    let samples = width.div_ceil(2);
    let chroma = if format == AVPixelFormat::Nv12 {
      ChromaRow::Interleaved(target(1, top / 2, 2 * samples))
    } else {
      ChromaRow::Planar(target(1, top / 2, samples), target(2, top / 2, samples))
    };
    matrix.chroma(rows.map(source), width, chroma);
  }
  Ok(out)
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
    let clamped = clamp_samples(frame)?;
    let frame = &clamped;
    let from = (frame.format(), frame.width(), frame.height());
    let to = (format, settings.width, settings.height);
    if from == to {
      return Ok(clamped);
    }
    if (from.1, from.2) == (to.1, to.2)
      && let Some(matrix) = direct_matrix(from.0, to.0, color)
    {
      return convert_rgb(frame, &matrix, format);
    }
    if let Some((scaler, scaler_color)) = &self.cached
      && *scaler_color == color
      && from == (scaler.src_format(), scaler.src_width(), scaler.src_height())
      && to == (scaler.dst_format(), scaler.dst_width(), scaler.dst_height())
    {
      return scaler.scale_alloc(frame);
    }
    let mut scaler = Scaler::new(from.1, from.2, from.0, to.1, to.2, to.0)?;
    let full = color.range == AVColorRange::Jpeg;
    scaler.set_color(color.matrix, full || is_rgb(from.0), full)?;
    let converted = scaler.scale_alloc(frame);
    self.cached = Some((scaler, color));
    converted
  }
}

/// `frame` with every sample inside its bit depth. Applications may leave anything in the upper
/// bits: swscale and the encoders take that for other samples, and x264 then loops for ever on costs
/// that are not numbers.
fn clamp_samples(frame: &Frame) -> CodecResult<Frame> {
  let mut clamped = frame.shallow_clone()?;
  let Some((limit, planes)) = frame.high_depth() else {
    return Ok(clamped);
  };
  let in_range = (0..planes).all(|plane| {
    rows(frame, plane).all(|row| {
      let samples = row
        .as_chunks()
        .0
        .iter()
        .map(|&sample| u16::from_ne_bytes(sample));
      samples.fold(0, |bits, sample| bits | sample) <= limit
    })
  });
  if !in_range {
    clamped.make_writable()?;
    for plane in 0..planes {
      let row_len = clamped.row_len(plane).unwrap_or(0);
      let stride = clamped.linesize(plane) as usize;
      let data = clamped.plane_data_mut(plane).unwrap_or_default();
      for row in data.chunks_mut(stride.max(1)) {
        for sample in row[..row_len].as_chunks_mut().0 {
          *sample = u16::from_ne_bytes(*sample).min(limit).to_ne_bytes();
        }
      }
    }
  }
  Ok(clamped)
}

/// The samples of a plane, without the padding of its rows
fn rows(frame: &Frame, plane: usize) -> impl Iterator<Item = &[u8]> {
  let row_len = frame.row_len(plane).unwrap_or(0);
  let data = frame.plane_data(plane).unwrap_or_default();
  data
    .chunks((frame.linesize(plane) as usize).max(1))
    .map(move |row| &row[..row_len])
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::encoder::{Chroma, VideoCodec, test_settings};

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

  #[test]
  fn samples_above_their_bit_depth_are_white_in_other_formats_too() {
    use AVPixelFormat::{
      Yuv420p10le, Yuv420p12le, Yuv422p10le, Yuv444p12le, Yuva420p10le, Yuva422p10le,
    };
    let settings = VideoEncoderSettings {
      width: 34,
      height: 18,
      ..test_settings(VideoCodec::Hevc)
    };
    for from in [
      Yuv420p10le,
      Yuv420p12le,
      Yuv422p10le,
      Yuv444p12le,
      Yuva420p10le,
      Yuva422p10le,
    ] {
      let mut frame = Frame::new_video(34, 18, from).unwrap();
      for plane in 0..4 {
        for byte in frame.plane_data_mut(plane).unwrap_or_default() {
          *byte = 0x29;
        }
      }
      let convert = |to: AVPixelFormat| {
        let color = ColorTags::default();
        let converter = &mut PictureConverter::default();
        converter.convert(&frame, color, &settings, to).unwrap()
      };
      assert_eq!(samples(&mut convert(Yuv420p10le), 0, 17, 34), [1023; 34]);
      let eight_bits = convert(Yuv420p);
      let last_row = rows(&eight_bits, 0).last();
      assert_eq!(last_row, Some([255; 34].as_slice()), "{from:?}");
    }
  }

  use AVPixelFormat::{Bgr0, Bgra, Nv12, Rgb0, Rgba, Yuv420p, Yuva420p};

  /// Noise, which leaves no two samples alike.
  fn noise(width: u32, height: u32, format: AVPixelFormat) -> Frame {
    let mut frame = Frame::new_video(width, height, format).unwrap();
    let mut state = 1u32;
    for byte in frame.plane_data_mut(0).unwrap() {
      state = state.wrapping_mul(0x915F_77F5).wrapping_add(1);
      *byte = (state >> 24) as u8;
    }
    frame
  }

  fn converted(frame: &Frame, matrix: AVColorSpace, format: AVPixelFormat) -> Frame {
    let settings = VideoEncoderSettings {
      width: frame.width(),
      height: frame.height(),
      ..test_settings(VideoCodec::H264)
    };
    let color = ColorTags {
      matrix,
      range: AVColorRange::Mpeg,
      ..Default::default()
    };
    PictureConverter::default()
      .convert(frame, color, &settings, format)
      .unwrap()
  }

  /// Every sample, one plane after the other, U and V apart also in NV12
  fn all_samples(frame: &Frame) -> Vec<u8> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = Vec::new();
    let mut take = |plane: usize, start: usize, step: usize, width: usize, height: usize| {
      let stride = frame.linesize(plane) as usize;
      for row in frame.plane_data(plane).unwrap().chunks(stride).take(height) {
        out.extend(row.iter().skip(start).step_by(step).take(width));
      }
    };
    take(0, 0, 1, width, height);
    if frame.format() == Nv12 {
      take(1, 0, 2, cw, ch);
      take(1, 1, 2, cw, ch);
    } else {
      take(1, 0, 1, cw, ch);
      take(2, 0, 1, cw, ch);
    }
    if frame.format() == Yuva420p {
      take(3, 0, 1, width, height);
    }
    out
  }

  /// What `all_samples` would give in real numbers, chroma from the mean of 2x2 pixels
  fn reference(frame: &Frame, (kr, kb): (f64, f64)) -> Vec<f64> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let (data, stride) = (frame.plane_data(0).unwrap(), frame.linesize(0) as usize);
    let bgr = matches!(frame.format(), Bgra | Bgr0);
    let rgb = |x: usize, y: usize| {
      let px = &data[y.min(height - 1) * stride + 4 * x.min(width - 1)..];
      let [r, b] = if bgr { [2, 0] } else { [0, 2] };
      [r, 1, b].map(|byte| f64::from(px[byte]) / 255.0)
    };
    let luma = |[r, g, b]: [f64; 3]| kr * r + (1.0 - kr - kb) * g + kb * b;
    let pixels =
      |columns: usize, rows: usize| (0..rows).flat_map(move |y| (0..columns).map(move |x| (x, y)));
    let mut out: Vec<f64> = pixels(width, height)
      .map(|(x, y)| 16.0 + 219.0 * luma(rgb(x, y)))
      .collect();
    for (byte, scale) in [(2, 1.0 - kb), (0, 1.0 - kr)] {
      out.extend(pixels(width.div_ceil(2), height.div_ceil(2)).map(|(x, y)| {
        let square = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| rgb(2 * x + i, 2 * y + j));
        let mean = [0, 1, 2].map(|c| square.iter().map(|px| px[c]).sum::<f64>() / 4.0);
        128.0 + 224.0 * (mean[byte] - luma(mean)) / scale / 2.0
      }));
    }
    let alpha = matches!(frame.format(), Rgba | Bgra);
    out.extend(pixels(width, height).map(|(x, y)| match alpha {
      true => f64::from(data[y * stride + 4 * x + 3]),
      false => 255.0,
    }));
    out
  }

  #[test]
  fn rgb_becomes_the_nearest_420() {
    for (width, height) in [
      (1, 1),
      (2, 1),
      (1, 2),
      (5, 3),
      (34, 18),
      (99, 7),
      (322, 180),
    ] {
      for from in [Rgba, Bgra, Rgb0, Bgr0] {
        let frame = noise(width, height, from);
        for (matrix, weights) in [
          (AVColorSpace::Bt709, (0.2126, 0.0722)),
          (AVColorSpace::Smpte170m, (0.299, 0.114)),
          (AVColorSpace::Bt2020Ncl, (0.2627, 0.0593)),
        ] {
          let want = reference(&frame, weights);
          for to in [Yuv420p, Yuva420p, Nv12] {
            let got = all_samples(&converted(&frame, matrix, to));
            for (index, (got, want)) in got.iter().zip(&want).enumerate() {
              assert!(
                (f64::from(*got) - want).abs() < 0.52,
                "{width}x{height} {from:?} to {to:?}, {matrix:?}: sample {index} is {got}, not {want}"
              );
            }
          }
        }
      }
    }
  }

  #[test]
  fn rgb_is_read_from_any_rows() {
    let picture = noise(99, 35, Rgba);
    let mut cropped = noise(140, 60, Rgba);
    cropped.draw(&picture, 6, 4).unwrap();
    cropped.crop(6, 4, 99, 35).unwrap();
    assert_ne!(cropped.linesize(0), picture.linesize(0));

    let mut upside_down = Frame::new_video(99, 35, Rgba).unwrap();
    let stride = picture.linesize(0) as usize;
    let rows = upside_down.plane_data_mut(0).unwrap().chunks_mut(stride);
    for (to, from) in rows.zip(picture.plane_data(0).unwrap().chunks(stride).rev()) {
      to[..4 * 99].copy_from_slice(&from[..4 * 99]);
    }
    // An AVFrame starts with 8 data pointers and 8 strides.
    unsafe {
      let last = upside_down.data_mut(0).add(34 * stride);
      let fields = upside_down.as_mut_ptr().cast::<*mut u8>();
      fields.write(last);
      fields.add(8).cast::<i32>().write(-(stride as i32));
    }
    assert_eq!(upside_down.linesize(0), -(stride as i32));

    for to in [Yuva420p, Nv12] {
      let want = all_samples(&converted(&picture, AVColorSpace::Bt709, to));
      for frame in [&cropped, &upside_down] {
        let got = all_samples(&converted(frame, AVColorSpace::Bt709, to));
        assert_eq!(got, want);
      }
    }
  }
}
