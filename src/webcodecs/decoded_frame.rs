//! WebCodecs pixel formats for decoded AVFrames.
//!
//! A VideoFrame's `format` must describe the bytes of its AVFrame: `copyTo()`,
//! `allocationSize()` and the plane layout all follow the format. FFmpeg decoders
//! also output formats WebCodecs has no name for (rgb24, pal8, gray, monob, ya8,
//! rgb48be, argb, yuvj*, gbrp, ...). Each decoded frame gets a format here:
//!
//! - same memory as a WebCodecs format: keep the frame (yuvj* is relabelled yuv*
//!   with a full-range tag; gbrp from video or a still AVIF is I444 with G, B, R planes)
//! - anything else: convert once, to the format real Chrome reports for the input
//!   (images: BGRX, or BGRA when the image has alpha; video: the nearest YUV format)
//! - PNG: always BGRA or BGRX, by the header, with Skia's bytes (see `skia_image`)
//! - a lossy WebP that is not simple lossy: BGRA or BGRX, with libwebp's bytes (see `webp_rgb`)
//! - AVIF: YUV planes, or BGRA or BGRX with CrabbyAvif's bytes, by Chrome's rule (see `avif_frame`)
//!
//! A frame downloaded from a hardware surface follows the same rules: nv12 is NV12, and p010 and
//! its siblings, which have no WebCodecs format, become I420P10 and its siblings.

use crate::codec::{CodecError, Frame};
use crate::ffi::accessors::{
  ffframe_convert_decoded, ffframe_get_color_primaries, ffframe_get_color_trc,
  ffframe_get_colorspace, ffframe_palette_has_alpha, ffpixfmt_describe,
};
use crate::ffi::avutil::av_frame_copy_props;
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
  AVPixelFormat, check_error,
};
use crate::webcodecs::VideoPixelFormat;
use crate::webcodecs::avif::AvifImage;
use crate::webcodecs::avif_rgb::avif_to_bgra;
use crate::webcodecs::image_hints::PixelHint;
use crate::webcodecs::video_frame::color_range;
use pixel_simd::{Alpha, Be16, Plane, Yuva420};

// libavutil/pixdesc.h AV_PIX_FMT_FLAG_*
const FLAG_PAL: i32 = 1 << 1;
const FLAG_HWACCEL: i32 = 1 << 3;
const FLAG_RGB: i32 = 1 << 5;
const FLAG_ALPHA: i32 = 1 << 7;
const FLAG_BAYER: i32 = 1 << 8;
const FLAG_XYZ: i32 = 1 << 10;

/// Where a decoded frame comes from. Chrome picks different formats per source.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DecodedSource {
  /// ImageDecoder (but not JPEG, see `codec::jpeg`), with what the file header says, when it
  /// says it:
  /// - `alpha`: the alpha it declares (WebP alpha flag; PNG: see `image_hints`). Chrome labels
  ///   the image BGRA or BGRX by it.
  /// - `yuv`: whether Chrome decodes the image to YUV planes (AVIF: see `avif_frame`; WebP: a simple
  ///   lossy file, whose first chunk is VP8).
  /// - `pixels`: what a PNG header says about pixels FFmpeg decodes differently.
  Image {
    codec: AVCodecID,
    alpha: Option<bool>,
    yuv: Option<bool>,
    pixels: PixelHint,
  },
  /// VideoDecoder
  Video,
}

struct PixDesc {
  flags: i32,
  nb_components: i32,
  log2_chroma_w: i32,
  log2_chroma_h: i32,
  depth: i32,
}

fn describe(raw: i32) -> Result<PixDesc, CodecError> {
  let mut out = [0i32; 5];
  check_error(unsafe { ffpixfmt_describe(raw, out.as_mut_ptr()) })?;
  Ok(PixDesc {
    flags: out[0],
    nb_components: out[1],
    log2_chroma_w: out[2],
    log2_chroma_h: out[3],
    depth: out[4],
  })
}

/// The pixels, across and down, that share a chroma sample
pub(crate) fn chroma_sample(frame: &Frame) -> Option<(u32, u32)> {
  let desc = describe(frame.format_raw()).ok()?;
  Some((1 << desc.log2_chroma_w, 1 << desc.log2_chroma_h))
}

/// What to do with a decoded frame.
enum Choice {
  /// Its memory already is this format.
  Keep(VideoPixelFormat),
  /// Convert it to this format (`image`: an image, see `ffframe_convert_decoded`).
  Convert {
    format: VideoPixelFormat,
    desc: PixDesc,
    image: bool,
  },
  /// Convert a lossy WebP's planes to BGRA or BGRX the way libwebp does (see `webp_rgb`).
  WebpRgb(VideoPixelFormat),
}

/// Give a decoded frame the WebCodecs format that describes its bytes, converting
/// it when FFmpeg's format has no WebCodecs equivalent.
pub(crate) fn decoded_frame_format(
  mut frame: Frame,
  source: DecodedSource,
) -> Result<(Frame, VideoPixelFormat), CodecError> {
  if let DecodedSource::Image {
    codec: AVCodecID::Png,
    alpha,
    pixels,
    ..
  } = source
  {
    return skia_image(frame, alpha, pixels);
  }
  match choose(&mut frame, source)? {
    Choice::Keep(format) => Ok((frame, format)),
    Choice::Convert {
      format,
      desc,
      image,
    } => Ok((convert(&frame, format, &desc, image)?, format)),
    Choice::WebpRgb(format) => Ok((webp_rgb(&frame, format == VideoPixelFormat::BGRA)?, format)),
  }
}

/// Pick the frame's format. A yuvj* frame is relabelled yuv* here.
fn choose(frame: &mut Frame, source: DecodedSource) -> Result<Choice, CodecError> {
  let av = frame.format();
  // Chrome keeps the YUV planes of a simple lossy WebP only. It decodes any other lossy WebP
  // with libwebp, to BGRA when the VP8X header has the alpha flag and to BGRX otherwise (an
  // ALPH chunk without the flag is not used; the flag without one gives alpha 255).
  if let DecodedSource::Image {
    codec: AVCodecID::Webp,
    alpha,
    yuv: Some(false),
    ..
  } = source
    && matches!(av, AVPixelFormat::Yuv420p | AVPixelFormat::Yuva420p)
  {
    return Ok(Choice::WebpRgb(
      if alpha.unwrap_or(av == AVPixelFormat::Yuva420p) {
        VideoPixelFormat::BGRA
      } else {
        VideoPixelFormat::BGRX
      },
    ));
  }
  if let Some(format) = VideoPixelFormat::from_av_format(av) {
    return Ok(Choice::Keep(format));
  }

  // yuvj* is yuv* with full range: same planes, so only the format field changes.
  let relabel = match av {
    AVPixelFormat::Yuvj420p => Some(AVPixelFormat::Yuv420p),
    AVPixelFormat::Yuvj422p => Some(AVPixelFormat::Yuv422p),
    AVPixelFormat::Yuvj444p => Some(AVPixelFormat::Yuv444p),
    _ => None,
  };
  if let Some(yuv) = relabel {
    frame.set_format(yuv);
    frame.set_color_range(AVColorRange::Jpeg);
    let format = VideoPixelFormat::from_av_format(yuv).unwrap_or(VideoPixelFormat::I420);
    return Ok(Choice::Keep(format));
  }

  match source {
    DecodedSource::Video => {
      // Chrome reports RGB video as I444 with the G, B, R planes.
      if let Some(format) = planar_rgb_format(av) {
        return Ok(Choice::Keep(format));
      }
      let desc = describe(frame.format_raw())?;
      Ok(Choice::Convert {
        format: video_target(&desc),
        desc,
        image: false,
      })
    }
    DecodedSource::Image {
      codec, alpha, yuv, ..
    } => {
      // Chrome reports a still AVIF with the identity matrix as I444 with the G, B, R
      // planes (an animated one, or one with alpha, as BGRX/BGRA).
      if codec == AVCodecID::Av1
        && yuv == Some(true)
        && let Some(format) = planar_rgb_format(av)
      {
        return Ok(Choice::Keep(format));
      }
      let desc = describe(frame.format_raw())?;
      let format = if image_has_alpha(frame, &desc, codec, alpha) {
        VideoPixelFormat::BGRA
      } else {
        VideoPixelFormat::BGRX
      };
      Ok(Choice::Convert {
        format,
        desc,
        image: true,
      })
    }
  }
}

/// An AVIF frame and its alpha frame as Chrome 155 decodes them (AVIFImageDecoder with CrabbyAvif).
/// One image without alpha keeps its YUV planes (see `choose`), unless it is 4:0:0 or YCgCo-Re/Ro.
/// Any other image is BGRA, or BGRX without alpha, with CrabbyAvif's bytes (see
/// `avif_to_bgra`), tagged like a converted frame. Its CICP is the item's nclx, else the
/// frame's (the AV1 sequence header: Chrome ignores the colr of a track). Where CrabbyAvif cannot
/// convert, Chrome fails the decode, and so does this.
pub(crate) fn avif_frame(
  mut color: Frame,
  alpha: Option<&Frame>,
  image: &AvifImage,
) -> Result<(Frame, VideoPixelFormat), CodecError> {
  let nclx = image.nclx.map(|nclx| {
    let codes = [nclx.matrix, nclx.primaries, nclx.transfer].map(i32::from);
    (codes, nclx.full_range)
  });
  let ([matrix, primaries, transfer], full_range) = nclx.unwrap_or_else(|| {
    let frame = color.as_ptr();
    let codes = unsafe {
      [
        ffframe_get_colorspace(frame),
        ffframe_get_color_primaries(frame),
        ffframe_get_color_trc(frame),
      ]
    };
    (codes, color.color_range() == AVColorRange::Jpeg)
  });
  // Chrome's tags: MIAF's defaults for what is unspecified, and sRGB's transfer for BT.709's
  color.set_colorspace(match AVColorSpace::from_code(matrix) {
    AVColorSpace::Unspecified => AVColorSpace::Smpte170m,
    matrix => matrix,
  });
  color.set_color_primaries(match AVColorPrimaries::from_code(primaries) {
    AVColorPrimaries::Unspecified => AVColorPrimaries::Bt709,
    primaries => primaries,
  });
  color.set_color_trc(match AVColorTransferCharacteristic::from_code(transfer) {
    AVColorTransferCharacteristic::Unspecified | AVColorTransferCharacteristic::Bt709 => {
      AVColorTransferCharacteristic::Iec61966_2_1
    }
    transfer => transfer,
  });
  color.set_color_range(color_range(full_range));
  let gray = describe(color.format_raw())?.nb_components == 1;
  if image.color.len() == 1 && alpha.is_none() && !gray && !matches!(matrix, 16 | 17) {
    let source = DecodedSource::Image {
      codec: AVCodecID::Av1,
      alpha: None,
      yuv: Some(true),
      pixels: PixelHint::None,
    };
    return decoded_frame_format(color, source);
  }
  let mut dst = Frame::new_video(color.width(), color.height(), AVPixelFormat::Bgra)?;
  // av1C chroma_sample_position
  let chroma_position = image.color.config.get(2).map_or(0, |flags| flags & 3);
  avif_to_bgra(
    &color,
    alpha,
    image.premultiplied,
    (matrix, primaries, full_range),
    chroma_position.into(),
    &mut dst,
  )?;
  check_error(unsafe { av_frame_copy_props(dst.as_mut_ptr(), color.as_ptr()) })?;
  dst.set_colorspace(AVColorSpace::Rgb);
  dst.set_color_range(AVColorRange::Jpeg);
  let format = if alpha.is_some() {
    VideoPixelFormat::BGRA
  } else {
    VideoPixelFormat::BGRX
  };
  Ok((dst, format))
}

/// A PNG frame as Chrome decodes it with Skia: BGRA, or BGRX (alpha 255) when the header
/// declares no alpha, never premultiplied. FFmpeg's bytes already are Skia's for RGBA once R and B
/// are swapped, and for the formats swscale converts exactly (palette, gray, 8-bit RGB). Skia
/// keeps the high byte of a 16-bit sample, where swscale rounds. The frame is tagged RGB matrix,
/// full range, like a converted one.
fn skia_image(
  frame: Frame,
  alpha: Option<bool>,
  pixels: PixelHint,
) -> Result<(Frame, VideoPixelFormat), CodecError> {
  let desc = describe(frame.format_raw())?;
  let alpha = alpha.unwrap_or_else(|| image_has_alpha(&frame, &desc, AVCodecID::Png, None));
  let format = if alpha {
    VideoPixelFormat::BGRA
  } else {
    VideoPixelFormat::BGRX
  };
  // big-endian samples: Skia keeps the high byte
  let be16 = |layout: Be16| {
    unpack(&frame, layout.size(), |s, d| {
      pixel_simd::be16_to_bgra(s, d, layout, alpha)
    })
  };
  let mut frame = match frame.format() {
    AVPixelFormat::Rgba => frame,
    AVPixelFormat::Gray16be => be16(Be16::Gray)?,
    AVPixelFormat::Ya16be => be16(Be16::GrayAlpha)?,
    AVPixelFormat::Rgb48be => be16(Be16::Rgb)?,
    AVPixelFormat::Rgba64be => be16(Be16::Rgba)?,
    _ => convert(&frame, format, &desc, true)?,
  };
  // Only a kept frame is still RGBA.
  let swap = frame.format() == AVPixelFormat::Rgba;
  let alpha = match pixels {
    _ if !alpha => Alpha::Opaque,
    // FFmpeg drops the tRNS chunk of a 1, 2 or 4-bit gray PNG (it compares the scaled samples).
    // No sample has a key of None.
    PixelHint::GrayKey(Some(key)) => Alpha::Key(key),
    PixelHint::GrayKey(None) => Alpha::Opaque,
    _ => Alpha::Keep,
  };
  if swap || alpha != Alpha::Keep {
    frame.make_writable()?;
    edit_pixels(&mut frame, swap, alpha)?;
  }
  frame.set_format(AVPixelFormat::Bgra);
  frame.set_colorspace(AVColorSpace::Rgb);
  frame.set_color_range(AVColorRange::Jpeg);
  Ok((frame, format))
}

/// A new BGRA frame from the packed `size`-byte pixels of `src`, each row converted by `row`.
fn unpack(src: &Frame, size: usize, row: impl Fn(&[u8], &mut [u8])) -> Result<Frame, CodecError> {
  let mut dst = Frame::new_video(src.width(), src.height(), AVPixelFormat::Bgra)?;
  check_error(unsafe { av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr()) })?;
  let (width, stride, dst_stride) = (
    src.width() as usize,
    src.linesize(0) as usize,
    dst.linesize(0) as usize,
  );
  let from = src.plane_data(0).ok_or_else(no_pixels)?;
  let to = dst.plane_data_mut(0).ok_or_else(no_pixels)?;
  for (from, to) in from.chunks(stride).zip(to.chunks_mut(dst_stride)) {
    row(&from[..width * size], &mut to[..width * 4]);
  }
  Ok(dst)
}

/// Edit each row of a packed 32-bit frame (see `pixel_simd::edit_bgra`).
fn edit_pixels(frame: &mut Frame, swap: bool, alpha: Alpha) -> Result<(), CodecError> {
  let (width, stride) = (frame.width() as usize * 4, frame.linesize(0) as usize);
  let data = frame.plane_data_mut(0).ok_or_else(no_pixels)?;
  for row in data.chunks_mut(stride) {
    pixel_simd::edit_bgra(&mut row[..width], swap, alpha);
  }
  Ok(())
}

/// A lossy WebP frame as Chrome decodes it with libwebp: BGRA, never premultiplied, with the
/// alpha plane when `alpha` (else alpha 255). FFmpeg's yuv(a)420p planes are libwebp's. Each
/// pixel takes libwebp's fancy upsampling of the chroma (upsampling.c UPSAMPLE_FUNC over the row
/// pairs of io_dec.c EmitFancyRGB) and its YUV to RGB math (yuv.h VP8YuvToBgr).
fn webp_rgb(src: &Frame, alpha: bool) -> Result<Frame, CodecError> {
  let plane = |i: usize| {
    src.plane_data(i).map(|data| Plane {
      data,
      stride: src.linesize(i) as usize,
    })
  };
  let [Some(y), Some(u), Some(v)] = [0, 1, 2].map(plane) else {
    return Err(no_pixels());
  };
  let planes = Yuva420 {
    width: src.width() as usize,
    height: src.height() as usize,
    y,
    u,
    v,
    a: if alpha { plane(3) } else { None },
  };
  let mut dst = Frame::new_video(src.width(), src.height(), AVPixelFormat::Bgra)?;
  check_error(unsafe { av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr()) })?;
  let stride = dst.linesize(0) as usize;
  let out = dst.plane_data_mut(0).ok_or_else(no_pixels)?;
  pixel_simd::yuva420_to_bgra(&planes, out, stride);
  dst.set_colorspace(AVColorSpace::Rgb);
  dst.set_color_range(AVColorRange::Jpeg);
  Ok(dst)
}

fn no_pixels() -> CodecError {
  CodecError::InvalidState("decoded frame has no pixels".into())
}

/// I444 formats with the planes of FFmpeg's planar RGB (G, B, R).
fn planar_rgb_format(av: AVPixelFormat) -> Option<VideoPixelFormat> {
  match av {
    AVPixelFormat::Gbrp => Some(VideoPixelFormat::I444),
    AVPixelFormat::Gbrp10le => Some(VideoPixelFormat::I444P10),
    AVPixelFormat::Gbrp12le => Some(VideoPixelFormat::I444P12),
    _ => None,
  }
}

/// Whether Chrome labels the decoded image BGRA (true) or BGRX.
fn image_has_alpha(
  frame: &Frame,
  desc: &PixDesc,
  codec: AVCodecID,
  header_alpha: Option<bool>,
) -> bool {
  // Chrome follows the header (WebP alpha flag, PNG color type or tRNS chunk), not the
  // pixels: a PNG whose tRNS entries are all 255 is still BGRA.
  if let Some(alpha) = header_alpha {
    return alpha;
  }
  let palette = desc.flags & FLAG_PAL != 0;
  match codec {
    // Other palettes (a PNG whose header was not read): an entry that is not opaque.
    _ if palette => unsafe { ffframe_palette_has_alpha(frame.as_ptr()) != 0 },
    _ => desc.flags & FLAG_ALPHA != 0,
  }
}

/// The YUV format closest to a video decoder's format, or BGRX/BGRA for RGB-like formats.
fn video_target(desc: &PixDesc) -> VideoPixelFormat {
  use VideoPixelFormat as F;
  let alpha = desc.flags & FLAG_ALPHA != 0;
  if desc.flags & (FLAG_RGB | FLAG_PAL | FLAG_BAYER | FLAG_XYZ) != 0 {
    return if alpha { F::BGRA } else { F::BGRX };
  }
  // Gray has no chroma: 4:2:0 adds the least. Layouts with no WebCodecs format
  // (4:4:0, 4:1:1, 4:1:0) go to 4:4:4 so that no chroma sample is dropped.
  let chroma = if desc.nb_components < 3 {
    420
  } else {
    match (desc.log2_chroma_w, desc.log2_chroma_h) {
      (1, 1) => 420,
      (1, 0) => 422,
      _ => 444,
    }
  };
  let bits = match desc.depth {
    ..=8 => 8,
    9..=10 => 10,
    _ => 12,
  };
  match (chroma, bits, alpha) {
    (420, 8, false) => F::I420,
    (420, 8, true) => F::I420A,
    (420, 10, false) => F::I420P10,
    (420, _, true) => F::I420AP10,
    (420, _, false) => F::I420P12,
    (422, 8, false) => F::I422,
    (422, 8, true) => F::I422A,
    (422, 10, false) => F::I422P10,
    (422, _, true) => F::I422AP10,
    (422, _, false) => F::I422P12,
    (_, 8, false) => F::I444,
    (_, 8, true) => F::I444A,
    (_, 10, false) => F::I444P10,
    (_, _, true) => F::I444AP10,
    (_, _, false) => F::I444P12,
  }
}

/// A picture of a video with a plane each for U and V, as every format with alpha has them. What
/// comes from hardware has both in one plane.
pub(crate) fn separate_chroma(frame: Frame) -> Result<Frame, CodecError> {
  let (frame, format) = decoded_frame_format(frame, DecodedSource::Video)?;
  if format != VideoPixelFormat::NV12 {
    return Ok(frame);
  }
  let desc = describe(frame.format_raw())?;
  convert(&frame, VideoPixelFormat::I420, &desc, false)
}

/// Convert `src` to `format`.
fn convert(
  src: &Frame,
  format: VideoPixelFormat,
  desc: &PixDesc,
  image: bool,
) -> Result<Frame, CodecError> {
  if desc.flags & FLAG_HWACCEL != 0 {
    return Err(CodecError::InvalidState(
      "hardware frame was not downloaded".into(),
    ));
  }
  let mut dst = Frame::new_video(src.width(), src.height(), format.to_av_format())?;
  // Images without a range tag are full range; video without one is limited range.
  check_error(unsafe {
    ffframe_convert_decoded(src.as_ptr(), dst.as_mut_ptr(), image as std::os::raw::c_int)
  })?;
  Ok(dst)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn raw_format(name: &str) -> i32 {
    let c = std::ffi::CString::new(name).unwrap();
    unsafe { crate::ffi::avutil::av_get_pix_fmt(c.as_ptr()) }
  }

  fn desc(name: &str) -> PixDesc {
    describe(raw_format(name)).unwrap()
  }

  /// A 64x48 frame of a format that `AVPixelFormat` may not list.
  fn video(name: &str) -> Frame {
    let mut frame = Frame::new().unwrap();
    frame.set_dimensions(64, 48);
    unsafe {
      crate::ffi::accessors::ffframe_set_format(frame.as_mut_ptr(), raw_format(name));
      check_error(crate::ffi::avutil::av_frame_get_buffer(
        frame.as_mut_ptr(),
        32,
      ))
      .unwrap();
    }
    frame
  }

  #[test]
  fn image_formats_have_ffmpegs_values() {
    use AVPixelFormat as P;
    for (name, format) in [
      ("gray16be", P::Gray16be),
      ("ya16be", P::Ya16be),
      ("rgb48be", P::Rgb48be),
      ("rgba64be", P::Rgba64be),
    ] {
      let c = std::ffi::CString::new(name).unwrap();
      let raw = unsafe { crate::ffi::avutil::av_get_pix_fmt(c.as_ptr()) };
      assert_eq!(raw, format.as_raw(), "{name}");
      assert_eq!(AVPixelFormat::from_raw(raw), format, "{name}");
    }
  }

  /// FFmpeg's Y, U, V, A planes and Chrome 155's bytes for lossy WebPs with an ALPH chunk.
  #[test]
  fn webp_rgb_has_chromes_bytes() {
    type Planes = [&'static [u8]; 4];
    let cases: [(u32, u32, Planes, &[u8]); 5] = [
      (1, 1, [&[16], &[128], &[128], &[1]], &[0, 0, 0, 1]),
      (
        1,
        2,
        [&[16, 16], &[128], &[128], &[255, 0]],
        &[0, 0, 0, 255, 0, 0, 0, 0],
      ),
      (
        2,
        2,
        [&[12, 95, 105, 216], &[102], &[168], &[255, 255, 0, 255]],
        &[
          0, 0, 59, 255, 40, 70, 156, 255, 51, 81, 167, 0, 180, 211, 255, 255,
        ],
      ),
      (
        3,
        1,
        [&[105, 64, 39], &[100, 183], &[143, 124], &[7, 41, 11]],
        &[47, 102, 128, 7, 42, 51, 72, 41, 95, 13, 28, 11],
      ),
      (
        1,
        3,
        [&[108, 177, 104], &[164, 91], &[90, 72], &[33, 41, 201]],
        &[180, 124, 46, 33, 224, 215, 120, 41, 64, 151, 21, 201],
      ),
    ];
    for (width, height, planes, chrome) in cases {
      let mut frame = Frame::new_video(width, height, AVPixelFormat::Yuva420p).unwrap();
      for (i, plane) in planes.into_iter().enumerate() {
        let row_width = if matches!(i, 1 | 2) {
          width.div_ceil(2)
        } else {
          width
        } as usize;
        let stride = frame.linesize(i) as usize;
        let data = frame.plane_data_mut(i).unwrap();
        for (row, from) in plane.chunks(row_width).enumerate() {
          data[row * stride..][..row_width].copy_from_slice(from);
        }
      }
      let bgra = |alpha| {
        let out = webp_rgb(&frame, alpha).unwrap();
        let stride = out.linesize(0) as usize;
        let data = out.plane_data(0).unwrap();
        (0..height as usize)
          .flat_map(|row| data[row * stride..][..width as usize * 4].to_vec())
          .collect::<Vec<u8>>()
      };
      assert_eq!(bgra(true), chrome, "{width}x{height}");
      // without alpha (BGRX): the same colours, with 255 in the fourth byte
      let opaque: Vec<u8> = chrome
        .chunks(4)
        .flat_map(|px| [px[0], px[1], px[2], 255])
        .collect();
      assert_eq!(bgra(false), opaque, "{width}x{height}");
    }
  }

  #[test]
  fn video_targets_keep_chroma_and_depth() {
    use VideoPixelFormat as F;
    assert_eq!(video_target(&desc("gray")), F::I420);
    assert_eq!(video_target(&desc("gray10le")), F::I420P10);
    assert_eq!(video_target(&desc("gray12le")), F::I420P12);
    assert_eq!(video_target(&desc("yuv440p")), F::I444);
    assert_eq!(video_target(&desc("yuv440p10le")), F::I444P10);
    assert_eq!(video_target(&desc("yuv411p")), F::I444);
    assert_eq!(video_target(&desc("yuv420p9le")), F::I420P10);
    assert_eq!(video_target(&desc("yuv422p14le")), F::I422P12);
    assert_eq!(video_target(&desc("yuva444p12le")), F::I444AP10);
    assert_eq!(video_target(&desc("rgb24")), F::BGRX);
    assert_eq!(video_target(&desc("gbrap")), F::BGRA);
  }

  /// What the hardware decoders of the platforms download (av_hwframe_transfer_get_formats): VAAPI
  /// and D3D11 nv12, p010, p012, yuyv422, y210, y212, vuyx, xv30, xv36; VideoToolbox nv12, p010,
  /// nv16, p210, nv24, p410 and their 16-bit forms; CUDA nv12, p010, p016, yuv444p.
  #[test]
  fn hardware_frames_keep_chroma_and_depth() {
    use VideoPixelFormat as F;
    for (downloaded, expected) in [
      ("nv12", F::NV12),
      ("p010le", F::I420P10),
      ("p012le", F::I420P12),
      ("p016le", F::I420P12),
      ("nv16", F::I422),
      ("yuyv422", F::I422),
      ("y210le", F::I422P10),
      ("p210le", F::I422P10),
      ("y212le", F::I422P12),
      ("p216le", F::I422P12),
      ("nv24", F::I444),
      ("vuyx", F::I444),
      ("yuv444p", F::I444),
      ("xv30le", F::I444P10),
      ("p410le", F::I444P10),
      ("xv36le", F::I444P12),
      ("p416le", F::I444P12),
    ] {
      let frame = video(downloaded);
      let (converted, actual) = decoded_frame_format(frame, DecodedSource::Video).unwrap();
      assert_eq!(actual, expected, "{downloaded}");
      assert_eq!(
        converted.format(),
        expected.to_av_format(),
        "{downloaded}: the memory matches the label"
      );
    }
  }

  #[test]
  fn p010_samples_become_i420p10() {
    let frame = video("p010le");
    let fill = |plane: usize, samples: [u16; 2]| {
      let size = frame.linesize(plane) as usize * if plane == 0 { 48 } else { 24 };
      // SAFETY: the plane has that many bytes, and nothing else uses them now.
      let bytes = unsafe { std::slice::from_raw_parts_mut(frame.data(plane).cast_mut(), size) };
      for (i, sample) in bytes.chunks_exact_mut(2).enumerate() {
        // P010 keeps its ten bits at the top.
        sample.copy_from_slice(&(samples[i % 2] << 6).to_le_bytes());
      }
    };
    fill(0, [721, 721]);
    fill(1, [300, 900]);
    let (converted, _) = decoded_frame_format(frame, DecodedSource::Video).unwrap();
    for (plane, expected) in [(0, 721u16), (1, 300), (2, 900)] {
      let row = &converted.plane_data(plane).unwrap()[..64];
      assert!(
        row
          .chunks_exact(2)
          .all(|sample| u16::from_le_bytes([sample[0], sample[1]]) == expected),
        "plane {plane}"
      );
    }
  }

  #[test]
  fn video_targets_of_formats_without_a_webcodecs_name() {
    use VideoPixelFormat as F;
    assert_eq!(video_target(&desc("p010le")), F::I420P10);
    assert_eq!(video_target(&desc("nv16")), F::I422);
    assert_eq!(video_target(&desc("rgb24")), F::BGRX);
    assert_eq!(video_target(&desc("gbrap")), F::BGRA);
  }
}
