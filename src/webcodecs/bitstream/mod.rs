//! What the encoder, the decoder, the muxers and the demuxers read and write of a coded video
//! stream themselves: codec strings, descriptions (avcC, hvcC, av1C), parameter sets and the
//! framing of NAL units. FFmpeg does the rest.
//!
//! Everything here works on untrusted bytes: a parse that fails returns `None`.

pub mod av1;
pub mod bits;
pub mod change;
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

/// Frames a chunk displays: none for a VP8 or VP9 frame that is only a reference, several for some
/// VP9 superframes, else one.
pub fn display_event_count(codec: AVCodecID, data: &[u8]) -> u32 {
  match codec {
    AVCodecID::Vp8 => vpx::vp8_display_count(data),
    AVCodecID::Vp9 => vpx::vp9_display_count(data),
    _ => 1,
  }
}

/// Whether a decoder may give no frame of its own for a chunk, although nothing is wrong: the second
/// field of an H.264 frame, or an HEVC picture that refers to some before the key frame.
pub fn may_have_no_frame(
  codec: AVCodecID,
  sps: Option<H264Sps>,
  data: &[u8],
  framing: NalFraming,
) -> bool {
  match codec {
    AVCodecID::H264 => sps.is_none_or(|sps| !sps.frames_only),
    AVCodecID::Hevc => nal::nals(data, framing)
      .iter()
      .any(|nal| hevc::is_rasl(nal)),
    _ => false,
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

/// Pictures that can come before one that is shown earlier, as the parameter sets in extradata (a
/// record or Annex B) say. `None` when they do not.
pub fn reorder_depth(codec: AVCodecID, extradata: &[u8]) -> Option<u8> {
  let depths: Vec<Option<u8>> = match codec {
    AVCodecID::H264 => {
      let sets = match h264::Avcc::parse(extradata) {
        Some(record) => record.sps,
        None => nal::annexb_nals(extradata),
      };
      let parsed = sets.iter().filter_map(|nal| H264Sps::parse(nal));
      parsed.map(|sps| sps.reorder_depth).collect()
    }
    AVCodecID::Hevc => {
      let sets: Vec<&[u8]> = match hevc::Hvcc::parse(extradata) {
        Some(record) => record.parameter_sets().collect(),
        None => nal::annexb_nals(extradata),
      };
      let of_base = |nal: &&&[u8]| hevc::nal_type(nal) == hevc::NAL_SPS && hevc::layer(nal) == 0;
      let parsed = sets
        .iter()
        .filter(of_base)
        .filter_map(|nal| hevc::HevcSps::parse(nal));
      parsed.map(|sps| sps.reorder_depth).collect()
    }
    _ => Vec::new(),
  };
  // One that does not say leaves it open for the stream.
  depths
    .into_iter()
    .collect::<Option<Vec<_>>>()?
    .into_iter()
    .max()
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
    // recovery_frame_cnt 18, from x264 with intra-refresh
    let gradual_refresh = [6, 6, 2, 0x09, 0xc4, 0x80];
    let user_data = [6, 5, 2, 6, 6, 0x80];
    assert_eq!(key(&[&[0x67, 1], &[0x68, 1], &[0x65, 0x88]]), Some(true));
    assert_eq!(key(&[&p]), Some(false));
    assert_eq!(key(&[&i]), Some(true));
    assert_eq!(key(&[&all_i, &all_i]), Some(true));
    assert_eq!(key(&[&i, &p]), Some(false));
    assert_eq!(key(&[&recovery_point, &p]), Some(true));
    assert_eq!(key(&[&gradual_refresh, &p]), Some(false));
    assert_eq!(key(&[&gradual_refresh, &i]), Some(true));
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
  fn only_vpx_chunks_display_another_number_of_frames() {
    let hidden = [0b1000_0000, 0];
    assert_eq!(display_event_count(AVCodecID::Vp9, &hidden), 0);
    assert_eq!(display_event_count(AVCodecID::Vp8, &hidden), 0);
    assert_eq!(display_event_count(AVCodecID::Av1, &hidden), 1);
  }

  #[test]
  fn some_chunks_may_have_no_frame() {
    let sps = |frames_only: u32| {
      let bits = Bits::default().u(77, 8).u(0, 8).u(30, 8).ue(0).ue(0).ue(0);
      let bits = bits.ue(0).ue(1).u(0, 1).ue(19).ue(14).u(frames_only, 1);
      let bits = if frames_only == 0 { bits.u(0, 1) } else { bits };
      H264Sps::parse(&bits.u(0b100, 3).nal(&[0x67]))
    };
    let optional = |codec, sps, data| may_have_no_frame(codec, sps, data, NalFraming::AnnexB);
    assert!(!optional(AVCodecID::H264, sps(1), &[0, 0, 1, 0x41, 9]));
    assert!(optional(AVCodecID::H264, sps(0), &[0, 0, 1, 0x41, 9]));
    assert!(optional(AVCodecID::H264, None, &[0, 0, 1, 0x41, 9]));
    assert!(optional(AVCodecID::Hevc, None, &[0, 0, 1, 8 << 1, 1, 9]));
    assert!(!optional(AVCodecID::Hevc, None, &[0, 0, 1, 1 << 1, 1, 9]));
    assert!(!optional(AVCodecID::Av1, None, &[0x12, 0]));
  }
}
