//! Colour metadata that FFmpeg reports in another way than Chrome's decoders.

use crate::codec::Frame;
use crate::ffi::{
  AVCodecID, AVColorPrimaries as Primaries, AVColorRange, AVColorSpace as Matrix,
  AVColorTransferCharacteristic as Transfer, AVPixelFormat,
};

/// Completes the colour metadata of a frame like Chrome does.
pub(super) fn complete_color(codec: AVCodecID, frame: &mut Frame) {
  let colors = match codec {
    AVCodecID::Vp9 => vp9_color(frame.colorspace(), frame.format()),
    // Some H.264 streams say GBR and are ordinary YUV (https://crbug.com/1067377).
    AVCodecID::H264 if frame.colorspace() == Matrix::Rgb && !is_444(frame.format()) => {
      frame.set_color_range(AVColorRange::Mpeg);
      Some((Primaries::Bt709, Transfer::Bt709, Matrix::Bt709))
    }
    _ => None,
  };
  if let Some((primaries, transfer, matrix)) = colors {
    frame.set_color_primaries(primaries);
    frame.set_color_trc(transfer);
    frame.set_colorspace(matrix);
  }
}

fn is_444(format: AVPixelFormat) -> bool {
  use AVPixelFormat as F;
  matches!(
    format,
    F::Yuv444p
      | F::Yuvj444p
      | F::Yuv444p10le
      | F::Yuv444p12le
      | F::Gbrp
      | F::Gbrp10le
      | F::Gbrp12le
  )
}

/// A VP9 stream has one colour space field (VP9 spec, 7.2.2), which stands for all three. FFmpeg
/// only gives the matrix.
fn vp9_color(matrix: Matrix, format: AVPixelFormat) -> Option<(Primaries, Transfer, Matrix)> {
  match matrix {
    // CS_BT_601 and CS_SMPTE_170 are the same colours.
    Matrix::Bt470bg | Matrix::Smpte170m => {
      Some((Primaries::Smpte170m, Transfer::Smpte170m, Matrix::Smpte170m))
    }
    Matrix::Smpte240m => Some((Primaries::Smpte240m, Transfer::Smpte240m, Matrix::Smpte240m)),
    Matrix::Bt709 => Some((Primaries::Bt709, Transfer::Bt709, Matrix::Bt709)),
    Matrix::Bt2020Ncl => {
      use AVPixelFormat as F;
      let transfer = match format {
        F::Yuv420p12le | F::Yuv422p12le | F::Yuv444p12le => Transfer::Bt2020_12,
        F::Yuv420p10le | F::Yuv422p10le | F::Yuv444p10le => Transfer::Bt2020_10,
        _ => Transfer::Bt709,
      };
      Some((Primaries::Bt2020, transfer, Matrix::Bt2020Ncl))
    }
    Matrix::Rgb => Some((Primaries::Bt709, Transfer::Iec61966_2_1, Matrix::Rgb)),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn color(
    codec: AVCodecID,
    format: AVPixelFormat,
    matrix: Matrix,
  ) -> (Primaries, Transfer, Matrix, AVColorRange) {
    let mut frame = Frame::new().unwrap();
    frame.set_format(format);
    frame.set_colorspace(matrix);
    frame.set_color_range(AVColorRange::Jpeg);
    complete_color(codec, &mut frame);
    (
      frame.color_primaries(),
      frame.color_trc(),
      frame.colorspace(),
      frame.color_range(),
    )
  }

  #[test]
  fn vp9_colour_space_stands_for_all_three() {
    use AVColorRange::Jpeg;
    let vp9 = |format, matrix| color(AVCodecID::Vp9, format, matrix);
    let smpte170m = (
      Primaries::Smpte170m,
      Transfer::Smpte170m,
      Matrix::Smpte170m,
      Jpeg,
    );
    let i420 = AVPixelFormat::Yuv420p;
    assert_eq!(vp9(i420, Matrix::Bt470bg), smpte170m);
    assert_eq!(vp9(i420, Matrix::Smpte170m), smpte170m);
    assert_eq!(
      vp9(i420, Matrix::Bt709),
      (Primaries::Bt709, Transfer::Bt709, Matrix::Bt709, Jpeg)
    );
    for (format, transfer) in [
      (i420, Transfer::Bt709),
      (AVPixelFormat::Yuv420p10le, Transfer::Bt2020_10),
      (AVPixelFormat::Yuv444p12le, Transfer::Bt2020_12),
    ] {
      assert_eq!(
        vp9(format, Matrix::Bt2020Ncl),
        (Primaries::Bt2020, transfer, Matrix::Bt2020Ncl, Jpeg)
      );
    }
    assert_eq!(
      vp9(AVPixelFormat::Gbrp, Matrix::Rgb),
      (Primaries::Bt709, Transfer::Iec61966_2_1, Matrix::Rgb, Jpeg)
    );
    assert_eq!(
      vp9(i420, Matrix::Unspecified),
      (
        Primaries::Unspecified,
        Transfer::Unspecified,
        Matrix::Unspecified,
        Jpeg
      )
    );
  }

  #[test]
  fn h264_that_wrongly_says_gbr_is_bt709() {
    let bt709 = (Primaries::Bt709, Transfer::Bt709, Matrix::Bt709);
    let h264 = |format| {
      let (primaries, transfer, matrix, range) = color(AVCodecID::H264, format, Matrix::Rgb);
      ((primaries, transfer, matrix), range)
    };
    assert_eq!(h264(AVPixelFormat::Yuv420p), (bt709, AVColorRange::Mpeg));
    assert_eq!(h264(AVPixelFormat::Gbrp).0.2, Matrix::Rgb);
    assert_eq!(h264(AVPixelFormat::Yuv444p).0.2, Matrix::Rgb);
  }
}
