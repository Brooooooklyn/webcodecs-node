//! What the encoder, the decoder, the muxers and the demuxers read and write of a coded video
//! stream themselves: codec strings, descriptions (avcC, hvcC, av1C), parameter sets and the
//! framing of NAL units. FFmpeg does the rest.
//!
//! Everything here works on untrusted bytes: a parse that fails returns `None`.

pub mod av1;
mod bits;
pub mod codec_string;
pub mod h264;
pub mod hevc;
pub mod nal;
#[cfg(test)]
mod record_tests;
mod vpx;

pub use codec_string::CodecString;
pub use nal::NalFraming;

use crate::ffi::AVCodecID;
use h264::H264Sps;

/// The SPS of an H.264 chunk that carries its own parameter sets (SPS and PPS).
pub fn h264_in_band_sps(data: &[u8], framing: NalFraming) -> Option<H264Sps> {
  let nals = nal::nals(data, framing);
  let of_type = |kind: u8| nals.iter().find(move |nal| h264::nal_type(nal) == kind);
  of_type(h264::NAL_PPS)?;
  H264Sps::parse(of_type(h264::NAL_SPS)?)
}

/// Whether the frame a `key` chunk holds really is one a decoder can start from. As in Chrome, a
/// VP8, VP9 or AV1 chunk whose headers make no sense is not. `None` for an H.264 or HEVC chunk
/// without a picture: parameter sets may come in a chunk of their own.
pub fn is_key_frame(codec: AVCodecID, data: &[u8], framing: NalFraming) -> Option<bool> {
  match codec {
    AVCodecID::H264 => h264::is_key_frame(&nal::nals(data, framing)),
    AVCodecID::Hevc => hevc::is_key_frame(&nal::nals(data, framing)),
    AVCodecID::Vp8 => Some(vpx::is_vp8_key_frame(data)),
    AVCodecID::Vp9 => Some(vpx::is_vp9_key_frame(data)),
    AVCodecID::Av1 => Some(av1::is_key_frame(data)),
    _ => None,
  }
}

/// Frames a chunk displays. Only VP9 is parsed: its decoder (vp9.c) is the one that outputs
/// stored references again with the metadata of the packet that made them. Any other chunk
/// displays one.
pub fn display_event_count(codec: AVCodecID, data: &[u8]) -> u32 {
  match codec {
    AVCodecID::Vp9 => vpx::vp9_display_count(data),
    _ => 1,
  }
}

/// The chunk with `sets` in front of its picture, behind an access unit delimiter. `None` when it
/// has them already, or when it cannot be read or written in its framing.
pub fn with_parameter_sets(
  codec: AVCodecID,
  chunk: &[u8],
  framing: NalFraming,
  sets: impl IntoIterator<Item = impl AsRef<[u8]>>,
) -> Option<Vec<u8>> {
  let nals = nal::nals(chunk, framing);
  let is_delimiter = |nal: &&[u8]| match codec {
    AVCodecID::H264 => h264::nal_type(nal) == h264::NAL_AUD,
    _ => hevc::nal_type(nal) == hevc::NAL_AUD,
  };
  let delimiters = usize::from(is_delimiter(nals.first()?));
  let sets: Vec<_> = sets.into_iter().collect();
  let missing = sets
    .iter()
    .map(AsRef::as_ref)
    .filter(|set| !nals.contains(set));
  let mut result = nals[..delimiters].to_vec();
  result.extend(missing);
  if result.len() == delimiters {
    return None;
  }
  result.extend(&nals[delimiters..]);
  match framing {
    NalFraming::AnnexB => Some(nal::to_annexb(&result)),
    NalFraming::LengthPrefixed(size) => nal::to_length_prefixed(&result, size),
  }
}

/// The description of a stream in the form that the WebCodecs registry gives, made from the
/// extradata of an encoder or a container (a record, Annex B or OBUs) or else from a key frame.
/// `None` when neither has the parameter sets, and for VP8 and VP9, which have no description.
pub fn description(
  codec: AVCodecID,
  extradata: Option<&[u8]>,
  key_frame: &[u8],
) -> Option<Vec<u8>> {
  match codec {
    AVCodecID::H264 => h264::avcc(extradata, key_frame),
    AVCodecID::Hevc => hevc::hvcc(extradata, key_frame),
    AVCodecID::Av1 => av1::av1c(extradata.unwrap_or(key_frame)),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::bits::Bits;
  use super::*;

  #[test]
  fn h264_key_frames() {
    let key =
      |nals: &[&[u8]]| is_key_frame(AVCodecID::H264, &nal::to_annexb(nals), NalFraming::AnnexB);
    let slice = |slice_type| Bits::default().ue(0).ue(slice_type).u(0xff, 8).nal(&[0x41]);
    let (p, i, all_i) = (slice(5), slice(2), slice(7));
    let recovery_point = [6, 6, 1, 0xc4, 0x80];
    let user_data = [6, 5, 2, 6, 6, 0x80];
    assert_eq!(key(&[&[0x67, 1], &[0x68, 1], &[0x65, 0x88]]), Some(true));
    assert_eq!(key(&[&p]), Some(false));
    assert_eq!(key(&[&i]), Some(true));
    assert_eq!(key(&[&all_i, &all_i]), Some(true));
    assert_eq!(key(&[&i, &p]), Some(false));
    assert_eq!(key(&[&recovery_point, &p]), Some(true));
    assert_eq!(key(&[&user_data, &p]), Some(false));
    // Nothing to judge by: left to the decoder.
    assert_eq!(key(&[&[0x67, 1], &[0x68, 1]]), None);
    assert_eq!(key(&[]), None);
    assert_eq!(
      is_key_frame(
        AVCodecID::H264,
        &[0, 0, 9, 1],
        NalFraming::LengthPrefixed(2)
      ),
      None
    );
  }

  #[test]
  fn parameter_sets_go_in_front_of_the_picture() {
    let prefixed = NalFraming::LengthPrefixed(2);
    let sets: [&[u8]; 2] = [&[0x67, 1], &[0x68, 2]];
    let add = |chunk: &[u8]| with_parameter_sets(AVCodecID::H264, chunk, prefixed, sets);
    let with_delimiter = [0, 2, 9, 0xf0, 0, 1, 0x65];
    assert_eq!(
      add(&with_delimiter).unwrap(),
      [0, 2, 9, 0xf0, 0, 2, 0x67, 1, 0, 2, 0x68, 2, 0, 1, 0x65]
    );
    let has_one = [0, 2, 0x67, 1, 0, 1, 0x65];
    let complete = add(&has_one).unwrap();
    assert_eq!(complete, [0, 2, 0x68, 2, 0, 2, 0x67, 1, 0, 1, 0x65]);
    assert_eq!(add(&complete), None);
    assert_eq!(add(&[0, 9, 0x65]), None);
    let annexb = with_parameter_sets(
      AVCodecID::Hevc,
      &[0, 0, 1, 0x26, 1],
      NalFraming::AnnexB,
      sets,
    );
    assert_eq!(
      annexb.unwrap(),
      nal::to_annexb(&[sets[0], sets[1], &[0x26, 1]])
    );
  }

  #[test]
  fn key_frames_of_the_other_codecs() {
    let key = |codec, data: &[u8]| is_key_frame(codec, data, NalFraming::AnnexB);
    // IDR_W_RADL, CRA and TRAIL_R after parameter sets
    for (nal, expected) in [(19 << 1, true), (21 << 1, true), (1 << 1, false)] {
      let data = [0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, nal, 1, 0xff];
      assert_eq!(key(AVCodecID::Hevc, &data), Some(expected));
    }
    assert_eq!(key(AVCodecID::Hevc, &[0, 0, 1, 0x40, 1]), None);

    let vp8 = [0x10, 0, 0, 0x9d, 0x01, 0x2a, 64, 0, 64, 0];
    assert_eq!(key(AVCodecID::Vp8, &vp8), Some(true));
    assert_eq!(key(AVCodecID::Vp8, &vp8[..9]), Some(false));
    assert_eq!(key(AVCodecID::Vp8, &[0x10; 10]), Some(false));
    assert_eq!(key(AVCodecID::Vp8, &[0x11; 10]), Some(false));

    // frame_marker, profile, show_existing_frame, frame_type, show_frame
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_0010, 0]), Some(true));
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_0110, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0b1000_1000, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0b1011_0001, 0]), Some(true));
    assert_eq!(key(AVCodecID::Vp9, &[0b1011_0010, 0]), Some(false));
    assert_eq!(key(AVCodecID::Vp9, &[0]), Some(false));

    // temporal delimiter, sequence header, then a frame: KEY_FRAME, INTER_FRAME, shown again
    for (first, expected) in [(0x10, true), (0x30, false), (0x80, false)] {
      let data = [0x12, 0, 0x0a, 2, 0, 0, 0x32, 1, first];
      assert_eq!(key(AVCodecID::Av1, &data), Some(expected));
    }
    assert_eq!(key(AVCodecID::Av1, &[0x0a, 2, 0x18, 0]), Some(true));
    // Cut short, without a frame, and a VP8 key frame
    assert_eq!(key(AVCodecID::Av1, &[0x12, 0, 0x32, 9, 0x10]), Some(false));
    assert_eq!(key(AVCodecID::Av1, &[0x12, 0, 0x0a, 2, 0, 0]), Some(false));
    assert_eq!(key(AVCodecID::Av1, &vp8), Some(false));
  }

  #[test]
  fn only_vp9_chunks_display_another_number_of_frames() {
    let hidden = [0b1000_0000, 0];
    assert_eq!(display_event_count(AVCodecID::Vp9, &hidden), 0);
    assert_eq!(display_event_count(AVCodecID::Vp8, &hidden), 1);
  }
}
