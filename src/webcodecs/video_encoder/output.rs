//! Turns the packets of the encoder session into chunks and their metadata.

use crate::codec::encoder::{ColorTags, EncodedPacket, VideoCodec};
use crate::codec::{EncodedData, Frame};
use crate::ffi::{
  AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
};
use crate::webcodecs::bitstream;
use crate::webcodecs::bitstream::h264::is_avcc;
use crate::webcodecs::bitstream::nal::{annexb_nals, to_length_prefixed};
use crate::webcodecs::buffer_source::NewUint8Array;
use crate::webcodecs::video_frame::{VideoColorSpace, color_range};
use crate::webcodecs::{
  EncodedVideoChunk, EncodedVideoChunkInner, EncodedVideoChunkType, VideoColorPrimaries,
  VideoColorSpaceInit, VideoMatrixCoefficients, VideoTransferCharacteristics,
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
    let dts_us = Some(packet.dts());
    let prefixed = (self.format.length_prefixed && is_annexb)
      .then(|| to_length_prefixed(&annexb_nals(packet.as_slice()), 4))
      .flatten();
    let data = prefixed.map_or_else(|| EncodedData::Packet(packet), EncodedData::Bytes);
    let chunk_type = if is_key {
      EncodedVideoChunkType::Key
    } else {
      EncodedVideoChunkType::Delta
    };
    let chunk = EncodedVideoChunk::from(EncodedVideoChunkInner {
      data,
      chunk_type,
      timestamp_us: timestamp,
      duration_us: duration,
      dts_us,
    });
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
  fn alpha(&self, encoded: &EncodedPacket) -> Option<NewUint8Array> {
    if !self.format.alpha || self.format.codec == VideoCodec::Hevc {
      return None;
    }
    let (_id, data) = encoded
      .packet
      .get_matroska_blockadditional()?
      .split_first_chunk::<8>()?;
    (!data.is_empty()).then(|| NewUint8Array::from(data))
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
      description: self.description.clone().map(NewUint8Array::from),
      color_space: Some(color_space(&self.color)),
      display_aspect_width: display_width,
      display_aspect_height: display_height,
      rotation: (rotation != 0.0).then_some(rotation),
      flip: flip.then_some(true),
    }
  }
}

/// The colours of a VideoFrame. When `color_space` was derived from an AVFrame, a member that
/// WebCodecs has no name for falls back to `frame`'s own H.273 tag (even if all four fall outside
/// WebCodecs' enum subset). An explicit empty `colorSpace: {}` or `colorSpaceConversion: "none"`
/// stays unspecified.
pub(super) fn color_tags(color_space: &VideoColorSpace, frame: &Frame) -> ColorTags {
  if color_space.uses_frame_tags() {
    ColorTags {
      primaries: color_space
        .primaries()
        .map_or_else(|| frame.color_primaries(), VideoColorPrimaries::to_av),
      transfer: color_space
        .transfer()
        .map_or_else(|| frame.color_trc(), VideoTransferCharacteristics::to_av),
      matrix: color_space
        .matrix()
        .map_or_else(|| frame.colorspace(), VideoMatrixCoefficients::to_av),
      range: color_space
        .full_range()
        .map_or_else(|| frame.color_range(), color_range),
    }
  } else {
    ColorTags {
      primaries: color_space
        .primaries()
        .map_or(AVColorPrimaries::Unspecified, VideoColorPrimaries::to_av),
      transfer: color_space.transfer().map_or(
        AVColorTransferCharacteristic::Unspecified,
        VideoTransferCharacteristics::to_av,
      ),
      matrix: color_space
        .matrix()
        .map_or(AVColorSpace::Unspecified, VideoMatrixCoefficients::to_av),
      range: color_space
        .full_range()
        .map_or(AVColorRange::Unspecified, color_range),
    }
  }
}

fn color_space(color: &ColorTags) -> VideoColorSpaceInit {
  VideoColorSpaceInit {
    primaries: VideoColorPrimaries::from_av(color.primaries),
    transfer: VideoTransferCharacteristics::from_av(color.transfer),
    matrix: VideoMatrixCoefficients::from_av(color.matrix),
    full_range: match color.range {
      AVColorRange::Jpeg => Some(true),
      AVColorRange::Mpeg => Some(false),
      AVColorRange::Unspecified => None,
    },
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ffi::AVPixelFormat;
  use crate::webcodecs::video_frame::color_space_from_frame;

  #[test]
  fn color_tags_keep_out_of_enum_frame_tags_but_honour_explicit_empty() {
    let mut frame = Frame::new_video(4, 4, AVPixelFormat::Yuv420p).unwrap();
    frame.set_color_primaries(AVColorPrimaries::Smpte431);
    frame.set_color_trc(AVColorTransferCharacteristic::Gamma22);
    frame.set_colorspace(AVColorSpace::Fcc);
    frame.set_color_range(AVColorRange::Unspecified);

    let from_frame = color_space_from_frame(&frame);
    assert_eq!(
      color_tags(&from_frame, &frame),
      ColorTags {
        primaries: AVColorPrimaries::Smpte431,
        transfer: AVColorTransferCharacteristic::Gamma22,
        matrix: AVColorSpace::Fcc,
        range: AVColorRange::Unspecified,
      }
    );

    let explicit_empty = VideoColorSpace::from_init(Some(VideoColorSpaceInit::default()));
    assert_eq!(color_tags(&explicit_empty, &frame), ColorTags::default());
    assert_eq!(
      color_tags(&VideoColorSpace::default(), &frame),
      ColorTags::default()
    );
  }
}
