//! The HEVC sample entry of an MP4 track: 'hvc1' or 'hev1'.
//!
//! 'hvc1' says that every parameter set is in the hvcC record and none in the
//! samples, and some players (Safari, QuickTime) play nothing else. 'hev1'
//! allows them in the samples too.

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

/// Parse an hvcC (HVCDecoderConfigurationRecord). When the record is
/// well-formed and carries at least one VPS, SPS, and PPS NAL, return the
/// length-prefix size (1-4 bytes) together with the parameter-set payloads.
/// Returns None for malformed or incomplete records.
///
/// Layout per ISO/IEC 14496-15: byte 0 is configurationVersion (must be 1) in
/// a 23-byte fixed header, byte 21 low 2 bits are lengthSizeMinusOne (only
/// 0, 1, 3 are defined — 2 is reserved and rejected), byte 22
/// is numOfArrays, then per array: 1 header byte (low 6 bits are the NAL unit
/// type), u16-be numNalus, and per NAL a u16-be length followed by the NAL
/// data. Every payload must hold at least the 2-byte NAL header, with
/// forbidden_zero_bit clear and nuh_temporal_id_plus1 nonzero, and its
/// header type must match the array's declared type. Multi-layer records
/// (nuh_layer_id != 0 in any parameter set, e.g. HEVC alpha) are rejected:
/// movenc drops nonzero-layer arrays when writing hvcC, so 'hvc1' would lose
/// the additional layers and 'hev1' must be used instead. Records exceeding
/// movenc's parameter-set count limits (16 VPS, 16 SPS, 64 PPS) are likewise
/// rejected: FFmpeg's hvcc_write fails on them and mov_write_hvcc_tag ignores
/// that error, producing an empty hvcC box.
fn parse_hvcc_parameter_sets_complete(extradata: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
  const NAL_TYPE_VPS: u8 = 32;
  const NAL_TYPE_SPS: u8 = 33;
  const NAL_TYPE_PPS: u8 = 34;
  // FFmpeg's HEVC_MAX_VPS_COUNT / HEVC_MAX_SPS_COUNT / HEVC_MAX_PPS_COUNT
  const MAX_VPS_COUNT: usize = 16;
  const MAX_SPS_COUNT: usize = 16;
  const MAX_PPS_COUNT: usize = 64;

  if extradata.len() < 23 || extradata[0] != 1 {
    return None;
  }
  // lengthSizeMinusOne is unsigned int(2): only 0/1/3 (1/2/4-byte prefixes)
  // are defined; the reserved value 2 would misparse ordinary samples as
  // 3-byte-prefixed NALs under 'hvc1'
  let len_size_minus_one = extradata[21] & 0x03;
  if len_size_minus_one == 2 {
    return None;
  }
  let len_size = usize::from(len_size_minus_one) + 1;
  let num_arrays = usize::from(extradata[22]);

  let mut offset = 23;
  let mut parameter_sets = Vec::new();
  let (mut has_vps, mut has_sps, mut has_pps) = (false, false, false);
  let (mut vps_count, mut sps_count, mut pps_count) = (0usize, 0usize, 0usize);
  for _ in 0..num_arrays {
    let header = *extradata.get(offset)?;
    let array_type = header & 0x3f;
    let num_nalus = usize::from(u16::from_be_bytes([
      *extradata.get(offset + 1)?,
      *extradata.get(offset + 2)?,
    ]));
    offset += 3;
    for _ in 0..num_nalus {
      let nal_len = usize::from(u16::from_be_bytes([
        *extradata.get(offset)?,
        *extradata.get(offset + 1)?,
      ]));
      offset += 2;
      if nal_len < 2 || extradata.len() - offset < nal_len {
        return None;
      }
      let payload = &extradata[offset..offset + nal_len];
      // The NAL header must itself be valid — forbidden_zero_bit clear and
      // nuh_temporal_id_plus1 nonzero. A malformed header still type-matches
      // (the forbidden bit is masked off below) but poisons the cached
      // parameter sets: valid in-band copies then differ and get rejected
      // instead of being preserved under the 'hev1' fallback
      if payload[0] & 0x80 != 0 || payload[1] & 0x07 == 0 {
        return None;
      }
      // The NAL header type must match the array's declared type
      if (payload[0] >> 1) & 0x3f != array_type {
        return None;
      }
      // Reject multi-layer records ('hev1'): movenc drops nonzero-layer
      // arrays when writing hvcC, which would lose e.g. the alpha layer
      let nuh_layer_id = (u32::from(payload[0] & 0x01) << 5) | u32::from(payload[1] >> 3);
      if (NAL_TYPE_VPS..=NAL_TYPE_PPS).contains(&array_type) && nuh_layer_id != 0 {
        return None;
      }
      match array_type {
        NAL_TYPE_VPS => {
          has_vps = true;
          vps_count += 1;
        }
        NAL_TYPE_SPS => {
          has_sps = true;
          sps_count += 1;
        }
        NAL_TYPE_PPS => {
          has_pps = true;
          pps_count += 1;
        }
        _ => {}
      }
      if (NAL_TYPE_VPS..=NAL_TYPE_PPS).contains(&array_type) {
        parameter_sets.push(payload.to_vec());
      }
      offset += nal_len;
    }
  }

  // movenc's hvcc_write rejects records over these limits and the caller
  // ignores the error, yielding an empty hvcC box
  if vps_count > MAX_VPS_COUNT || sps_count > MAX_SPS_COUNT || pps_count > MAX_PPS_COUNT {
    return None;
  }

  if offset == extradata.len() && has_vps && has_sps && has_pps {
    Some((len_size, parameter_sets))
  } else {
    None
  }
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
  const NAL_TYPE_VPS: u8 = 32;
  const NAL_TYPE_PPS: u8 = 34;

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
    let nal_type = (nal[0] >> 1) & 0x3f;
    let is_ps = (NAL_TYPE_VPS..=NAL_TYPE_PPS).contains(&nal_type);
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
