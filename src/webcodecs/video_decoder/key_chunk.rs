//! The first chunk after configure() or flush() has to be one that a decoder can start from.

use crate::ffi::AVCodecID;
use crate::webcodecs::bitstream::nal::{nals, to_framing};
use crate::webcodecs::bitstream::{
  NalFraming, NalTypes, description_nals, is_key_frame, stream_framing,
};

use super::config::DecoderPlan;

pub(super) const REQUIRED: &str = "A key frame is required after configure() or flush().";

/// Checks the chunks marked as `key` of one configuration.
pub(super) struct KeyChunkCheck {
  codec: AVCodecID,
  framing: NalFraming,
  /// How the chunks have their NAL units, once there was one to start with.
  stream_framing: Option<NalFraming>,
  has_description: bool,
  /// What the description and the key chunks so far contained: a decoder keeps its parameter sets
  /// over a flush().
  known: NalTypes,
}

impl KeyChunkCheck {
  pub(super) fn new(plan: &DecoderPlan) -> Self {
    let description = plan.description.as_deref();
    let sets = description_nals(plan.codec, description.unwrap_or_default());
    Self {
      codec: plan.codec,
      framing: plan.framing,
      stream_framing: None,
      has_description: description.is_some(),
      known: NalTypes::of(plan.codec, &sets),
    }
  }

  /// Fails with the message for the DataError. The wording is Chrome's where Chrome has the error.
  pub(super) fn check(&mut self, data: &[u8]) -> Result<(), String> {
    let (stream, sets) = match self.codec {
      AVCodecID::H264 => ("AVC formatted H.264", "SPS and PPS"),
      AVCodecID::Hevc => ("HEVC formatted H.265", "VPS, SPS and PPS"),
      _ => ("", ""),
    };
    let stream_framing =
      (self.stream_framing).unwrap_or_else(|| stream_framing(self.codec, data, self.framing));
    let data = to_framing(data, stream_framing, self.framing);
    if !is_key_frame(self.codec, &data, self.framing) {
      return Err(if sets.is_empty() || self.has_description {
        format!("An EncodedVideoChunk was marked as type `key` but wasn't a key frame. {REQUIRED}")
      } else {
        format!(
          "{REQUIRED} If you're using {stream} you must fill out the description field in the \
           VideoDecoderConfig."
        )
      });
    }
    if sets.is_empty() {
      return Ok(());
    }
    let types = NalTypes::of(self.codec, &nals(&data, self.framing));
    let known = self.known.and(types);
    if !known.have_parameter_sets(self.codec) {
      return Err(format!(
        "The parameter sets ({sets}) of the stream are missing. Fill out the description field in \
         the VideoDecoderConfig, or put them in front of the first key frame."
      ));
    }
    self.known = known;
    self.stream_framing = Some(stream_framing);
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::webcodecs::VideoDecoderConfig;
  use crate::webcodecs::bitstream::nal::{to_annexb, to_length_prefixed};

  fn check(codec: &str, description: Option<Vec<u8>>) -> KeyChunkCheck {
    let config = VideoDecoderConfig {
      codec: codec.into(),
      description,
      ..Default::default()
    };
    KeyChunkCheck::new(&DecoderPlan::resolve(&config).unwrap())
  }

  const SPS: &[u8] = &[0x67, 0x42, 0x00, 0x1e, 0xda, 0x05, 0x07, 0xe4, 0x40];
  const PPS: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
  const IDR: &[u8] = &[0x65, 0x88, 1];
  const DELTA: &[u8] = &[0x41, 0x9a, 1];

  #[test]
  fn parameter_sets_come_from_the_chunk_or_the_description() {
    let mut in_band = check("avc1.42001E", None);
    for nals in [&[IDR][..], &[SPS, IDR]] {
      for data in [to_annexb(nals), to_length_prefixed(nals, 4).unwrap()] {
        let message = in_band.check(&data).unwrap_err();
        assert!(message.contains("(SPS and PPS)") && message.contains("description field"));
      }
    }
    assert_eq!(in_band.check(&to_annexb(&[SPS, PPS, IDR])), Ok(()));
    // Known from now on
    assert_eq!(in_band.check(&to_annexb(&[IDR])), Ok(()));

    let record = [
      &[1, 0x42, 0, 0x1e, 0xff, 0xe1, 0, SPS.len() as u8][..],
      SPS,
      &[1, 0, PPS.len() as u8],
      PPS,
    ]
    .concat();
    let mut described = check("avc1.42001E", Some(record));
    assert_eq!(
      described.check(&to_length_prefixed(&[IDR], 4).unwrap()),
      Ok(())
    );
    let mut annexb = check("avc1.42001E", Some(to_annexb(&[SPS, PPS])));
    assert_eq!(annexb.check(&to_annexb(&[IDR])), Ok(()));
    // A record without any, as avc3 allows
    let empty = vec![1, 0x42, 0, 0x1e, 0xff, 0xe0, 0];
    let mut empty = check("avc3.42001E", Some(empty));
    assert!(
      empty
        .check(&to_length_prefixed(&[IDR], 4).unwrap())
        .is_err()
    );
    let complete = to_length_prefixed(&[SPS, PPS, IDR], 4).unwrap();
    assert_eq!(empty.check(&complete), Ok(()));

    let mut hevc = check("hvc1.1.6.L93.B0", None);
    let (vps, sps, idr): (&[u8], &[u8], &[u8]) = (&[0x40, 1, 1], &[0x42, 1, 1], &[0x26, 1, 0x80]);
    let message = hevc.check(&to_annexb(&[vps, sps, idr])).unwrap_err();
    assert!(message.contains("(VPS, SPS and PPS)"));
    let complete: [&[u8]; 4] = [vps, sps, &[0x44, 1, 1], idr];
    assert_eq!(hevc.check(&to_annexb(&complete)), Ok(()));
  }

  #[test]
  fn a_later_key_chunk_has_the_framing_of_the_first() {
    let complete = [SPS, PPS, IDR];
    let lengths = |nals: &[&[u8]]| to_length_prefixed(nals, 4).unwrap();
    // Its size makes the start code and the type of the slice a length of all that follows.
    let mut slice = vec![0, 0, 1, 0x65, 0x88];
    slice.resize(4 + 0x165, 0xaa);
    let mut annexb = check("avc1.42001E", None);
    assert_eq!(annexb.check(&to_annexb(&complete)), Ok(()));
    assert_eq!(annexb.check(&slice), Ok(()));
    assert!(annexb.check(&lengths(&complete)).is_err());

    // What failed does not count as the first.
    let mut prefixed = check("avc1.42001E", None);
    assert!(prefixed.check(&to_annexb(&[SPS, IDR])).is_err());
    assert_eq!(prefixed.check(&lengths(&complete)), Ok(()));
    assert_eq!(prefixed.check(&lengths(&[IDR])), Ok(()));
  }

  #[test]
  fn what_is_no_key_frame_may_lack_the_description() {
    let mut plain = check("avc1.42001E", None);
    let two_byte_lengths = to_length_prefixed(&[SPS, PPS, IDR], 2).unwrap();
    for data in [&to_annexb(&[SPS, PPS, DELTA])[..], &two_byte_lengths, &[]] {
      let message = plain.check(data).unwrap_err();
      assert!(message.starts_with(REQUIRED) && message.contains("AVC formatted H.264"));
    }
    let mut described = check("avc1.42001E", Some(to_annexb(&[SPS, PPS])));
    let message = described.check(&to_annexb(&[DELTA])).unwrap_err();
    assert!(message.contains("wasn't a key frame"));
    let message = check("vp8", None).check(&[1; 10]).unwrap_err();
    assert!(message.contains("wasn't a key frame"));
  }
}
