//! The HEVC sample entry of an MP4 track: 'hvc1' or 'hev1'.
//!
//! 'hvc1' says that every parameter set is in the hvcC record and none in the
//! samples, and some players (Safari, QuickTime) play nothing else. 'hev1'
//! allows them in the samples too.

use crate::webcodecs::bitstream::hevc::{self, Hvcc};

/// Which sample entry to write for an HEVC track
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HevcSampleEntry {
  /// 'hvc1' when the hvcC record is well-formed, single-layer and complete
  #[default]
  Auto,
  /// Always 'hev1', so streams that update parameter sets in the samples stay valid
  Hev1,
  /// Always 'hvc1'; needs a record that qualifies
  Hvc1,
}

/// What 'hvc1' needs to know of the track's hvcC record
#[derive(Debug, Clone)]
pub struct Hvc1Context {
  /// NAL length-prefix size from the hvcC record (1, 2 or 4 bytes)
  nal_len_size: usize,
  /// VPS/SPS/PPS payloads from the hvcC
  parameter_sets: Vec<Vec<u8>>,
}

impl Hvc1Context {
  /// Decide between the two for a track whose description is `hvcc`. `None` is 'hev1'.
  ///
  /// The completeness bits of the record are not looked at: x265 and FFmpeg
  /// write array_completeness=0 while they never send in-band sets, so the bit
  /// does not predict them, and movenc ignores it when it declares the arrays
  /// complete.
  pub fn select(entry: HevcSampleEntry, hvcc: &[u8]) -> Result<Option<Self>, &'static str> {
    if entry == HevcSampleEntry::Hev1 {
      return Ok(None);
    }
    let context =
      parse_hvcc_parameter_sets_complete(hvcc).map(|(nal_len_size, parameter_sets)| Self {
        nal_len_size,
        parameter_sets,
      });
    if context.is_none() && entry == HevcSampleEntry::Hvc1 {
      return Err(
        "hvc1 sample entry requested but the description is not a well-formed, complete, single-layer hvcC",
      );
    }
    Ok(context)
  }

  /// See `strip_hevc_parameter_sets`.
  pub fn strip(&self, sample: &[u8]) -> Result<Option<Vec<u8>>, String> {
    strip_hevc_parameter_sets(sample, self.nal_len_size, &self.parameter_sets)
  }
}

/// The length-prefix size and the parameter sets of a record that a 'hvc1'
/// entry can be written for. `None` when it is malformed, when it does not have
/// at least one VPS, SPS and PPS, or when FFmpeg would not write all of it:
/// movenc drops the arrays of other layers (nuh_layer_id != 0, HEVC alpha), and
/// writes an empty hvcC box for more than 16 VPS, 16 SPS or 64 PPS.
fn parse_hvcc_parameter_sets_complete(extradata: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
  // FFmpeg's HEVC_MAX_VPS_COUNT, HEVC_MAX_SPS_COUNT and HEVC_MAX_PPS_COUNT
  const MAX_COUNTS: [(u8, usize); 3] = [
    (hevc::NAL_VPS, 16),
    (hevc::NAL_SPS, 16),
    (hevc::NAL_PPS, 64),
  ];
  // Version 0 is from before the standard, and so are the promises of such a file
  let record = Hvcc::parse(extradata).filter(|_| extradata[0] == 1)?;
  // A malformed NAL header poisons the sets: valid in-band copies then differ
  // and get rejected instead of being preserved under 'hev1'
  let is_valid = |array_type: u8, nal: &[u8]| match nal {
    [first, second, ..] => {
      let has_valid_header = first & 0x80 == 0 && second & 0x07 != 0;
      has_valid_header
        && hevc::nal_type(nal) == array_type
        && (!hevc::is_parameter_set(nal) || hevc::layer(nal) == 0)
    }
    _ => false,
  };
  let all_valid = record
    .arrays
    .iter()
    .all(|(array_type, nals)| nals.iter().all(|nal| is_valid(*array_type, nal)));
  if !all_valid || !record.trailing.is_empty() {
    return None;
  }
  let sets: Vec<Vec<u8>> = record.parameter_sets().map(<[u8]>::to_vec).collect();
  let counts_fit = MAX_COUNTS.iter().all(|&(wanted, max)| {
    let count = sets
      .iter()
      .filter(|nal| hevc::nal_type(nal) == wanted)
      .count();
    (1..=max).contains(&count)
  });
  counts_fit.then_some((usize::from(record.length_size), sets))
}

/// Strip VPS/SPS/PPS NAL units from a length-prefixed HEVC sample when they
/// are byte-identical to a parameter set in the hvcC sample description.
///
/// Mirrors `ff_hevc_annexb2mp4` with filter_ps=1 (FFmpeg hevc.c): drops
/// exactly NAL types 32/33/34, keeps everything else (including AUD).
/// Returns Ok(None) — pass the original data through unchanged — when the
/// sample carries no parameter sets. Errors when the buffer does not parse
/// cleanly as length-prefixed NALs, or when a parameter set differs from
/// every hvcC entry: that is an in-band parameter update, which 'hvc1' cannot
/// represent, and dropping it would silently corrupt the stream.
fn strip_hevc_parameter_sets(
  data: &[u8],
  len_size: usize,
  known: &[Vec<u8>],
) -> std::result::Result<Option<Vec<u8>>, String> {
  let mut offset = 0;
  let mut out: Option<Vec<u8>> = None;
  while offset < data.len() {
    if data.len() - offset < len_size {
      return Err("malformed HEVC sample: truncated NAL length prefix".to_string());
    }
    let mut nal_len: usize = 0;
    for &b in &data[offset..offset + len_size] {
      nal_len = (nal_len << 8) | usize::from(b);
    }
    let nal_start = offset + len_size;
    // HEVC NAL units carry a two-byte header; shorter payloads are malformed.
    // A four-byte Annex-B start code reads as a length of 1, so call it out
    // explicitly — such samples need an Annex-B description (movenc converts
    // them only when the track extradata is start-code formatted), not hvc1.
    if nal_len < 2 {
      let annexb_start_code = data.len() - offset >= 4 && data[offset..offset + 4] == [0, 0, 0, 1];
      return Err(if annexb_start_code {
        "sample looks like Annex-B (start code) but the track description is an hvcC; \
         mux Annex-B samples with an Annex-B description or convert them to length-prefixed NALs"
          .to_string()
      } else {
        "malformed HEVC sample: NAL shorter than the 2-byte header".to_string()
      });
    }
    if data.len() - nal_start < nal_len {
      return Err("malformed HEVC sample: NAL overruns end of sample".to_string());
    }
    let nal = &data[nal_start..nal_start + nal_len];
    let is_ps = hevc::is_parameter_set(nal);
    if is_ps && !known.iter().any(|k| k.as_slice() == nal) {
      return Err(
        "HEVC sample carries an in-band parameter set update absent from the hvcC \
         description, which the 'hvc1' sample entry cannot represent"
          .to_string(),
      );
    }
    match out.as_mut() {
      // Already stripping: keep non-parameter-set NALs (prefix + data)
      Some(buf) if !is_ps => buf.extend_from_slice(&data[offset..nal_start + nal_len]),
      // First parameter-set NAL: start the output with everything before it
      None if is_ps => out = Some(data[..offset].to_vec()),
      _ => {}
    }
    offset = nal_start + nal_len;
  }
  Ok(out)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Minimal hvcC builder: 23-byte header + arrays of (type, payloads).
  /// NAL payloads use valid 2-byte headers: [type << 1, 0x01].
  fn build_hvcc(configuration_version: u8, arrays: &[(u8, Vec<Vec<u8>>)]) -> Vec<u8> {
    let mut out = vec![0u8; 23];
    out[0] = configuration_version;
    out[1] = 1; // Main profile
    out[21] = 0xff; // lengthSizeMinusOne = 3 -> 4-byte prefixes
    out[22] = arrays.len() as u8;
    for (nal_type, nals) in arrays {
      out.push(0x80 | nal_type); // array_completeness | NAL_unit_type
      out.extend_from_slice(&(nals.len() as u16).to_be_bytes());
      for nal in nals {
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
      }
    }
    out
  }

  fn vps() -> Vec<u8> {
    vec![0x40, 0x01, 0xaa]
  }
  fn sps() -> Vec<u8> {
    vec![0x42, 0x01, 0xbb]
  }
  fn pps() -> Vec<u8> {
    vec![0x44, 0x01, 0xcc]
  }

  #[test]
  fn hvcc_complete_record_parses() {
    let hvcc = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    let (len_size, sets) = parse_hvcc_parameter_sets_complete(&hvcc).expect("valid hvcC");
    assert_eq!(len_size, 4);
    assert_eq!(sets, vec![vps(), sps(), pps()]);
  }

  #[test]
  fn hvcc_incomplete_or_malformed_records_rejected() {
    // configurationVersion must be 1
    let v0 = build_hvcc(
      0,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&v0).is_none());

    // Missing PPS
    let no_pps = build_hvcc(1, &[(32, vec![vps()]), (33, vec![sps()])]);
    assert!(parse_hvcc_parameter_sets_complete(&no_pps).is_none());

    // Payload shorter than the 2-byte NAL header
    let short = build_hvcc(
      1,
      &[(32, vec![vec![0x40]]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&short).is_none());

    // Payload NAL header type disagrees with the array's declared type
    let mismatched = build_hvcc(
      1,
      &[(32, vec![pps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&mismatched).is_none());

    // Trailing garbage after the arrays
    let mut trailing = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    trailing.push(0);
    assert!(parse_hvcc_parameter_sets_complete(&trailing).is_none());

    // Truncated record
    let truncated = &build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    )[..26];
    assert!(parse_hvcc_parameter_sets_complete(truncated).is_none());

    // lengthSizeMinusOne == 2 is reserved: hvcC defines only 1/2/4-byte
    // prefixes, so the record is malformed and must keep 'hev1'
    let mut reserved_len_size = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    reserved_len_size[21] = 0xfc | 2;
    assert!(parse_hvcc_parameter_sets_complete(&reserved_len_size).is_none());

    // forbidden_zero_bit set: the type bits still match (the forbidden bit
    // is masked off the type field) but the NAL header is invalid
    let fzb_set = build_hvcc(
      1,
      &[
        (32, vec![vec![0x40 | 0x80, 0x01, 0xaa]]),
        (33, vec![sps()]),
        (34, vec![pps()]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&fzb_set).is_none());

    // nuh_temporal_id_plus1 == 0 (payload[1] low 3 bits): type and layer
    // checks pass, but the NAL header is invalid
    let tid_zero = build_hvcc(
      1,
      &[
        (32, vec![vps()]),
        (33, vec![vec![0x42, 0x00, 0xbb]]),
        (34, vec![pps()]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&tid_zero).is_none());
  }

  #[test]
  fn hvcc_multi_layer_records_rejected() {
    // nuh_layer_id = 1: payload[0] low bit set, payload[1] high 5 bits zero
    let layer1_sps = vec![0x42 | 0x01, 0x01, 0xbb];
    let multi = build_hvcc(
      1,
      &[
        (32, vec![vps()]),
        (33, vec![sps(), layer1_sps]),
        (34, vec![pps()]),
      ],
    );
    assert!(
      parse_hvcc_parameter_sets_complete(&multi).is_none(),
      "multi-layer hvcC must keep hev1: movenc would drop the nonzero-layer arrays"
    );
  }

  #[test]
  fn sample_entry_override() {
    let hvcc = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps()])],
    );
    let incomplete = build_hvcc(1, &[(32, vec![vps()]), (33, vec![sps()])]);
    let select = |entry, hvcc: &[u8]| Hvc1Context::select(entry, hvcc).map(|hvc1| hvc1.is_some());

    assert_eq!(select(HevcSampleEntry::Auto, &hvcc), Ok(true));
    assert_eq!(select(HevcSampleEntry::Hvc1, &hvcc), Ok(true));
    assert_eq!(select(HevcSampleEntry::Hev1, &hvcc), Ok(false));

    assert_eq!(select(HevcSampleEntry::Auto, &incomplete), Ok(false));
    assert_eq!(select(HevcSampleEntry::Hev1, &incomplete), Ok(false));
    // Forced 'hvc1' is an error, not a fallback
    assert!(select(HevcSampleEntry::Hvc1, &incomplete).is_err());
  }

  #[test]
  fn hvcc_over_count_records_rejected() {
    // movenc's hvcc_write caps arrays at 16 VPS / 16 SPS / 64 PPS and writes
    // an empty hvcC box beyond that, so the gate must keep hev1
    let ok = build_hvcc(
      1,
      &[
        (32, vec![vps(); 16]),
        (33, vec![sps(); 16]),
        (34, vec![pps(); 64]),
      ],
    );
    assert!(parse_hvcc_parameter_sets_complete(&ok).is_some());

    let too_many_vps = build_hvcc(
      1,
      &[(32, vec![vps(); 17]), (33, vec![sps()]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_vps).is_none());

    let too_many_sps = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps(); 17]), (34, vec![pps()])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_sps).is_none());

    let too_many_pps = build_hvcc(
      1,
      &[(32, vec![vps()]), (33, vec![sps()]), (34, vec![pps(); 65])],
    );
    assert!(parse_hvcc_parameter_sets_complete(&too_many_pps).is_none());
  }

  fn lp(nal: &[u8]) -> Vec<u8> {
    let mut out = (nal.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(nal);
    out
  }

  // Valid 2-byte NAL headers: [type << 1, 0x01]
  const VPS: &[u8] = &[0x40, 0x01, 0xaa];
  const SPS: &[u8] = &[0x42, 0x01, 0xbb];
  const PPS: &[u8] = &[0x44, 0x01, 0xcc];
  const IDR: &[u8] = &[0x28, 0x01, 0xdd]; // type 20
  const AUD: &[u8] = &[0x46, 0x01, 0x50]; // type 35

  fn known_sets() -> Vec<Vec<u8>> {
    vec![VPS.to_vec(), SPS.to_vec(), PPS.to_vec()]
  }

  fn concat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
  }

  #[test]
  fn strips_parameter_sets_matching_hvcc() {
    let sample = concat(&[&lp(VPS), &lp(SPS), &lp(PPS), &lp(IDR)]);
    let stripped = strip_hevc_parameter_sets(&sample, 4, &known_sets())
      .unwrap()
      .expect("parameter sets should be stripped");
    assert_eq!(stripped, lp(IDR));
  }

  #[test]
  fn strip_keeps_aud_and_non_ps_nals() {
    let sample = concat(&[&lp(AUD), &lp(SPS), &lp(IDR)]);
    let stripped = strip_hevc_parameter_sets(&sample, 4, &known_sets())
      .unwrap()
      .expect("SPS should be stripped");
    assert_eq!(stripped, concat(&[&lp(AUD), &lp(IDR)]));
  }

  #[test]
  fn strip_passes_through_samples_without_parameter_sets() {
    let sample = concat(&[&lp(IDR), &lp(AUD)]);
    assert_eq!(
      strip_hevc_parameter_sets(&sample, 4, &known_sets()).unwrap(),
      None
    );
    assert_eq!(
      strip_hevc_parameter_sets(&[], 4, &known_sets()).unwrap(),
      None
    );
  }

  #[test]
  fn strip_rejects_parameter_set_updates_absent_from_hvcc() {
    let updated_sps: &[u8] = &[0x42, 0x01, 0x99]; // same type, different payload
    let sample = concat(&[&lp(VPS), &lp(updated_sps), &lp(IDR)]);
    let err = strip_hevc_parameter_sets(&sample, 4, &known_sets()).unwrap_err();
    assert!(err.contains("parameter set update"), "{err}");
  }

  #[test]
  fn strip_rejects_malformed_samples() {
    // Trailing byte
    let mut trailing = lp(IDR);
    trailing.push(0xaa);
    assert!(strip_hevc_parameter_sets(&trailing, 4, &known_sets()).is_err());

    // Zero-length NAL
    let mut zero = 0u32.to_be_bytes().to_vec();
    zero.extend_from_slice(&lp(IDR));
    assert!(strip_hevc_parameter_sets(&zero, 4, &known_sets()).is_err());

    // One-byte NAL: shorter than the mandatory two-byte NAL header
    let mut one = 1u32.to_be_bytes().to_vec();
    one.push(0x28);
    assert!(strip_hevc_parameter_sets(&one, 4, &known_sets()).is_err());

    // NAL overruns end of sample
    let mut overrun = 0u32.to_be_bytes().to_vec();
    overrun[3] = 10;
    overrun.extend_from_slice(IDR);
    assert!(strip_hevc_parameter_sets(&overrun, 4, &known_sets()).is_err());
  }

  #[test]
  fn strip_supports_short_length_prefixes() {
    // 1-byte prefix
    let mut sample = vec![SPS.len() as u8];
    sample.extend_from_slice(SPS);
    sample.push(IDR.len() as u8);
    sample.extend_from_slice(IDR);
    let stripped = strip_hevc_parameter_sets(&sample, 1, &known_sets())
      .unwrap()
      .expect("SPS should be stripped");
    let mut expected = vec![IDR.len() as u8];
    expected.extend_from_slice(IDR);
    assert_eq!(stripped, expected);

    // 2-byte prefix
    let mut sample = (SPS.len() as u16).to_be_bytes().to_vec();
    sample.extend_from_slice(SPS);
    sample.extend_from_slice(&(IDR.len() as u16).to_be_bytes());
    sample.extend_from_slice(IDR);
    let stripped = strip_hevc_parameter_sets(&sample, 2, &known_sets())
      .unwrap()
      .expect("SPS should be stripped");
    let mut expected = (IDR.len() as u16).to_be_bytes().to_vec();
    expected.extend_from_slice(IDR);
    assert_eq!(stripped, expected);
  }
}
