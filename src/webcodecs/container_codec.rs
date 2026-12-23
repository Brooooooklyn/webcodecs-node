//! WebCodecs codec strings, descriptions and colour spaces for the streams of
//! a container.
//!
//! FFmpeg describes a stream with numbers and with "extradata" whose form
//! differs per codec. WebCodecs wants an RFC 6381 string and the description
//! that the codec's registration defines.

use crate::codec::demuxer::{StreamColor, StreamInfo};
use crate::ffi::accessors::ffpixfmt_describe;
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
};
use crate::webcodecs::description::{
  convert_annexb_extradata_to_avcc, convert_annexb_extradata_to_hvcc,
};
use crate::webcodecs::video_frame::{
  VideoColorPrimaries, VideoColorSpaceInit, VideoMatrixCoefficients, VideoTransferCharacteristics,
};

/// Length of the FLAC STREAMINFO block, which is FFmpeg's FLAC extradata.
pub(crate) const FLAC_STREAMINFO_LEN: usize = 34;

/// What precedes STREAMINFO in a FLAC stream: the marker, then the header of a
/// metadata block that is the last one, of type 0 and 34 bytes long.
const FLAC_HEADER: [u8; 8] = [b'f', b'L', b'a', b'C', 0x80, 0, 0, 34];

// ============================================================================
// Codec strings
// ============================================================================

/// The WebCodecs codec string of a stream.
pub fn codec_string(stream: &StreamInfo) -> String {
  let extradata = stream.extradata.as_deref();
  match stream.codec_id {
    AVCodecID::H264 => h264_codec_string(extradata),
    AVCodecID::Hevc => hevc_codec_string(extradata),
    AVCodecID::Vp8 => "vp8".to_string(),
    AVCodecID::Vp9 => vp9_codec_string(stream),
    AVCodecID::Av1 => av1_codec_string(stream),
    AVCodecID::Aac => aac_codec_string(extradata),
    AVCodecID::Opus => "opus".to_string(),
    AVCodecID::Mp3 => "mp3".to_string(),
    AVCodecID::Flac => "flac".to_string(),
    AVCodecID::Vorbis => "vorbis".to_string(),
    AVCodecID::PcmU8 => "pcm-u8".to_string(),
    AVCodecID::PcmS16le => "pcm-s16".to_string(),
    AVCodecID::PcmS24le => "pcm-s24".to_string(),
    AVCodecID::PcmS32le => "pcm-s32".to_string(),
    AVCodecID::PcmF32le => "pcm-f32".to_string(),
    // No WebCodecs name: only tells the caller what the track is
    codec_id => format!("{codec_id:?}").to_lowercase(),
  }
}

fn h264_codec_string(extradata: Option<&[u8]>) -> String {
  let avcc = extradata.and_then(|data| match data {
    [1, ..] => Some(data.to_vec()),
    _ => convert_annexb_extradata_to_avcc(data),
  });
  match avcc.as_deref() {
    // configurationVersion, profile_idc, constraint flags, level_idc
    Some([1, profile, constraints, level, ..]) => {
      format!("avc1.{profile:02X}{constraints:02X}{level:02X}")
    }
    _ => "avc1.42001E".to_string(),
  }
}

/// ISO/IEC 14496-15 Annex E: profile, compatibility flags, tier and level,
/// constraint bytes.
fn hevc_codec_string(extradata: Option<&[u8]>) -> String {
  let hvcc = extradata.and_then(|data| match data {
    [1, ..] => Some(data.to_vec()),
    _ => convert_annexb_extradata_to_hvcc(data),
  });
  let Some(record) = hvcc
    .as_deref()
    .and_then(|data| data.first_chunk::<13>())
    .filter(|record| record[0] == 1)
  else {
    return "hev1.1.6.L93.B0".to_string();
  };
  let space = ["", "A", "B", "C"][usize::from(record[1] >> 6)];
  let tier = if record[1] & 0x20 != 0 { 'H' } else { 'L' };
  let profile = record[1] & 0x1F;
  let compatibility = u32::from_be_bytes([record[2], record[3], record[4], record[5]]);
  let level = record[12];
  let mut codec = format!(
    "hev1.{space}{profile}.{:X}.{tier}{level}",
    compatibility.reverse_bits()
  );
  let constraints = &record[6..12];
  let used = constraints.iter().rposition(|&byte| byte != 0);
  for byte in &constraints[..used.map_or(0, |last| last + 1)] {
    codec.push_str(&format!(".{byte:X}"));
  }
  codec
}

/// "VP Codec ISO Media File Format Binding": profile, level, bit depth and,
/// for the profiles that are not 4:2:0, the chroma format and the colours.
fn vp9_codec_string(stream: &StreamInfo) -> String {
  let format = PixelLayout::of(stream);
  let depth = format.as_ref().map_or(8, |format| format.depth);
  let profile = u8::try_from(stream.profile)
    .ok()
    .filter(|&profile| profile <= 3)
    .unwrap_or(if depth > 8 { 2 } else { 0 });
  let level = match u8::try_from(stream.level) {
    Ok(level) if (10..=62).contains(&level) => level,
    _ => vp9_level(stream),
  };
  let mut codec = format!("vp09.{profile:02}.{level:02}.{depth:02}");
  if let Some(format) = format.filter(|_| profile & 1 == 1) {
    let chroma = match format.chroma_shift {
      (1, 1) => 1,
      (1, 0) => 2,
      (0, 0) => 3,
      _ => 4,
    };
    let color = stream.color.or_bt709();
    codec.push_str(&format!(
      ".{chroma:02}.{:02}.{:02}.{:02}.{:02}",
      color.primaries,
      color.transfer,
      color.matrix,
      u8::from(color.is_full_range())
    ));
  }
  codec
}

/// The lowest VP9 level for the picture size and, when known, the frame rate.
fn vp9_level(stream: &StreamInfo) -> u8 {
  // (level, luma samples per second, luma samples per picture)
  const LEVELS: [(u8, u64, u64); 14] = [
    (10, 829_440, 36_864),
    (11, 2_764_800, 73_728),
    (20, 4_608_000, 122_880),
    (21, 9_216_000, 245_760),
    (30, 20_736_000, 552_960),
    (31, 36_864_000, 983_040),
    (40, 83_558_400, 2_228_224),
    (41, 160_432_128, 2_228_224),
    (50, 311_951_360, 8_912_896),
    (51, 588_251_136, 8_912_896),
    (52, 1_176_502_272, 8_912_896),
    (60, 1_176_502_272, 35_651_584),
    (61, 2_353_004_544, 35_651_584),
    (62, 4_706_009_088, 35_651_584),
  ];
  let picture = u64::from(stream.width.unwrap_or(0)) * u64::from(stream.height.unwrap_or(0));
  let rate = match stream.frame_rate {
    (num @ 1.., den @ 1..) => picture.saturating_mul(num as u64) / den as u64,
    _ => 0,
  };
  LEVELS
    .iter()
    .find(|&&(_, max_rate, max_picture)| rate <= max_rate && picture <= max_picture)
    .map_or(62, |&(level, ..)| level)
}

/// "AV1 Codec ISO Media File Format Binding": profile, level and tier, bit
/// depth and, when they are not the defaults, monochrome, chroma format and
/// colours.
fn av1_codec_string(stream: &StreamInfo) -> String {
  let (profile, level, high_tier, depth, monochrome, chroma);
  if let Some([0x81, first, second, ..]) = stream.extradata.as_deref() {
    profile = first >> 5;
    level = first & 0x1F;
    high_tier = second & 0x80 != 0;
    depth = match second >> 5 & 0b11 {
      0b10 => 10,
      0b11 => 12,
      _ => 8,
    };
    monochrome = second & 0x10 != 0;
    // chroma_subsampling_x, chroma_subsampling_y, chroma_sample_position
    let position = if second & 0b1100 == 0b1100 {
      second & 0b11
    } else {
      0
    };
    chroma = [second >> 3 & 1, second >> 2 & 1, position];
  } else {
    let format = PixelLayout::of(stream);
    profile = u8::try_from(stream.profile).unwrap_or(0) & 0b111;
    level = u8::try_from(stream.level).map_or(4, |level| level.min(31));
    high_tier = false;
    depth = format.as_ref().map_or(8, |format| format.depth);
    monochrome = format.as_ref().is_some_and(|format| format.monochrome);
    let shift = format.map_or((1, 1), |format| format.chroma_shift);
    chroma = [shift.0, shift.1, 0];
  }
  let tier = if high_tier { 'H' } else { 'M' };
  let mut codec = format!("av01.{profile}.{level:02}{tier}.{depth:02}");
  if monochrome || chroma[..2] != [1, 1] {
    let color = stream.color.or_bt709();
    codec.push_str(&format!(
      ".{}.{}{}{}.{:02}.{:02}.{:02}.{}",
      u8::from(monochrome),
      chroma[0],
      chroma[1],
      chroma[2],
      color.primaries,
      color.transfer,
      color.matrix,
      u8::from(color.is_full_range())
    ));
  }
  codec
}

/// The audio object type of the AudioSpecificConfig (ISO/IEC 14496-3).
fn aac_codec_string(extradata: Option<&[u8]>) -> String {
  let object_type = match extradata {
    // 31 escapes to six more bits
    Some([first, second, ..]) if first >> 3 == 31 => 32 + ((first & 0b111) << 3 | second >> 5),
    Some([first, ..]) if first >> 3 != 31 && first >> 3 != 0 => first >> 3,
    _ => 2,
  };
  format!("mp4a.40.{object_type}")
}

/// What the pixel format of a stream says about its samples.
struct PixelLayout {
  depth: i32,
  monochrome: bool,
  /// log2 of the horizontal and vertical chroma subsampling
  chroma_shift: (u8, u8),
}

impl PixelLayout {
  fn of(stream: &StreamInfo) -> Option<Self> {
    // flags, component count, log2 chroma width and height, depth
    let mut out = [0i32; 5];
    let format = stream.pixel_format? as i32;
    if unsafe { ffpixfmt_describe(format, out.as_mut_ptr()) } < 0 {
      return None;
    }
    let monochrome = out[1] < 3;
    Some(Self {
      depth: out[4],
      monochrome,
      // AV1 writes monochrome as 4:2:0
      chroma_shift: if monochrome {
        (1, 1)
      } else {
        (out[2] as u8, out[3] as u8)
      },
    })
  }
}

// ============================================================================
// Descriptions
// ============================================================================

/// The `description` of a stream's decoder config, in the form that the
/// WebCodecs registration of its codec gives.
pub fn description(stream: &StreamInfo) -> Option<Vec<u8>> {
  let data = stream.extradata.as_deref()?;
  match stream.codec_id {
    // Not an avcC or hvcC record: the packets are Annex B, and WebCodecs says
    // so by leaving the description out.
    AVCodecID::H264 | AVCodecID::Hevc if data.first() != Some(&1) => None,
    AVCodecID::Flac if data.len() == FLAC_STREAMINFO_LEN => Some([&FLAC_HEADER, data].concat()),
    _ => Some(data.to_vec()),
  }
}

// ============================================================================
// Colour
// ============================================================================

impl StreamColor {
  fn is_full_range(self) -> bool {
    self.range == AVColorRange::Jpeg as i32
  }

  /// The colours with BT.709 where the stream does not say, which is what
  /// leaving them out of a codec string means.
  fn or_bt709(self) -> Self {
    let known = |value, unspecified| if value == unspecified { 1 } else { value };
    Self {
      primaries: known(self.primaries, AVColorPrimaries::Unspecified as i32),
      transfer: known(
        self.transfer,
        AVColorTransferCharacteristic::Unspecified as i32,
      ),
      matrix: known(self.matrix, AVColorSpace::Unspecified as i32),
      range: self.range,
    }
  }

  /// The WebCodecs colour space, or `None` when the stream says nothing that
  /// WebCodecs has a name for.
  pub fn to_webcodecs(self) -> Option<VideoColorSpaceInit> {
    let primaries = PRIMARIES
      .iter()
      .find(|(_, code)| *code as i32 == self.primaries)
      .map(|(name, _)| *name);
    let transfer = TRANSFERS
      .iter()
      .find(|(_, code)| *code as i32 == self.transfer)
      .map(|(name, _)| *name);
    let matrix = MATRICES
      .iter()
      .find(|(_, code)| *code as i32 == self.matrix)
      .map(|(name, _)| *name);
    let full_range = match self.range {
      range if range == AVColorRange::Jpeg as i32 => Some(true),
      range if range == AVColorRange::Mpeg as i32 => Some(false),
      _ => None,
    };
    let known =
      primaries.is_some() || transfer.is_some() || matrix.is_some() || full_range.is_some();
    known.then_some(VideoColorSpaceInit {
      primaries,
      transfer,
      matrix,
      full_range,
    })
  }

  pub fn from_webcodecs(color: &VideoColorSpaceInit) -> Self {
    Self {
      primaries: color
        .primaries
        .and_then(|value| PRIMARIES.iter().find(|(name, _)| *name == value))
        .map_or(AVColorPrimaries::Unspecified, |(_, code)| *code) as i32,
      transfer: color
        .transfer
        .and_then(|value| TRANSFERS.iter().find(|(name, _)| *name == value))
        .map_or(AVColorTransferCharacteristic::Unspecified, |(_, code)| {
          *code
        }) as i32,
      matrix: color
        .matrix
        .and_then(|value| MATRICES.iter().find(|(name, _)| *name == value))
        .map_or(AVColorSpace::Unspecified, |(_, code)| *code) as i32,
      range: match color.full_range {
        Some(true) => AVColorRange::Jpeg,
        Some(false) => AVColorRange::Mpeg,
        None => AVColorRange::Unspecified,
      } as i32,
    }
  }
}

const PRIMARIES: [(VideoColorPrimaries, AVColorPrimaries); 5] = [
  (VideoColorPrimaries::Bt709, AVColorPrimaries::Bt709),
  (VideoColorPrimaries::Bt470bg, AVColorPrimaries::Bt470bg),
  (VideoColorPrimaries::Smpte170m, AVColorPrimaries::Smpte170m),
  (VideoColorPrimaries::Bt2020, AVColorPrimaries::Bt2020),
  (VideoColorPrimaries::Smpte432, AVColorPrimaries::Smpte432),
];

const TRANSFERS: [(VideoTransferCharacteristics, AVColorTransferCharacteristic); 7] = {
  use AVColorTransferCharacteristic as Code;
  use VideoTransferCharacteristics as Name;
  [
    (Name::Bt709, Code::Bt709),
    (Name::Smpte170m, Code::Smpte170m),
    // The two names of sRGB: the first is the one that a code maps to
    (Name::Iec6196621, Code::Iec61966_2_1),
    (Name::Srgb, Code::Iec61966_2_1),
    (Name::Linear, Code::Linear),
    (Name::Pq, Code::Smpte2084),
    (Name::Hlg, Code::AribStdB67),
  ]
};

const MATRICES: [(VideoMatrixCoefficients, AVColorSpace); 5] = [
  (VideoMatrixCoefficients::Rgb, AVColorSpace::Rgb),
  (VideoMatrixCoefficients::Bt709, AVColorSpace::Bt709),
  (VideoMatrixCoefficients::Bt470bg, AVColorSpace::Bt470bg),
  (VideoMatrixCoefficients::Smpte170m, AVColorSpace::Smpte170m),
  (VideoMatrixCoefficients::Bt2020Ncl, AVColorSpace::Bt2020Ncl),
];

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codec::demuxer::MediaType;
  use crate::ffi::AVPixelFormat;

  fn stream(codec_id: AVCodecID, extradata: Option<&[u8]>) -> StreamInfo {
    StreamInfo {
      index: 0,
      media_type: MediaType::Video,
      codec_id,
      width: Some(320),
      height: Some(240),
      pixel_format: Some(AVPixelFormat::Yuv420p),
      sample_rate: None,
      channels: None,
      sample_format: None,
      time_base: (1, 1000),
      duration: None,
      extradata: extradata.map(<[u8]>::to_vec),
      profile: -99,
      level: -99,
      frame_rate: (0, 0),
      color: StreamColor::default(),
      attached_picture: false,
    }
  }

  fn codec(codec_id: AVCodecID, extradata: &[u8]) -> String {
    codec_string(&stream(codec_id, Some(extradata)))
  }

  #[test]
  fn h264_from_avcc_and_annexb() {
    assert_eq!(codec(AVCodecID::H264, &[1, 0x64, 0, 0x28]), "avc1.640028");
    let annexb = [
      0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x1F, 0xEC, 0xA0, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80,
    ];
    assert_eq!(codec(AVCodecID::H264, &annexb), "avc1.4D401F");
    assert_eq!(description(&stream(AVCodecID::H264, Some(&annexb))), None);
    assert_eq!(codec(AVCodecID::H264, &[0, 0, 0, 0]), "avc1.42001E");
    assert_eq!(codec_string(&stream(AVCodecID::H264, None)), "avc1.42001E");
  }

  #[test]
  fn hevc_from_hvcc() {
    // Main 10, high tier, level 5.1, compatible with profile 2 only
    let main10 = [1, 0x22, 0x20, 0, 0, 0, 0xB0, 0, 0, 0, 0, 0, 153];
    assert_eq!(codec(AVCodecID::Hevc, &main10), "hev1.2.4.H153.B0");
    // Main, level 3.1; no constraint byte is set
    let main = [1, 0x01, 0x60, 0, 0, 0, 0, 0, 0, 0, 0, 0, 93];
    assert_eq!(codec(AVCodecID::Hevc, &main), "hev1.1.6.L93");
    // Range extensions: the zero byte between two others stays
    let rext = [1, 0x44, 0x08, 0, 0, 0, 0x9D, 0, 8, 0, 0, 0, 120];
    assert_eq!(codec(AVCodecID::Hevc, &rext), "hev1.A4.10.L120.9D.0.8");
    assert_eq!(
      codec_string(&stream(AVCodecID::Hevc, None)),
      "hev1.1.6.L93.B0"
    );
  }

  #[test]
  fn vp9_from_stream_parameters() {
    let mut vp9 = stream(AVCodecID::Vp9, None);
    assert_eq!(codec_string(&vp9), "vp09.00.20.08");
    (vp9.width, vp9.height, vp9.frame_rate) = (Some(1920), Some(1080), (60, 1));
    assert_eq!(codec_string(&vp9), "vp09.00.41.08");
    vp9.pixel_format = Some(AVPixelFormat::Yuv420p10le);
    vp9.level = 50;
    assert_eq!(codec_string(&vp9), "vp09.02.50.10");
    vp9.pixel_format = Some(AVPixelFormat::Yuv444p);
    vp9.profile = 1;
    assert_eq!(codec_string(&vp9), "vp09.01.50.08.03.01.01.01.00");
    (vp9.width, vp9.height, vp9.level) = (Some(u32::MAX), Some(u32::MAX), -99);
    assert_eq!(codec_string(&vp9), "vp09.01.62.08.03.01.01.01.00");
  }

  #[test]
  fn av1_from_av1c_or_stream_parameters() {
    assert_eq!(
      codec(AVCodecID::Av1, &[0x81, 0x04, 0x0C, 0]),
      "av01.0.04M.08"
    );
    assert_eq!(
      codec(AVCodecID::Av1, &[0x81, 0x0D, 0xCE, 0]),
      "av01.0.13H.10"
    );
    assert_eq!(
      codec(AVCodecID::Av1, &[0x81, 0x28, 0x00, 0]),
      "av01.1.08M.08.0.000.01.01.01.0"
    );
    assert_eq!(
      codec(AVCodecID::Av1, &[0x81, 0x04, 0x1C, 0]),
      "av01.0.04M.08.1.110.01.01.01.0"
    );

    let mut av1 = stream(AVCodecID::Av1, None);
    assert_eq!(codec_string(&av1), "av01.0.04M.08");
    (av1.profile, av1.level) = (0, 8);
    av1.pixel_format = Some(AVPixelFormat::Yuv420p10le);
    assert_eq!(codec_string(&av1), "av01.0.08M.10");
  }

  #[test]
  fn aac_object_types() {
    assert_eq!(codec(AVCodecID::Aac, &[0x12, 0x10]), "mp4a.40.2");
    assert_eq!(codec(AVCodecID::Aac, &[0x28]), "mp4a.40.5");
    assert_eq!(codec(AVCodecID::Aac, &[0xE8, 0]), "mp4a.40.29");
    // USAC: escape, then 42 - 32 in six bits
    assert_eq!(codec(AVCodecID::Aac, &[0xF9, 0x40]), "mp4a.40.42");
    assert_eq!(codec(AVCodecID::Aac, &[]), "mp4a.40.2");
  }

  #[test]
  fn flac_description_is_a_stream_header() {
    let info = [7; FLAC_STREAMINFO_LEN];
    let result = description(&stream(AVCodecID::Flac, Some(&info))).unwrap();
    assert_eq!(result.len(), 42);
    assert_eq!(&result[..8], b"fLaC\x80\0\0\x22");
    assert_eq!(&result[8..], info);
  }

  #[test]
  fn colors_convert_both_ways() {
    assert!(StreamColor::default().to_webcodecs().is_none());
    let hdr = StreamColor {
      primaries: AVColorPrimaries::Bt2020 as i32,
      transfer: AVColorTransferCharacteristic::Smpte2084 as i32,
      matrix: AVColorSpace::Bt2020Ncl as i32,
      range: AVColorRange::Mpeg as i32,
    };
    let named = hdr.to_webcodecs().unwrap();
    assert_eq!(named.primaries, Some(VideoColorPrimaries::Bt2020));
    assert_eq!(named.transfer, Some(VideoTransferCharacteristics::Pq));
    assert_eq!(named.matrix, Some(VideoMatrixCoefficients::Bt2020Ncl));
    assert_eq!(named.full_range, Some(false));
    assert_eq!(StreamColor::from_webcodecs(&named), hdr);

    let srgb = VideoColorSpaceInit {
      transfer: Some(VideoTransferCharacteristics::Srgb),
      ..Default::default()
    };
    assert_eq!(StreamColor::from_webcodecs(&srgb).transfer, 13);
  }
}
