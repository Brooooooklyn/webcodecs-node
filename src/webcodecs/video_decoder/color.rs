//! The colour space of decoded frames.
//!
//! It comes from the stream, the config's `colorSpace` and the codec string, by the rules of
//! Chrome's decoders. A description (primaries, transfer and matrix) counts as a whole there: one
//! with a gap is no description, and the next source takes over. Without any, video is BT.709.
//!
//! In three cases Chrome contradicts the stream or the application, and this does not:
//! - A complete `colorSpace` in the config beats the stream for every codec, as the specification
//!   says. Chrome does that for VP8 and VP9 only.
//! - The colours in a VP9 stream beat the BT.709 that a config means when it says nothing.
//! - Full range in the stream stays when it says nothing else. Those pictures are JPEG-like, which
//!   Chrome knows for H.264 only.

use crate::codec::Frame;
use crate::ffi::{
  AVCodecID, AVColorPrimaries as Primaries, AVColorRange as Range, AVColorSpace as Matrix,
  AVColorTransferCharacteristic as Transfer,
};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::bitstream::codec_string::ColorFields;
use crate::webcodecs::video_frame::{VideoColorSpaceInit, color_range};

/// What the application says about the colours.
#[derive(Debug, Clone, Default)]
pub(super) struct DeclaredColor {
  /// `colorSpace` of the config
  pub(super) config: Option<VideoColorSpaceInit>,
  pub(super) codec_string: ColorFields,
}

/// The four tags of a frame. A codec string of `2.2.2` and a config without members are unspecified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Color {
  primaries: Primaries,
  transfer: Transfer,
  matrix: Matrix,
  range: Range,
}

const BT709: Color = Color {
  primaries: Primaries::Bt709,
  transfer: Transfer::Bt709,
  matrix: Matrix::Bt709,
  range: Range::Mpeg,
};

const JPEG: Color = Color {
  primaries: Primaries::Bt709,
  transfer: Transfer::Iec61966_2_1,
  matrix: Matrix::Smpte170m,
  range: Range::Jpeg,
};

impl Color {
  fn of_frame(frame: &Frame) -> Self {
    Self {
      primaries: frame.color_primaries(),
      transfer: frame.color_trc(),
      matrix: frame.colorspace(),
      range: frame.color_range(),
    }
  }

  fn of_config(init: &VideoColorSpaceInit) -> Self {
    Self {
      primaries: init
        .primaries
        .map(|value| value.to_av())
        .unwrap_or_default(),
      transfer: init.transfer.map(|value| value.to_av()).unwrap_or_default(),
      matrix: init.matrix.map(|value| value.to_av()).unwrap_or_default(),
      range: init.full_range.map(color_range).unwrap_or_default(),
    }
  }

  fn of_codec_string(fields: ColorFields) -> Self {
    Self {
      primaries: Primaries::from_code(fields.primaries.into()),
      transfer: Transfer::from_code(fields.transfer.into()),
      matrix: Matrix::from_code(fields.matrix.into()),
      range: color_range(fields.full_range),
    }
  }

  /// Whether it says what the samples stand for. Chrome does not know constant luminance.
  fn is_described(&self) -> bool {
    self.primaries != Primaries::Unspecified
      && self.transfer != Transfer::Unspecified
      && !matches!(self.matrix, Matrix::Unspecified | Matrix::Bt2020Cl)
  }

  fn put(self, frame: &mut Frame) {
    frame.set_color_primaries(self.primaries);
    frame.set_color_trc(self.transfer);
    frame.set_colorspace(self.matrix);
    frame.set_color_range(self.range);
  }
}

/// Gives a decoded frame, which already has its `format`, its colour space.
pub(super) fn complete_color(
  codec: AVCodecID,
  declared: &DeclaredColor,
  frame: &mut Frame,
  format: VideoPixelFormat,
) {
  let stream = stream_color(codec, Color::of_frame(frame), format);
  let config = declared.config.as_ref().map(Color::of_config);
  let string = Some(declared.codec_string)
    .filter(|fields| *fields != ColorFields::default())
    .map(Color::of_codec_string);
  // The one field of a VP9 stream cannot say PQ or HLG.
  let better = string.filter(|string| codec == AVCodecID::Vp9 && string.is_described());

  let color = match config {
    Some(config) if config.is_described() && config.range != Range::Unspecified => config,
    None if let Some(better) = better => better,
    _ if stream.is_described() => stream,
    Some(config) if config.range == Range::Unspecified => Color {
      range: stream.range,
      ..config
    },
    Some(config) => config,
    None => match string {
      Some(string) => string,
      None if stream.range == Range::Jpeg => JPEG,
      None => BT709,
    },
  };
  color.put(frame);
}

/// What the stream says, where FFmpeg tells it in another way than Chrome's decoders.
fn stream_color(codec: AVCodecID, mut color: Color, format: VideoPixelFormat) -> Color {
  match (codec, color.matrix) {
    // FFmpeg takes the clamping type for a range, and always reports BT.601. VP8 has neither.
    (AVCodecID::Vp8, _) => {
      color.matrix = Matrix::Unspecified;
      color.range = Range::Mpeg;
    }
    // Some H.264 streams say GBR and are ordinary YUV (https://crbug.com/1067377).
    (_, Matrix::Rgb) if !can_hold_rgb(format) => return BT709,
    // RGB needs no matrix to be understood, so its description has no gap.
    (_, Matrix::Rgb) => {
      if color.primaries == Primaries::Unspecified {
        color.primaries = Primaries::Bt709;
      }
      if color.transfer == Transfer::Unspecified {
        color.transfer = Transfer::Iec61966_2_1;
      }
    }
    (AVCodecID::Vp9, matrix) => {
      (color.primaries, color.transfer, color.matrix) = vp9_color(matrix, format);
    }
    _ => {}
  }
  color
}

/// Whether the three components of RGB fit in, each with all samples.
fn can_hold_rgb(format: VideoPixelFormat) -> bool {
  use VideoPixelFormat as F;
  matches!(
    format,
    F::I444
      | F::I444A
      | F::I444P10
      | F::I444AP10
      | F::I444P12
      | F::RGBA
      | F::RGBX
      | F::BGRA
      | F::BGRX
  )
}

/// A VP9 stream has one colour space field (VP9 spec, 7.2.2), which stands for all three. FFmpeg
/// only gives the matrix.
fn vp9_color(matrix: Matrix, format: VideoPixelFormat) -> (Primaries, Transfer, Matrix) {
  match matrix {
    // CS_BT_601 and CS_SMPTE_170 are the same colours.
    Matrix::Bt470bg | Matrix::Smpte170m => {
      (Primaries::Smpte170m, Transfer::Smpte170m, Matrix::Smpte170m)
    }
    Matrix::Smpte240m => (Primaries::Smpte240m, Transfer::Smpte240m, Matrix::Smpte240m),
    Matrix::Bt709 => (Primaries::Bt709, Transfer::Bt709, Matrix::Bt709),
    Matrix::Bt2020Ncl => {
      use VideoPixelFormat as F;
      let transfer = match format {
        F::I420P12 | F::I422P12 | F::I444P12 => Transfer::Bt2020_12,
        F::I420P10 | F::I420AP10 | F::I422P10 | F::I444P10 => Transfer::Bt2020_10,
        _ => Transfer::Bt709,
      };
      (Primaries::Bt2020, transfer, Matrix::Bt2020Ncl)
    }
    _ => Default::default(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::webcodecs::video_frame::{
    VideoColorPrimaries, VideoMatrixCoefficients, VideoTransferCharacteristics,
  };

  /// Primaries, transfer and matrix codes, and full range or not
  type Codes = (i32, i32, i32, Option<bool>);

  const NONE: Codes = (2, 2, 2, None);

  /// The colours of a frame that a decoder gave with the tags `stream`.
  fn completed(
    codec: AVCodecID,
    format: VideoPixelFormat,
    stream: Codes,
    declared: DeclaredColor,
  ) -> Codes {
    let mut frame = Frame::new().unwrap();
    Color {
      primaries: Primaries::from_code(stream.0),
      transfer: Transfer::from_code(stream.1),
      matrix: Matrix::from_code(stream.2),
      range: stream.3.map(color_range).unwrap_or_default(),
    }
    .put(&mut frame);
    complete_color(codec, &declared, &mut frame, format);
    let color = Color::of_frame(&frame);
    let full = match color.range {
      Range::Unspecified => None,
      range => Some(range == Range::Jpeg),
    };
    (
      color.primaries as i32,
      color.transfer as i32,
      color.matrix as i32,
      full,
    )
  }

  fn from_stream(codec: AVCodecID, stream: Codes) -> Codes {
    completed(
      codec,
      VideoPixelFormat::I420,
      stream,
      DeclaredColor::default(),
    )
  }

  #[test]
  fn a_stream_without_colours_is_bt709() {
    for codec in [AVCodecID::H264, AVCodecID::Hevc, AVCodecID::Av1] {
      // A description with a gap is none.
      for (p, t, m) in [
        (2, 2, 2),
        (9, 2, 2),
        (2, 16, 2),
        (2, 2, 5),
        (1, 1, 2),
        (9, 2, 9),
      ] {
        for range in [None, Some(false)] {
          let color = from_stream(codec, (p, t, m, range));
          assert_eq!(color, (1, 1, 1, Some(false)), "{codec:?} {p} {t} {m}");
        }
      }
      assert_eq!(
        from_stream(codec, (2, 2, 2, Some(true))),
        (1, 13, 6, Some(true))
      );
      // Constant luminance
      assert_eq!(
        from_stream(codec, (9, 16, 10, None)),
        (1, 1, 1, Some(false))
      );
      for whole in [
        (6, 6, 6, Some(true)),
        (9, 16, 9, Some(false)),
        (4, 4, 4, None),
      ] {
        assert_eq!(from_stream(codec, whole), whole);
      }
    }
  }

  #[test]
  fn vp8_says_nothing_about_colours() {
    // What FFmpeg reports with the clamping type 0 and 1
    for stream in [(2, 2, 5, Some(false)), (2, 2, 5, Some(true))] {
      assert_eq!(from_stream(AVCodecID::Vp8, stream), (1, 1, 1, Some(false)));
    }
  }

  #[test]
  fn the_vp9_colour_space_stands_for_all_three() {
    use VideoPixelFormat as F;
    let vp9 = |format, matrix| {
      let stream = (2, 2, matrix, Some(true));
      completed(AVCodecID::Vp9, format, stream, DeclaredColor::default())
    };
    for (format, matrix, expected) in [
      (F::I420, 5, (6, 6, 6)),
      (F::I420, 6, (6, 6, 6)),
      (F::I420, 1, (1, 1, 1)),
      (F::I420, 7, (7, 7, 7)),
      (F::I420, 9, (9, 1, 9)),
      (F::I420P10, 9, (9, 14, 9)),
      (F::I444P12, 9, (9, 15, 9)),
      (F::I444, 0, (1, 13, 0)),
      (F::I420, 2, (1, 13, 6)),
    ] {
      let (p, t, m) = expected;
      assert_eq!(
        vp9(format, matrix),
        (p, t, m, Some(true)),
        "{format:?} {matrix}"
      );
    }
    let limited = (2, 2, 2, Some(false));
    assert_eq!(from_stream(AVCodecID::Vp9, limited), (1, 1, 1, Some(false)));
  }

  #[test]
  fn an_identity_matrix_needs_a_444_picture() {
    let h264 =
      |format, stream| completed(AVCodecID::H264, format, stream, DeclaredColor::default());
    let gbr = (2, 2, 0, Some(true));
    assert_eq!(h264(VideoPixelFormat::I420, gbr), (1, 1, 1, Some(false)));
    assert_eq!(h264(VideoPixelFormat::I444, gbr), (1, 13, 0, Some(true)));
    let p3 = (12, 16, 0, Some(true));
    assert_eq!(h264(VideoPixelFormat::I444, p3), p3);
  }

  #[test]
  fn a_config_beats_the_stream_when_it_is_complete() {
    let whole = VideoColorSpaceInit {
      primaries: Some(VideoColorPrimaries::Bt2020),
      transfer: Some(VideoTransferCharacteristics::Pq),
      matrix: Some(VideoMatrixCoefficients::Bt2020Ncl),
      full_range: Some(false),
    };
    let no_range = VideoColorSpaceInit {
      full_range: None,
      ..whole
    };
    let matrix_only = VideoColorSpaceInit {
      matrix: Some(VideoMatrixCoefficients::Bt709),
      ..Default::default()
    };
    let with = |codec, stream, config: &VideoColorSpaceInit| {
      let declared = DeclaredColor {
        config: Some(config.clone()),
        ..Default::default()
      };
      completed(codec, VideoPixelFormat::I420, stream, declared)
    };
    // As FFmpeg reports them: all of H.264 and AV1, the matrix of VP9
    for (codec, stream) in [
      (AVCodecID::H264, (6, 6, 6, Some(true))),
      (AVCodecID::Av1, (6, 6, 6, Some(true))),
      (AVCodecID::Vp9, (2, 2, 6, Some(true))),
    ] {
      assert_eq!(with(codec, stream, &whole), (9, 16, 9, Some(false)));
      for partial in [&no_range, &matrix_only, &Default::default()] {
        assert_eq!(with(codec, stream, partial), (6, 6, 6, Some(true)));
      }
    }
    // Members stay as given when the stream does not know better.
    let unknown = (2, 2, 2, Some(true));
    for codec in [AVCodecID::H264, AVCodecID::Av1, AVCodecID::Vp9] {
      assert_eq!(with(codec, unknown, &no_range), (9, 16, 9, Some(true)));
      assert_eq!(with(codec, unknown, &matrix_only), (2, 2, 1, Some(true)));
      assert_eq!(with(codec, unknown, &Default::default()), unknown);
    }
    assert_eq!(with(AVCodecID::H264, NONE, &Default::default()), NONE);
  }

  #[test]
  fn a_codec_string_can_name_the_colours() {
    let string = |codec, stream, (primaries, transfer, matrix): (u8, u8, u8)| {
      let declared = DeclaredColor {
        config: None,
        codec_string: ColorFields {
          primaries,
          transfer,
          matrix,
          full_range: true,
        },
      };
      completed(codec, VideoPixelFormat::I420P10, stream, declared)
    };
    let hdr = (9, 16, 9);
    let limited = (2, 2, 2, Some(false));
    assert_eq!(string(AVCodecID::Av1, limited, hdr), (9, 16, 9, Some(true)));
    assert_eq!(string(AVCodecID::Vp9, limited, hdr), (9, 16, 9, Some(true)));
    // An AV1 stream can say everything the string can, a VP9 stream only BT.2020.
    let sdr = (1, 1, 1, Some(false));
    assert_eq!(string(AVCodecID::Av1, sdr, hdr), sdr);
    let bt2020 = (2, 2, 9, Some(false));
    assert_eq!(string(AVCodecID::Vp9, bt2020, hdr), (9, 16, 9, Some(true)));
    // Unspecified on purpose
    assert_eq!(
      string(AVCodecID::Vp9, limited, (2, 2, 2)),
      (2, 2, 2, Some(true))
    );
    assert_eq!(
      string(AVCodecID::Vp9, bt2020, (2, 2, 2)),
      (9, 14, 9, Some(false))
    );
  }
}
