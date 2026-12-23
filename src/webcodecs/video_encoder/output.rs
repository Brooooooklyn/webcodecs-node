//! Turns the packets of the encoder session into chunks and their metadata.

use napi::bindgen_prelude::{Either, Uint8Array};

use crate::codec::Frame;
use crate::codec::encoder::{ColorTags, EncodedPacket, VideoCodec};
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
};
use crate::webcodecs::bitstream;
use crate::webcodecs::bitstream::h264::is_avcc;
use crate::webcodecs::bitstream::nal::{annexb_nals, to_length_prefixed};
use crate::webcodecs::{
  EncodedVideoChunk, EncodedVideoChunkType, VideoColorPrimaries, VideoColorSpaceInit,
  VideoMatrixCoefficients, VideoTransferCharacteristics,
};

use super::types::{EncodedVideoChunkMetadata, SvcOutputMetadata, VideoDecoderConfigOutput};

/// The part of a VideoEncoderConfig that shapes the output but not the encoder.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct OutputFormat {
  pub codec_string: String,
  pub codec: VideoCodec,
  pub width: u32,
  pub height: u32,
  pub display_size: Option<(u32, u32)>,
  /// NAL units behind lengths and parameter sets in the description, rather than Annex B.
  pub length_prefixed: bool,
  pub alpha: bool,
}

/// How a renderer has to turn the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Orientation {
  pub rotation: f64,
  pub flip: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct DecoderConfig {
  format: OutputFormat,
  orientation: Orientation,
  color: ColorTags,
  description: Option<Vec<u8>>,
}

pub(super) type Output = (EncodedVideoChunk, EncodedVideoChunkMetadata);

pub(super) struct OutputStream {
  pub format: OutputFormat,
  pub orientation: Orientation,
  /// The "active output config": the last decoderConfig JS has seen.
  announced: Option<DecoderConfig>,
}

impl OutputStream {
  pub fn new(format: OutputFormat) -> Self {
    Self {
      format,
      orientation: Orientation::default(),
      announced: None,
    }
  }

  pub fn convert(&mut self, encoded: EncodedPacket) -> Output {
    let is_key = encoded.packet.is_key();
    let decoder_config = if is_key {
      self.new_decoder_config(&encoded)
    } else {
      None
    };
    let metadata = EncodedVideoChunkMetadata {
      decoder_config,
      svc: encoded.temporal_layer.map(|layer| SvcOutputMetadata {
        temporal_layer_id: Some(u32::from(layer)),
      }),
      alpha_side_data: self.alpha(&encoded),
    };

    // An encoder whose extradata is a record (avcC, or hvcC, which starts the same) already
    // writes lengths.
    let extradata = encoded.stream.extradata.as_deref();
    let is_annexb = !extradata.is_some_and(is_avcc);
    let EncodedPacket {
      packet,
      timestamp,
      duration,
      ..
    } = encoded;
    let decode_timestamp = packet.dts();
    let prefixed = (self.format.length_prefixed && is_annexb)
      .then(|| to_length_prefixed(&annexb_nals(packet.as_slice()), 4))
      .flatten();
    let data = prefixed.map_or_else(|| Either::B(packet), Either::A);
    let chunk_type = if is_key {
      EncodedVideoChunkType::Key
    } else {
      EncodedVideoChunkType::Delta
    };
    let chunk =
      EncodedVideoChunk::from_encoder(data, chunk_type, timestamp, duration, decode_timestamp);
    (chunk, metadata)
  }

  /// The decoderConfig of a key frame, if it differs from the last one.
  fn new_decoder_config(&mut self, encoded: &EncodedPacket) -> Option<VideoDecoderConfigOutput> {
    let extradata = encoded.stream.extradata.as_deref();
    let data = encoded.packet.as_slice();
    let codec = match self.format.codec {
      VideoCodec::H264 if self.format.length_prefixed => Some(AVCodecID::H264),
      VideoCodec::Hevc if self.format.length_prefixed => Some(AVCodecID::Hevc),
      // The AV1 registration has no description. It is an extension the muxers need, and
      // decoders ignore it.
      VideoCodec::Av1 => Some(AVCodecID::Av1),
      _ => None,
    };
    let description = codec.map(|codec| bitstream::description(codec, extradata, data));
    if description == Some(None) {
      // Without parameter sets the config would be useless, so it has to wait for a key frame
      // that has them.
      tracing::warn!(
        target: "webcodecs",
        "No parameter sets for the decoderConfig of {}", self.format.codec_string
      );
      return None;
    }
    let config = DecoderConfig {
      format: self.format.clone(),
      orientation: self.orientation,
      color: encoded.stream.color,
      description: description.flatten(),
    };
    if self.announced.as_ref() == Some(&config) {
      return None;
    }
    let output = config.to_output();
    self.announced = Some(config);
    Some(output)
  }

  /// The encoded alpha plane of VP8 and VP9. FFmpeg gives it as a Matroska BlockAdditional, whose
  /// data follows its 8-byte id. HEVC keeps alpha inside the bitstream.
  fn alpha(&self, encoded: &EncodedPacket) -> Option<Uint8Array> {
    if !self.format.alpha || self.format.codec == VideoCodec::Hevc {
      return None;
    }
    let (_id, data) = encoded
      .packet
      .get_matroska_blockadditional()?
      .split_first_chunk::<8>()?;
    (!data.is_empty()).then(|| Uint8Array::from(data.to_vec()))
  }
}

impl DecoderConfig {
  fn to_output(&self) -> VideoDecoderConfigOutput {
    let Orientation { rotation, flip } = self.orientation;
    let (display_width, display_height) = self.format.display_size.unzip();
    VideoDecoderConfigOutput {
      codec: self.format.codec_string.clone(),
      coded_width: Some(self.format.width),
      coded_height: Some(self.format.height),
      description: self.description.clone().map(Uint8Array::from),
      color_space: Some(color_space(&self.color)),
      display_aspect_width: display_width,
      display_aspect_height: display_height,
      rotation: (rotation != 0.0).then_some(rotation),
      flip: flip.then_some(true),
    }
  }
}

/// The colours of a VideoFrame. A member that WebCodecs has no name for is missing in its
/// colour space, but `frame` still knows it. Without any member the colours are unspecified.
pub(super) fn color_tags(color_space: &VideoColorSpaceInit, frame: &Frame) -> ColorTags {
  let VideoColorSpaceInit {
    primaries,
    transfer,
    matrix,
    full_range,
  } = color_space;
  if primaries.is_none() && transfer.is_none() && matrix.is_none() && full_range.is_none() {
    return ColorTags::default();
  }
  use AVColorTransferCharacteristic as Transfer;
  ColorTags {
    primaries: match primaries {
      None => frame.color_primaries(),
      Some(VideoColorPrimaries::Bt709) => AVColorPrimaries::Bt709,
      Some(VideoColorPrimaries::Bt470bg) => AVColorPrimaries::Bt470bg,
      Some(VideoColorPrimaries::Smpte170m) => AVColorPrimaries::Smpte170m,
      Some(VideoColorPrimaries::Bt2020) => AVColorPrimaries::Bt2020,
      Some(VideoColorPrimaries::Smpte432) => AVColorPrimaries::Smpte432,
    },
    transfer: match transfer {
      None => frame.color_trc(),
      Some(VideoTransferCharacteristics::Bt709) => Transfer::Bt709,
      Some(VideoTransferCharacteristics::Smpte170m) => Transfer::Smpte170m,
      Some(VideoTransferCharacteristics::Iec6196621 | VideoTransferCharacteristics::Srgb) => {
        Transfer::Iec61966_2_1
      }
      Some(VideoTransferCharacteristics::Linear) => Transfer::Linear,
      Some(VideoTransferCharacteristics::Pq) => Transfer::Smpte2084,
      Some(VideoTransferCharacteristics::Hlg) => Transfer::AribStdB67,
    },
    matrix: match matrix {
      None => frame.colorspace(),
      Some(VideoMatrixCoefficients::Rgb) => AVColorSpace::Rgb,
      Some(VideoMatrixCoefficients::Bt709) => AVColorSpace::Bt709,
      Some(VideoMatrixCoefficients::Bt470bg) => AVColorSpace::Bt470bg,
      Some(VideoMatrixCoefficients::Smpte170m) => AVColorSpace::Smpte170m,
      Some(VideoMatrixCoefficients::Bt2020Ncl) => AVColorSpace::Bt2020Ncl,
    },
    range: match full_range {
      None => frame.color_range(),
      Some(true) => AVColorRange::Jpeg,
      Some(false) => AVColorRange::Mpeg,
    },
  }
}

fn color_space(color: &ColorTags) -> VideoColorSpaceInit {
  use AVColorTransferCharacteristic as Transfer;
  VideoColorSpaceInit {
    primaries: match color.primaries {
      AVColorPrimaries::Bt709 => Some(VideoColorPrimaries::Bt709),
      AVColorPrimaries::Bt470bg => Some(VideoColorPrimaries::Bt470bg),
      AVColorPrimaries::Smpte170m => Some(VideoColorPrimaries::Smpte170m),
      AVColorPrimaries::Bt2020 => Some(VideoColorPrimaries::Bt2020),
      AVColorPrimaries::Smpte432 => Some(VideoColorPrimaries::Smpte432),
      _ => None,
    },
    transfer: match color.transfer {
      Transfer::Bt709 => Some(VideoTransferCharacteristics::Bt709),
      Transfer::Smpte170m => Some(VideoTransferCharacteristics::Smpte170m),
      Transfer::Iec61966_2_1 => Some(VideoTransferCharacteristics::Iec6196621),
      Transfer::Linear => Some(VideoTransferCharacteristics::Linear),
      Transfer::Smpte2084 => Some(VideoTransferCharacteristics::Pq),
      Transfer::AribStdB67 => Some(VideoTransferCharacteristics::Hlg),
      _ => None,
    },
    matrix: match color.matrix {
      AVColorSpace::Rgb => Some(VideoMatrixCoefficients::Rgb),
      AVColorSpace::Bt709 => Some(VideoMatrixCoefficients::Bt709),
      AVColorSpace::Bt470bg => Some(VideoMatrixCoefficients::Bt470bg),
      AVColorSpace::Smpte170m => Some(VideoMatrixCoefficients::Smpte170m),
      AVColorSpace::Bt2020Ncl => Some(VideoMatrixCoefficients::Bt2020Ncl),
      _ => None,
    },
    full_range: match color.range {
      AVColorRange::Jpeg => Some(true),
      AVColorRange::Mpeg => Some(false),
      AVColorRange::Unspecified => None,
    },
  }
}
