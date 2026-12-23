//! Tells the codec of a WebCodecs codec string.
//!
//! The muxers only need the codec and take any parameters after its name. VideoEncoder has its
//! own strict parser.

use crate::ffi::types::AVCodecID;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCodec {
  pub codec_id: AVCodecID,
}

/// Returns `None` if the codec string is not recognized.
pub fn parse_codec_string(codec: &str) -> Option<ParsedCodec> {
  let codec = codec.to_lowercase();
  let codec_id = match codec.as_str() {
    "vp8" => AVCodecID::Vp8,
    "vp9" => AVCodecID::Vp9,
    "av1" => AVCodecID::Av1,
    _ => match codec.get(..4)? {
      "vp09" => AVCodecID::Vp9,
      "av01" => AVCodecID::Av1,
      "avc1" | "avc3" => AVCodecID::H264,
      "hvc1" | "hev1" => AVCodecID::Hevc,
      _ => return None,
    },
  };
  Some(ParsedCodec { codec_id })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_decide_the_codec() {
    for (codec, codec_id) in [
      ("vp8", AVCodecID::Vp8),
      ("vp9", AVCodecID::Vp9),
      ("vp09.00.10.08.00", AVCodecID::Vp9),
      ("av1", AVCodecID::Av1),
      ("av01.0.04M.10.0.110", AVCodecID::Av1),
      ("avc1.42001f", AVCodecID::H264),
      ("avc3.640028", AVCodecID::H264),
      ("hev1.1.6.L120.B0", AVCodecID::Hevc),
      ("hvc1.2.4.L150.B0", AVCodecID::Hevc),
    ] {
      assert_eq!(parse_codec_string(codec), Some(ParsedCodec { codec_id }));
    }
    for codec in ["", "vp", "unknown-codec"] {
      assert_eq!(parse_codec_string(codec), None);
    }
  }
}
