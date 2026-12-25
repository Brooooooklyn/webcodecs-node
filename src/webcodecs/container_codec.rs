//! WebCodecs codec strings, descriptions, colour spaces and display ratios for
//! the streams of a container.
//!
//! FFmpeg describes a stream with numbers and with "extradata" whose form
//! differs per codec. WebCodecs wants an RFC 6381 string and the description
//! that the codec's registration defines.

use crate::codec::audio::aac::SAMPLE_RATES;
use crate::codec::audio::flac_stream_header;
use crate::codec::demuxer::{StreamColor, StreamInfo};
use crate::ffi::accessors::ffpixfmt_describe;
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
  AVRational,
};
use crate::webcodecs::bitstream;
use crate::webcodecs::bitstream::av1::Av1Config;
use crate::webcodecs::bitstream::bits::BitReader;
use crate::webcodecs::bitstream::codec_string::{
  Av1String, AvcString, ColorFields, HevcString, Vp9String,
};
use crate::webcodecs::bitstream::h264::is_avcc;
use crate::webcodecs::bitstream::hevc::is_hvcc;
use crate::webcodecs::video_frame::{
  VideoColorPrimaries, VideoColorSpaceInit, VideoMatrixCoefficients, VideoTransferCharacteristics,
  color_range, is_display_aspect_within_limits,
};

/// Length of the FLAC STREAMINFO block, which is FFmpeg's FLAC extradata.
pub(crate) const FLAC_STREAMINFO_LEN: usize = 34;

// ============================================================================
// Codec strings
// ============================================================================

/// The WebCodecs codec string of a stream.
pub fn codec_string(stream: &StreamInfo) -> String {
  // Whatever form the extradata has, its record says what the string needs
  let extradata = stream.extradata.as_deref();
  let record = extradata.and_then(|data| bitstream::description(stream.codec_id, Some(data), &[]));
  match stream.codec_id {
    AVCodecID::H264 => {
      let codec = h264_codec_string(record.as_deref());
      named_after_sample_entry(codec, stream.codec_tag)
    }
    AVCodecID::Hevc => {
      let codec = hevc_codec_string(record.as_deref());
      named_after_sample_entry(codec, stream.codec_tag)
    }
    AVCodecID::Vp8 => "vp8".to_string(),
    AVCodecID::Vp9 => vp9_codec_string(stream),
    AVCodecID::Av1 => av1_codec_string(stream, record.as_deref()),
    AVCodecID::Aac => aac_codec_string(extradata),
    AVCodecID::Opus => "opus".to_string(),
    AVCodecID::Mp3 => "mp3".to_string(),
    AVCodecID::Flac => "flac".to_string(),
    AVCodecID::Vorbis => "vorbis".to_string(),
    AVCodecID::Ac3 => "ac-3".to_string(),
    AVCodecID::Eac3 => "ec-3".to_string(),
    AVCodecID::PcmU8 => "pcm-u8".to_string(),
    AVCodecID::PcmS16le => "pcm-s16".to_string(),
    AVCodecID::PcmS24le => "pcm-s24".to_string(),
    AVCodecID::PcmS32le => "pcm-s32".to_string(),
    AVCodecID::PcmF32le => "pcm-f32".to_string(),
    AVCodecID::PcmMulaw => "ulaw".to_string(),
    AVCodecID::PcmAlaw => "alaw".to_string(),
    // No WebCodecs name: only tells the caller what the track is
    codec_id => format!("{codec_id:?}").to_lowercase(),
  }
}

/// The codec string with the name that the MP4 file has for the track, which says whether parameter sets
/// can be in the samples. For Matroska, which does not say it, they stay `avc1` and `hev1`.
fn named_after_sample_entry(codec: String, sample_entry: [u8; 4]) -> String {
  match &sample_entry {
    // The second ones are those of Dolby Vision
    b"avc3" | b"dvav" => codec.replacen("avc1", "avc3", 1),
    b"hvc1" | b"dvh1" => codec.replacen("hev1", "hvc1", 1),
    _ => codec,
  }
}

fn h264_codec_string(record: Option<&[u8]>) -> String {
  let avc = record
    .and_then(AvcString::from_record)
    .unwrap_or(AvcString {
      profile: 66,
      constraints: 0,
      level: 30,
    });
  avc.to_string()
}

fn hevc_codec_string(record: Option<&[u8]>) -> String {
  let hevc = record
    .and_then(HevcString::from_record)
    .unwrap_or(HevcString {
      profile_space: 0,
      profile: 1,
      // Compatible with Main and Main 10
      compatibility: 0x6000_0000,
      high_tier: false,
      level: 93,
      constraints: [0xB0, 0, 0, 0, 0, 0],
    });
  hevc.to_string()
}

/// Profile, level, bit depth and, for the profiles that are not 4:2:0, the
/// chroma format and the colours.
fn vp9_codec_string(stream: &StreamInfo) -> String {
  let format = PixelLayout::of(stream);
  let bit_depth = format.as_ref().map_or(8, |format| format.depth);
  let profile = u8::try_from(stream.profile)
    .ok()
    .filter(|&profile| profile <= 3)
    .unwrap_or(if bit_depth > 8 { 2 } else { 0 });
  let level = match u8::try_from(stream.level) {
    Ok(level) if (10..=62).contains(&level) => level,
    _ => vp9_level(stream),
  };
  let format = format.filter(|_| profile & 1 == 1);
  let vp9 = Vp9String {
    profile,
    level,
    bit_depth,
    // 4:4:0 has no number, and decodes like the profile's 4:4:4
    chroma: format.as_ref().map(|format| match format.chroma_shift {
      (1, 1) => 1,
      (1, 0) => 2,
      _ => 3,
    }),
    color: match format {
      Some(_) => stream.color.codec_string_fields(),
      None => ColorFields::default(),
    },
  };
  vp9.to_string()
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

/// Profile, level and tier, bit depth and, when they are not the defaults,
/// monochrome, chroma format and colours.
fn av1_codec_string(stream: &StreamInfo, record: Option<&[u8]>) -> String {
  let config = record.and_then(Av1Config::from_record).unwrap_or_else(|| {
    let format = PixelLayout::of(stream);
    let shift = format.as_ref().map_or((1, 1), |format| format.chroma_shift);
    Av1Config {
      profile: u8::try_from(stream.profile).map_or(0, |profile| profile.min(2)),
      level: u8::try_from(stream.level).map_or(4, |level| level.min(31)),
      high_tier: false,
      bit_depth: format.as_ref().map_or(8, |format| format.depth),
      monochrome: format.is_some_and(|format| format.monochrome),
      subsampling_x: shift.0 == 1,
      subsampling_y: shift.1 == 1,
      chroma_sample_position: 0,
    }
  });
  // The colours of 4:2:0 video are in the config, not in the string
  let is_420 = config.subsampling_x && config.subsampling_y && !config.monochrome;
  let color = match is_420 {
    true => ColorFields::default(),
    false => stream.color.codec_string_fields(),
  };
  Av1String::from_config(&config, color).to_string()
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

/// How many samples a frame of AAC has, and at which rate, by its AudioSpecificConfig (ISO/IEC
/// 14496-3). SBR gives twice as many at twice the rate.
pub fn aac_frame(config: &[u8]) -> Option<(u32, u32)> {
  const SBR: u32 = 5;
  const PS: u32 = 29;
  let mut reader = BitReader::new(config);
  let mut object_type = reader.bits(5)?;
  let sample_rate = |reader: &mut BitReader| match reader.bits(4)? {
    15 => reader.bits(24),
    index => SAMPLE_RATES.get(index as usize).copied(),
  };
  let rate = sample_rate(&mut reader)?;
  reader.skip(4); // channels
  if matches!(object_type, SBR | PS) {
    sample_rate(&mut reader)?;
    object_type = reader.bits(5)?;
  }
  // Main, LC, SSR and LTP
  let samples = match (object_type, reader.bit()?) {
    (1..=4, false) => 1024,
    (1..=4, true) => 960,
    _ => return None,
  };
  (rate > 0).then_some((samples, rate))
}

/// What the pixel format of a stream says about its samples.
struct PixelLayout {
  depth: u8,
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
      depth: out[4] as u8,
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
    // Without a record the packets are Annex B, and WebCodecs says so by
    // leaving the description out.
    AVCodecID::H264 if !is_avcc(data) => None,
    AVCodecID::Hevc if !is_hvcc(data) => None,
    AVCodecID::H264 | AVCodecID::Hevc | AVCodecID::Av1 => {
      bitstream::description(stream.codec_id, Some(data), &[])
    }
    // WebM and Matroska have codec features here, of which WebCodecs knows nothing
    AVCodecID::Vp8 | AVCodecID::Vp9 => None,
    AVCodecID::Flac if data.len() == FLAC_STREAMINFO_LEN => Some(flac_stream_header(data)),
    _ => Some(data.to_vec()),
  }
}

// ============================================================================
// Colour
// ============================================================================

impl StreamColor {
  fn codec_string_fields(self) -> ColorFields {
    ColorFields::of_codes(
      self.primaries,
      self.transfer,
      self.matrix,
      self.range == AVColorRange::Jpeg as i32,
    )
  }

  /// The WebCodecs colour space, or `None` when the stream says nothing that
  /// WebCodecs has a name for.
  pub fn to_webcodecs(self) -> Option<VideoColorSpaceInit> {
    let primaries = VideoColorPrimaries::from_av(AVColorPrimaries::from_code(self.primaries));
    let transfer = VideoTransferCharacteristics::from_av(AVColorTransferCharacteristic::from_code(
      self.transfer,
    ));
    let matrix = VideoMatrixCoefficients::from_av(AVColorSpace::from_code(self.matrix));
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
        .map_or(AVColorPrimaries::Unspecified, |value| value.to_av()) as i32,
      transfer: color
        .transfer
        .map_or(AVColorTransferCharacteristic::Unspecified, |value| {
          value.to_av()
        }) as i32,
      matrix: color
        .matrix
        .map_or(AVColorSpace::Unspecified, |value| value.to_av()) as i32,
      range: color
        .full_range
        .map_or(AVColorRange::Unspecified, color_range) as i32,
    }
  }
}

// ============================================================================
// Shape
// ============================================================================

/// `displayAspectWidth` and `displayAspectHeight` of a stream whose pixels are
/// not square, or whose container says that they are square and its bitstream
/// that they are not: a copy of the stream would lose that otherwise. A ratio
/// that no VideoFrame can be shown with is left out.
pub fn display_aspect(stream: &StreamInfo) -> Option<(u32, u32)> {
  let size = stream.width.zip(stream.height)?;
  let as_unsigned =
    |ratio: AVRational| Some((ratio.num.try_into().ok()?, ratio.den.try_into().ok()?));
  let aspect = match stream.display_aspect {
    Some(aspect) => as_unsigned(aspect)?,
    None => size,
  };
  if !is_same_aspect(aspect, size, size) {
    return is_display_aspect_within_limits(size, aspect).then_some(aspect);
  }
  let square = AVRational::reduce(size.0.into(), size.1.into());
  as_unsigned(square).filter(|_| stream.coded_pixels_are_oblong)
}

/// Whether two ratios of width to height give a picture of `size` the same
/// shape. A row or column more or less is the same shape: the display size in
/// Matroska is rounded to pixels.
pub fn is_same_aspect(a: (u32, u32), b: (u32, u32), size: (u32, u32)) -> bool {
  let relation = f64::from(a.0) * f64::from(b.1) / (f64::from(a.1) * f64::from(b.0));
  (relation - 1.0).abs() * f64::from(size.0.min(size.1)) < 1.0
}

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
      codec_tag: [0; 4],
      width: Some(320),
      height: Some(240),
      pixel_format: Some(AVPixelFormat::Yuv420p),
      sample_rate: None,
      channels: None,
      priming: 0,
      late: 0,
      time_base: (1, 1000),
      duration: None,
      extradata: extradata.map(<[u8]>::to_vec),
      profile: -99,
      level: -99,
      frame_rate: (0, 0),
      color: StreamColor::default(),
      display_matrix: None,
      display_aspect: None,
      coded_pixels_are_oblong: false,
      attached_picture: false,
      is_encrypted: false,
    }
  }

  fn codec(codec_id: AVCodecID, extradata: &[u8]) -> String {
    codec_string(&stream(codec_id, Some(extradata)))
  }

  #[test]
  fn the_length_of_a_frame_of_aac() {
    for (config, frame) in [
      (&[0x12, 0x10][..], Some((1024, 44_100))),
      // 960 samples
      (&[0x12, 0x14], Some((960, 44_100))),
      // A rate of its own
      (&[0x17, 0x80, 0x5D, 0xC0, 0x10], Some((1024, 48_000))),
      // HE-AAC, with the rate of its core
      (&[0x2B, 0x11, 0x88, 0x00], Some((1024, 24_000))),
      // Low delay
      (&[0xB9, 0x90], None),
      // A rate that does not exist
      (&[0x16, 0x90], None),
      (&[0x12], None),
      (&[], None),
    ] {
      assert_eq!(aac_frame(config), frame, "{config:x?}");
    }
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
  fn sample_entries_name_the_codec() {
    for (codec_id, tag, expected) in [
      (AVCodecID::Hevc, b"hvc1", "hvc1.1.6.L93.B0"),
      (AVCodecID::Hevc, b"dvh1", "hvc1.1.6.L93.B0"),
      (AVCodecID::Hevc, b"hev1", "hev1.1.6.L93.B0"),
      (AVCodecID::Hevc, b"dvhe", "hev1.1.6.L93.B0"),
      (AVCodecID::H264, b"avc1", "avc1.42001E"),
      (AVCodecID::H264, b"avc3", "avc3.42001E"),
      (AVCodecID::Vp9, b"hvc1", "vp09.00.20.08"),
    ] {
      let mut stream = stream(codec_id, None);
      stream.codec_tag = *tag;
      assert_eq!(codec_string(&stream), expected);
    }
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
  fn display_aspects() {
    let mut video = stream(AVCodecID::H264, None);
    assert_eq!(display_aspect(&video), None);
    for (width, height, (num, den), expected) in [
      (320, 240, (16, 9), Some((16, 9))),
      (1440, 1080, (16, 9), Some((16, 9))),
      (320, 240, (4, 3), None),
      // Rounded to whole pixels: 853.3 wide, and 480.4 high
      (854, 480, (16, 9), None),
      (854, 480, (853, 480), None),
      (480, 854, (479, 854), None),
      (16, 16, (17, 16), Some((17, 16))),
      // More than a VideoFrame can have
      (320, 240, (1, 1_000_000_000), None),
      (320, 240, (i32::MAX, 1), None),
      (320, 240, (136, 1), Some((136, 1))),
      (320, 240, (137, 1), None),
      (32_767, 16, (1, 1), None),
      // Broken
      (320, 240, (0, 1), None),
      (320, 240, (-16, 9), None),
    ] {
      (video.width, video.height) = (Some(width), Some(height));
      video.display_aspect = Some(AVRational::new(num, den));
      assert_eq!(
        display_aspect(&video),
        expected,
        "{num}:{den} for {width}x{height}"
      );
    }
    // The container corrects what the bitstream says
    video.coded_pixels_are_oblong = true;
    for (width, height, aspect, expected) in [
      (320, 240, None, (4, 3)),
      (854, 480, Some((16, 9)), (427, 240)),
      (320, 240, Some((16, 9)), (16, 9)),
    ] {
      (video.width, video.height) = (Some(width), Some(height));
      video.display_aspect = aspect.map(|(num, den)| AVRational::new(num, den));
      assert_eq!(display_aspect(&video), Some(expected));
    }
    (video.width, video.height) = (None, None);
    video.display_aspect = Some(AVRational::new(16, 9));
    assert_eq!(display_aspect(&video), None);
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
      transfer: Some(VideoTransferCharacteristics::Iec6196621),
      ..Default::default()
    };
    assert_eq!(StreamColor::from_webcodecs(&srgb).transfer, 13);
  }
}
