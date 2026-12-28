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
pub fn h264_in_band_sps(nals: &[&[u8]]) -> Option<H264Sps> {
  let of_type = |kind: u8| nals.iter().filter(move |nal| h264::nal_type(nal) == kind);
  of_type(h264::NAL_PPS).next()?;
  H264Sps::of_all(of_type(h264::NAL_SPS).copied())
}

/// The types of NAL units, one bit for each.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NalTypes(u64);

impl NalTypes {
  pub fn of(codec: AVCodecID, nals: &[&[u8]]) -> Self {
    let bit = |nal: &&[u8]| match codec {
      AVCodecID::Hevc => 1 << hevc::nal_type(nal),
      _ => 1 << h264::nal_type(nal),
    };
    Self(nals.iter().map(bit).fold(0, |types, bit| types | bit))
  }

  pub fn and(self, other: Self) -> Self {
    Self(self.0 | other.0)
  }

  /// Whether they have all parameter sets that a decoder needs before the first picture.
  pub fn have_parameter_sets(self, codec: AVCodecID) -> bool {
    let needed: &[u8] = match codec {
      AVCodecID::H264 => &[h264::NAL_SPS, h264::NAL_PPS],
      AVCodecID::Hevc => &[hevc::NAL_VPS, hevc::NAL_SPS, hevc::NAL_PPS],
      _ => &[],
    };
    needed.iter().all(|kind| self.0 >> kind & 1 != 0)
  }
}

/// Whether the frame a `key` chunk holds really is one a decoder can start from. As in Chrome, a
/// chunk without a picture is not, nor is a VP8, VP9 or AV1 chunk whose headers make no sense.
pub fn is_key_frame(codec: AVCodecID, data: &[u8], framing: NalFraming) -> bool {
  match codec {
    AVCodecID::H264 => h264::is_key_frame(&nal::nals(data, framing)),
    AVCodecID::Hevc => hevc::is_key_frame(&nal::nals(data, framing)),
    AVCodecID::Vp8 => vpx::is_vp8_key_frame(data),
    AVCodecID::Vp9 => vpx::is_vp9_key_frame(data),
    AVCodecID::Av1 => av1::is_key_frame(data),
    _ => true,
  }
}

/// How the chunks of an H.264 or HEVC stream separate their NAL units, as the key chunk that decoding
/// starts at shows it. `decoder`: how the decoder expects them, from the description. Lengths without
/// a description have 4 bytes.
///
/// This holds for all chunks of a stream, and only the first can tell: a length of 256 to 511 looks
/// like a start code of 3 bytes, so a chunk of such a size may read as either. The first one has to
/// start a key picture, which it does in one of the two readings only.
pub fn stream_framing(codec: AVCodecID, key_chunk: &[u8], decoder: NalFraming) -> NalFraming {
  if !matches!(codec, AVCodecID::H264 | AVCodecID::Hevc) {
    return decoder;
  }
  let length_size = match decoder {
    NalFraming::AnnexB => 4,
    NalFraming::LengthPrefixed(size) => size,
  };
  let has_lengths = nal::length_prefixed_nals(key_chunk, length_size).is_some();
  let is_annexb = nal::has_start_code(key_chunk) && {
    let nals = nal::annexb_nals(key_chunk);
    let is_key_frame = match codec {
      AVCodecID::Hevc => hevc::is_key_frame(&nals),
      _ => h264::is_key_frame(&nals),
    };
    is_key_frame && (!has_lengths || first_slice_starts_picture(codec, &nals))
  };
  match (is_annexb, has_lengths) {
    (true, _) => NalFraming::AnnexB,
    (false, true) => NalFraming::LengthPrefixed(length_size),
    (false, false) => decoder,
  }
}

/// Not the case for a slice made of the last byte of a length and what follows it, which is the first
/// byte of a NAL unit.
fn first_slice_starts_picture(codec: AVCodecID, nals: &[&[u8]]) -> bool {
  let second_byte = |is_slice: fn(&[u8]) -> bool| {
    let slice = nals.iter().find(|nal| is_slice(nal))?;
    slice.get(1).copied()
  };
  if codec == AVCodecID::Hevc {
    // nuh_layer_id is 0 and nuh_temporal_id_plus1 is 1 where decoding can start. As the first byte of
    // a NAL unit this is forbidden: the lowest bit belongs to nuh_layer_id.
    second_byte(hevc::is_slice) == Some(1)
  } else {
    // first_mb_in_slice is 0, which has the code 1. In a NAL unit that bit is forbidden_zero_bit.
    second_byte(h264::is_slice).is_some_and(|byte| byte & 0x80 != 0)
  }
}

/// The coded size of the pictures that a key chunk starts, where its headers say it. `nals`: its NAL
/// units, or those of a description. Not for H.264, see [`h264_in_band_sps`].
pub fn picture_size(codec: AVCodecID, data: &[u8], nals: &[&[u8]]) -> Option<(u32, u32)> {
  match codec {
    AVCodecID::Vp8 => vpx::vp8_size(data),
    AVCodecID::Vp9 => vpx::vp9_size(data),
    AVCodecID::Av1 => av1::max_frame_sizes(data).next().flatten(),
    AVCodecID::Hevc => {
      let sets = nals.iter().filter(|nal| hevc::is_base_sps(nal));
      sets
        .filter_map(|nal| hevc::HevcSps::parse(nal))
        .map(|sps| sps.size)
        .next()
    }
    _ => None,
  }
}

/// Frames a chunk displays: none for a VP8, VP9 or AV1 frame that is only a reference, several for
/// some VP9 superframes, else one. An AV1 chunk has one temporal unit here.
pub fn display_event_count(codec: AVCodecID, data: &[u8]) -> u32 {
  match codec {
    AVCodecID::Vp8 => vpx::vp8_display_count(data),
    AVCodecID::Vp9 => vpx::vp9_display_count(data),
    AVCodecID::Av1 => av1::shows_frame(data).into(),
    _ => 1,
  }
}

/// Whether an H.264 or HEVC chunk is more than the access unit it has to be. `sps`: what is known
/// of an H.264 stream.
pub fn has_several_frames(codec: AVCodecID, sps: Option<H264Sps>, nals: &[&[u8]]) -> bool {
  match codec {
    AVCodecID::H264 => sps.is_some_and(|sps| h264::has_several_frames(nals, &sps)),
    AVCodecID::Hevc => hevc::has_several_frames(nals),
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

/// The NAL units in a description of H.264 or HEVC, which is a record or Annex B.
pub fn description_nals(codec: AVCodecID, description: &[u8]) -> Vec<&[u8]> {
  let record = match codec {
    AVCodecID::H264 => {
      h264::Avcc::parse(description).map(|record| [record.sps, record.pps].concat())
    }
    AVCodecID::Hevc => hevc::Hvcc::parse(description).map(|record| {
      let arrays = record.arrays.into_iter();
      arrays.flat_map(|(_, nals)| nals).collect()
    }),
    _ => return Vec::new(),
  };
  let mut nals = record.unwrap_or_else(|| nal::annexb_nals(description));
  nals.retain(|nal| !nal.is_empty());
  nals
}

/// Pictures that can come before one that is shown earlier, as the parameter sets in extradata (a
/// record or Annex B) say. `None` when they do not.
pub fn reorder_depth(codec: AVCodecID, extradata: &[u8]) -> Option<u8> {
  let sets = description_nals(codec, extradata);
  let depths: Vec<Option<u8>> = match codec {
    AVCodecID::H264 => {
      let parsed = sets.iter().filter_map(|nal| H264Sps::parse(nal));
      parsed.map(|sps| sps.reorder_depth).collect()
    }
    AVCodecID::Hevc => {
      let sets = sets.iter().filter(|nal| hevc::is_base_sps(nal));
      let parsed = sets.filter_map(|nal| hevc::HevcSps::parse(nal));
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
    let (p, all_i) = (slice(5), slice(7));
    let recovery_point = [6, 6, 1, 0xc4, 0x80];
    // recovery_frame_cnt 18, from x264 with intra-refresh
    let gradual_refresh = [6, 6, 2, 0x09, 0xc4, 0x80];
    let user_data = [6, 5, 2, 6, 6, 0x80];
    let sets: [&[u8]; 2] = [&[0x67, 1], &[0x68, 1]];
    assert!(key(&[sets[0], sets[1], &[0x65, 0x88]]));
    assert!(!key(&[&p]));
    assert!(!key(&[&all_i, &all_i]));
    assert!(key(&[&recovery_point, &p]));
    assert!(!key(&[&p, &recovery_point]));
    assert!(!key(&[&gradual_refresh, &p]));
    assert!(!key(&[&gradual_refresh, &all_i]));
    assert!(!key(&[&user_data, &p]));
    // No picture
    assert!(!key(&sets));
    assert!(!key(&[&recovery_point]));
    assert!(!key(&[]));
    // Lengths that do not fit
    let framing = NalFraming::LengthPrefixed(2);
    assert!(!is_key_frame(AVCodecID::H264, &[0, 9, 0x65, 1], framing));
  }

  #[test]
  fn chunks_with_the_pictures_of_several_frames() {
    // POC type 0 with 4 bits for frame_num and the POC
    let sps = |frames_only: u32| {
      let bits = Bits::default().u(77, 8).u(0, 8).u(30, 8).ue(0).ue(0).ue(0);
      let bits = bits.ue(0).ue(1).u(0, 1).ue(19).ue(14).u(frames_only, 1);
      let bits = if frames_only == 0 { bits.u(0, 1) } else { bits };
      bits.u(0b100, 3).nal(&[0x67])
    };
    let slice = |kind: u8, first_mb, frame_num| {
      let bits = Bits::default().ue(first_mb).ue(0).ue(0).u(frame_num, 4);
      (kind, bits)
    };
    let poc = |(kind, bits): (u8, Bits), poc| {
      let bits = if kind == 0x65 { bits.ue(0) } else { bits };
      bits.u(poc, 4).u(0xff, 8).nal(&[kind])
    };
    let several = |sps: &[u8], slices: &[Vec<u8>]| {
      let nals: Vec<&[u8]> = slices.iter().map(Vec::as_slice).collect();
      has_several_frames(AVCodecID::H264, H264Sps::parse(sps), &nals)
    };
    let progressive = sps(1);
    let first = poc(slice(0x65, 0, 0), 0);
    let second = poc(slice(0x41, 0, 1), 2);
    assert!(!several(&progressive, std::slice::from_ref(&first)));
    assert!(several(&progressive, &[first.clone(), second.clone()]));
    // The other slices of a picture, and a redundant copy of the first
    let further = poc(slice(0x41, 7, 1), 2);
    let slices = [second.clone(), further.clone(), second.clone(), further];
    assert!(!several(&progressive, &slices));
    // Two pictures that nothing refers to: the same frame_num
    let not_referred = [poc(slice(1, 0, 3), 4), poc(slice(1, 0, 3), 6)];
    assert!(several(&progressive, &not_referred));
    // Nothing is known of the stream, or not enough of the slices
    let nals: [&[u8]; 2] = [&first, &second];
    assert!(!has_several_frames(AVCodecID::H264, None, &nals));
    assert!(!several(
      &progressive,
      &[vec![0x65, 0xe0], vec![0x41, 0xe0]]
    ));
    let mut unlike = H264Sps::parse(&progressive).unwrap();
    unlike.slice_header = None;
    assert!(!has_several_frames(AVCodecID::H264, Some(unlike), &nals));

    // The two fields of a frame, or two frames, and three fields
    let interlaced = sps(0);
    let field = |kind, frame_num, bottom, number| {
      let (kind, bits) = slice(kind, 0, frame_num);
      poc((kind, bits.u(1, 1).u(bottom, 1)), number)
    };
    let frame = |frame_num, number| {
      let (kind, bits) = slice(0x41, 0, frame_num);
      poc((kind, bits.u(0, 1)), number)
    };
    let (top, bottom) = (field(0x65, 0, 0, 0), field(0x41, 0, 1, 1));
    assert!(!several(&interlaced, &[top.clone(), bottom.clone()]));
    assert!(several(&interlaced, &[top, bottom, field(0x41, 1, 0, 2)]));
    assert!(!several(&interlaced, &[frame(1, 2)]));
    assert!(several(&interlaced, &[frame(1, 2), frame(2, 4)]));
  }

  #[test]
  fn parameter_sets_from_several_places_add_up() {
    let types = |codec, nals: &[&[u8]]| NalTypes::of(codec, nals);
    let (h264, hevc) = (AVCodecID::H264, AVCodecID::Hevc);
    let sps = types(h264, &[&[0x67, 1], &[0x65, 1]]);
    let pps = types(h264, &[&[0x68, 1]]);
    assert!(!sps.have_parameter_sets(h264));
    assert!(sps.and(pps).have_parameter_sets(h264));
    let sets: [&[u8]; 3] = [&[0x40, 1], &[0x42, 1], &[0x44, 1]];
    assert!(types(hevc, &sets).have_parameter_sets(hevc));
    assert!(!types(hevc, &sets[1..]).have_parameter_sets(hevc));
    assert!(NalTypes::default().have_parameter_sets(AVCodecID::Vp9));
  }

  #[test]
  fn the_first_key_chunk_shows_the_framing_of_a_stream() {
    const ANNEX_B: NalFraming = NalFraming::AnnexB;
    let lengths = NalFraming::LengthPrefixed;
    let (h264, hevc) = (AVCodecID::H264, AVCodecID::Hevc);
    let with_start_codes = |nals: &[Vec<u8>]| {
      let nals = nals.iter().flat_map(|nal| [&[0, 0, 1], &nal[..]].concat());
      nals.collect::<Vec<u8>>()
    };
    let with_lengths = |nals: &[Vec<u8>], size| {
      let nals: Vec<_> = nals.iter().map(Vec::as_slice).collect();
      nal::to_length_prefixed(&nals, size).unwrap()
    };
    let sized = |start: &[u8], size| {
      let mut nal = start.to_vec();
      nal.resize(size, 0xaa);
      nal
    };

    // (start of an IDR picture, start of what can come before it)
    let sei: &[u8] = &[0x06, 0x05, 0xff];
    let hevc_sets: [&[u8]; 3] = [&[0x40, 1, 0x0c], &[0x42, 1, 1], &[0x44, 1, 0xc1]];
    for (codec, picture, others) in [
      (
        h264,
        &[0x65, 0x88, 0x84][..],
        &[sei, &[0x67, 0x64], &[0x68, 0xee], &[9, 0x10]][..],
      ),
      (h264, &[0x25, 0xb8], &[]),
      (hevc, &[0x26, 1, 0xaf], &hevc_sets),
      (hevc, &[0x28, 1, 0xaf], &[&[0x4e, 1, 5], &[0x46, 1, 0x50]]),
      (hevc, &[0x2a, 1, 0xaf], &[]),
    ] {
      let small = sized(picture, 40);
      for size in [2, 4] {
        // Chunks that read as both: the length of the first NAL unit is a start code with the first
        // byte of any NAL unit, and the other way round.
        for start in others.iter().copied().chain([picture]) {
          for looks_like in others.iter().copied().chain([picture]) {
            let first = sized(start, 0x100 + usize::from(looks_like[0]));
            let mut chunk = with_lengths(&[first, small.clone()], size);
            if size == 2 {
              // Without this the zeros of a start code are not complete.
              chunk.splice(0..0, [0, 0]);
            }
            assert!(nal::has_start_code(&chunk));
            for (decoder, expected) in [(ANNEX_B, lengths(4)), (lengths(size), lengths(size))] {
              if size == 4 || decoder != ANNEX_B {
                assert_eq!(stream_framing(codec, &chunk, decoder), expected);
              }
            }
          }
          let mut chunk = with_start_codes(&[start.to_vec(), small.clone()]);
          let length = 0x100 + usize::from(start[0]) + 4;
          let filler = length - chunk.len();
          chunk.extend(with_start_codes(&[sized(&[0x4c, 1], filler - 3)]));
          assert!(nal::length_prefixed_nals(&chunk, size).is_some());
          for decoder in [ANNEX_B, lengths(size)] {
            assert_eq!(stream_framing(codec, &chunk, decoder), ANNEX_B);
          }
        }
      }
      // Nothing to mistake
      let nals = [small.clone(), small.clone()];
      for decoder in [ANNEX_B, lengths(4)] {
        let framing = |chunk: &[u8]| stream_framing(codec, chunk, decoder);
        assert_eq!(framing(&with_start_codes(&nals)), ANNEX_B);
        assert_eq!(framing(&with_lengths(&nals, 4)), lengths(4));
        assert_eq!(framing(&with_lengths(&nals, 4)[..50]), decoder);
        assert_eq!(framing(&[]), decoder);
        // The slices of a picture may come in any order in Baseline.
        assert_eq!(
          stream_framing(h264, &[0, 0, 1, 0x65, 0x40, 0xff], decoder),
          ANNEX_B
        );
      }
    }
    assert_eq!(
      stream_framing(AVCodecID::Vp8, &[0, 0, 0, 1, 7], ANNEX_B),
      ANNEX_B
    );
  }

  #[test]
  fn key_frames_of_the_other_codecs() {
    let key = |codec, data: &[u8]| is_key_frame(codec, data, NalFraming::AnnexB);
    // IDR_W_RADL, CRA and TRAIL_R after parameter sets
    for (nal, expected) in [(19 << 1, true), (21 << 1, true), (1 << 1, false)] {
      let data = [0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, nal, 1, 0xff];
      assert_eq!(key(AVCodecID::Hevc, &data), expected);
    }
    assert!(!key(AVCodecID::Hevc, &[0, 0, 1, 0x40, 1]));

    let vp8 = [0x10, 0, 0, 0x9d, 0x01, 0x2a, 64, 0, 64, 0];
    assert!(key(AVCodecID::Vp8, &vp8));
    assert!(!key(AVCodecID::Vp8, &vp8[..9]));
    assert!(!key(AVCodecID::Vp8, &[0x10; 10]));
    assert!(!key(AVCodecID::Vp8, &[0x11; 10]));

    // frame_marker, profile, show_existing_frame, frame_type, show_frame
    assert!(key(AVCodecID::Vp9, &[0b1000_0010, 0]));
    assert!(!key(AVCodecID::Vp9, &[0b1000_0110, 0]));
    assert!(!key(AVCodecID::Vp9, &[0b1000_1000, 0]));
    assert!(key(AVCodecID::Vp9, &[0b1011_0001, 0]));
    assert!(!key(AVCodecID::Vp9, &[0b1011_0010, 0]));
    assert!(!key(AVCodecID::Vp9, &[0]));

    // temporal delimiter, sequence header, then a frame: KEY_FRAME, INTER_FRAME, shown again
    for (first, expected) in [(0x10, true), (0x30, false), (0x80, false)] {
      let data = [0x12, 0, 0x0a, 2, 0, 0, 0x32, 1, first];
      assert_eq!(key(AVCodecID::Av1, &data), expected);
    }
    assert!(key(AVCodecID::Av1, &[0x0a, 2, 0x18, 0]));
    // Cut short, without a frame, and a VP8 key frame
    assert!(!key(AVCodecID::Av1, &[0x12, 0, 0x32, 9, 0x10]));
    assert!(!key(AVCodecID::Av1, &[0x12, 0, 0x0a, 2, 0, 0]));
    assert!(!key(AVCodecID::Av1, &vp8));
  }

  #[test]
  fn some_chunks_display_another_number_of_frames() {
    let hidden = [0b1000_0000, 0];
    assert_eq!(display_event_count(AVCodecID::Vp9, &hidden), 0);
    assert_eq!(display_event_count(AVCodecID::Vp8, &hidden), 0);
    assert_eq!(display_event_count(AVCodecID::Av1, &[0x12, 0]), 0);
    assert_eq!(display_event_count(AVCodecID::Av1, &[0x32, 1, 0x10]), 1);
    assert_eq!(display_event_count(AVCodecID::H264, &hidden), 1);
  }
}
