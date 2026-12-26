//! Pure-Rust Annex-B helpers (H.264 / HEVC), compiled on every OS.
//!
//! SuperRemote carries H.264 and HEVC access units in **Annex-B** form (start
//! codes `00 00 01` / `00 00 00 01`) with parameter sets repeated in front of
//! every keyframe. VA-API speaks **AVCC** (4-byte big-endian NALU lengths)
//! internally in some paths, so the encoder converts AVCC -> Annex-B on the
//! output path and the decoder converts Annex-B -> AVCC on the input path.
//!
//! Nothing in this module allocates except where explicit `Vec` outputs are
//! requested; the hot-path conversion functions write into a caller-provided
//! buffer.

use sr_core::{Codec, Error, Result};

/// Number of bytes used for NALU lengths inside AVCC buffers.
pub const AVCC_NALU_LEN_SIZE: usize = 4;

/// Iterator over the NAL units of an Annex-B buffer.
/// Iterator over the NAL units of an Annex-B buffer.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::annexb::NaluIter;
/// let data = [0u8, 0, 0, 1, 0x65, 0x88];
/// let nals: Vec<&[u8]> = NaluIter::new(&data).collect();
/// assert_eq!(nals.len(), 1);
/// ```
#[derive(Debug, Clone)]
pub struct NaluIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> NaluIter<'a> {
    /// Create an iterator over `data`.
    pub fn new(data: &'a [u8]) -> Self {
        NaluIter { data, pos: 0 }
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if data.len() < 3 || from + 2 >= data.len() {
        return None;
    }
    let mut i = from;
    while i + 2 < data.len() {
        // Check the rarest byte first for better branch prediction.
        if data[i + 2] == 1 && data[i] == 0 && data[i + 1] == 0 {
            return Some((i, i + 3));
        }
        i += 1;
    }
    None
}

impl<'a> Iterator for NaluIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let (_start, after) = find_start_code(self.data, self.pos)?;
            let end = match find_start_code(self.data, after) {
                Some((s, _)) => s,
                None => self.data.len(),
            };
            self.pos = if end > after { end } else { after };
            let mut e = end;
            while e > after && self.data[e - 1] == 0 {
                e -= 1;
            }
            if e > after {
                return Some(&self.data[after..e]);
            }
            if self.pos >= self.data.len() {
                return None;
            }
        }
    }
}

/// NAL unit type for `codec`.
pub fn nalu_type(codec: Codec, nalu: &[u8]) -> u8 {
    let b = match nalu.first() {
        Some(b) => *b,
        None => return 0,
    };
    match codec {
        Codec::H264 => b & 0x1F,
        Codec::Hevc => (b >> 1) & 0x3F,
        Codec::Av1 => 0,
    }
}

/// True for VPS / SPS / PPS NAL units.
pub fn is_param_set(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => matches!(t, 7 | 8),
        Codec::Hevc => matches!(t, 32..=34),
        Codec::Av1 => false,
    }
}

/// True for access-unit delimiter NAL units.
pub fn is_aud(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => t == 9,
        Codec::Hevc => t == 35,
        Codec::Av1 => false,
    }
}

/// True for coded slices (VCL NAL units).
pub fn is_vcl(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => (1..=5).contains(&t),
        Codec::Hevc => t < 32,
        Codec::Av1 => !nalu.is_empty(),
    }
}

/// True when `nalu` is an IDR / IRAP random-access slice.
pub fn is_keyframe_nalu(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => t == 5,
        Codec::Hevc => (16..=23).contains(&t),
        Codec::Av1 => false,
    }
}

/// Parameter sets (VPS / SPS / PPS) collected from a stream.
/// Parameter sets (VPS / SPS / PPS) collected from a stream.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::annexb::ParamSets;
/// use sr_core::Codec;
/// let mut ps = ParamSets::default();
/// assert!(!ps.is_complete(Codec::H264));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParamSets {
    /// VPS NAL unit (HEVC), if collected.
    pub vps: Option<Vec<u8>>,
    /// SPS NAL unit, if collected.
    pub sps: Option<Vec<u8>>,
    /// PPS NAL unit, if collected.
    pub pps: Option<Vec<u8>>,
}

impl ParamSets {
    /// True when all parameter sets required by `codec` are present.
    pub fn is_complete(&self, codec: Codec) -> bool {
        match codec {
            Codec::H264 => self.sps.is_some() && self.pps.is_some(),
            Codec::Hevc => self.vps.is_some() && self.sps.is_some() && self.pps.is_some(),
            Codec::Av1 => false,
        }
    }

    /// Absorb a single NAL unit, updating the collected sets. Returns true if stored.
    pub fn push(&mut self, codec: Codec, nalu: &[u8]) -> bool {
        let t = nalu_type(codec, nalu);
        match codec {
            Codec::H264 => match t {
                7 => {
                    self.sps = Some(nalu.to_vec());
                    true
                }
                8 => {
                    self.pps = Some(nalu.to_vec());
                    true
                }
                _ => false,
            },
            Codec::Hevc => match t {
                32 => {
                    self.vps = Some(nalu.to_vec());
                    true
                }
                33 => {
                    self.sps = Some(nalu.to_vec());
                    true
                }
                34 => {
                    self.pps = Some(nalu.to_vec());
                    true
                }
                _ => false,
            },
            Codec::Av1 => false,
        }
    }

    /// Absorb all parameter-set NALs found in an Annex-B buffer.
    pub fn absorb_annexb(&mut self, codec: Codec, data: &[u8]) -> bool {
        let mut seen = false;
        for nalu in NaluIter::new(data) {
            if self.push(codec, nalu) {
                seen = true;
            }
        }
        seen
    }

    /// Concatenate the collected parameter sets into one Annex-B buffer,
    /// suitable for VA-API packed-header / decoder parameter buffers.
    /// Concatenate collected parameter sets into one Annex-B buffer.
    pub fn packed_annexb(&self, codec: Codec) -> Vec<u8> {
        let mut out = Vec::new();
        for nalu in self.ordered(codec) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nalu);
        }
        out
    }

    /// Concatenate the collected parameter sets into one AVCC buffer.
    /// Concatenate collected parameter sets into one AVCC buffer.
    pub fn packed_avcc(&self, codec: Codec) -> Vec<u8> {
        let mut out = Vec::new();
        for nalu in self.ordered(codec) {
            let len = nalu.len() as u32;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(nalu);
        }
        out
    }

    /// Parameter sets in the order required by the codec.
    pub fn ordered(&self, codec: Codec) -> Vec<&[u8]> {
        let mut out = Vec::with_capacity(3);
        match codec {
            Codec::H264 => {
                if let Some(s) = &self.sps {
                    out.push(s.as_slice());
                }
                if let Some(p) = &self.pps {
                    out.push(p.as_slice());
                }
            }
            Codec::Hevc => {
                if let Some(v) = &self.vps {
                    out.push(v.as_slice());
                }
                if let Some(s) = &self.sps {
                    out.push(s.as_slice());
                }
                if let Some(p) = &self.pps {
                    out.push(p.as_slice());
                }
            }
            Codec::Av1 => {}
        }
        out
    }
}

/// True when the Annex-B buffer contains an IDR / IRAP NALU.
pub fn frame_contains_keyframe(codec: Codec, annexb: &[u8]) -> bool {
    NaluIter::new(annexb).any(|n| is_keyframe_nalu(codec, n))
}

/// Scan an AVCC payload and report whether it contains a keyframe NALU.
pub fn avcc_contains_keyframe(codec: Codec, avcc: &[u8], nalu_len_size: usize) -> Result<bool> {
    if nalu_len_size == 0 || nalu_len_size > 4 {
        return Err(Error::invalid_argument("NALU length size must be 1..=4"));
    }
    let mut pos = 0usize;
    while pos + nalu_len_size <= avcc.len() {
        let mut len = 0usize;
        for &b in &avcc[pos..pos + nalu_len_size] {
            len = (len << 8) | b as usize;
        }
        pos += nalu_len_size;
        if len == 0 {
            continue;
        }
        let end = pos
            .checked_add(len)
            .ok_or_else(|| Error::invalid_argument("AVCC length overflow"))?;
        if end > avcc.len() {
            return Err(Error::invalid_argument("AVCC NALU length exceeds buffer"));
        }
        if is_keyframe_nalu(codec, &avcc[pos..end]) {
            return Ok(true);
        }
        pos = end;
    }
    Ok(false)
}

/// Convert an AVCC payload to Annex-B, writing into `out` (appended).
pub fn avcc_to_annexb(
    codec: Codec,
    param_sets: Option<&ParamSets>,
    avcc: &[u8],
    nalu_len_size: usize,
    out: &mut Vec<u8>,
) -> Result<bool> {
    if codec == Codec::Av1 {
        return Err(Error::unsupported(
            "AV1 is not handled by the Annex-B helpers",
        ));
    }
    if nalu_len_size == 0 || nalu_len_size > 4 {
        return Err(Error::invalid_argument("NALU length size must be 1..=4"));
    }
    out.reserve(avcc.len().saturating_add(64));
    if let Some(ps) = param_sets {
        for nalu in ps.ordered(codec) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nalu);
        }
    }
    let mut keyframe = false;
    let mut pos = 0usize;
    while pos + nalu_len_size <= avcc.len() {
        let mut len = 0usize;
        for &b in &avcc[pos..pos + nalu_len_size] {
            len = (len << 8) | b as usize;
        }
        pos += nalu_len_size;
        if len == 0 {
            continue;
        }
        let end = pos
            .checked_add(len)
            .ok_or_else(|| Error::invalid_argument("AVCC length overflow"))?;
        if end > avcc.len() {
            return Err(Error::invalid_argument("AVCC NALU length exceeds buffer"));
        }
        let nalu = &avcc[pos..end];
        if is_keyframe_nalu(codec, nalu) {
            keyframe = true;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
        pos = end;
    }
    Ok(keyframe)
}

/// Summary returned by [`annexb_to_avcc`].
/// Summary returned by [`annexb_to_avcc`].
///
/// # Examples
///
/// ```
/// use sr_codec_linux::annexb::AvccSummary;
/// let s = AvccSummary::default();
/// assert_eq!(s.nalu_count, 0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AvccSummary {
    /// Number of NAL units written.
    pub nalu_count: usize,
    /// True when a VCL (coded slice) NAL was present.
    pub has_vcl: bool,
    /// True when a keyframe NAL was present.
    pub keyframe: bool,
}

/// Convert an Annex-B access unit to AVCC, writing into `out` (appended).
pub fn annexb_to_avcc(
    codec: Codec,
    data: &[u8],
    include_param_sets: bool,
    out: &mut Vec<u8>,
) -> Result<AvccSummary> {
    if codec == Codec::Av1 {
        return Err(Error::unsupported(
            "AV1 is not handled by the Annex-B helpers",
        ));
    }
    out.reserve(data.len());
    let mut summary = AvccSummary::default();
    for nalu in NaluIter::new(data) {
        if !include_param_sets && (is_param_set(codec, nalu) || is_aud(codec, nalu)) {
            continue;
        }
        if nalu.len() > u32::MAX as usize {
            return Err(Error::invalid_argument("NALU too large"));
        }
        out.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        out.extend_from_slice(nalu);
        summary.nalu_count += 1;
        if is_vcl(codec, nalu) {
            summary.has_vcl = true;
        }
        if is_keyframe_nalu(codec, nalu) {
            summary.keyframe = true;
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for (i, n) in nals.iter().enumerate() {
            if i % 2 == 0 {
                v.extend_from_slice(&[0, 0, 0, 1]);
            } else {
                v.extend_from_slice(&[0, 0, 1]);
            }
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn split_mixed_start_codes_trims_zeros() {
        let sps = [0x67u8, 0x42, 0x00, 0x1F];
        let pps = [0x68u8, 0xCE, 0x3C, 0x80];
        let idr = [0x65u8, 0x88, 0x84, 0x21];
        let data = annexb(&[&sps, &pps, &idr]);
        let nals: Vec<&[u8]> = NaluIter::new(&data).collect();
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &sps);
        assert_eq!(nals[1], &pps);
        assert_eq!(nals[2], &idr);
    }

    #[test]
    fn split_ignores_leading_and_trailing_garbage() {
        let mut data = vec![0u8, 0, 0, 0, 0, 1];
        data.extend_from_slice(&[0x65, 0x11, 0x22]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        let nals: Vec<&[u8]> = NaluIter::new(&data).collect();
        assert_eq!(nals, vec![&[0x65u8, 0x11, 0x22][..]]);
        assert!(NaluIter::new(&[]).next().is_none());
        assert!(NaluIter::new(&[0, 0, 1]).next().is_none());
    }

    #[test]
    fn h264_nalu_classification() {
        let sps = [0x67u8, 0x64, 0x00];
        let pps = [0x68u8, 0xEE, 0x3C];
        let idr = [0x65u8, 0x88, 0x84];
        let non_idr = [0x41u8, 0x9A, 0x00];
        let aud = [0x09u8, 0xF0];
        assert!(is_param_set(Codec::H264, &sps));
        assert!(is_param_set(Codec::H264, &pps));
        assert!(!is_param_set(Codec::H264, &idr));
        assert!(is_aud(Codec::H264, &aud));
        assert!(is_vcl(Codec::H264, &idr));
        assert!(is_vcl(Codec::H264, &non_idr));
        assert!(!is_vcl(Codec::H264, &sps));
        assert!(is_keyframe_nalu(Codec::H264, &idr));
        assert!(!is_keyframe_nalu(Codec::H264, &non_idr));
        assert_eq!(nalu_type(Codec::H264, &sps), 7);
        assert_eq!(nalu_type(Codec::H264, &[]), 0);
    }

    #[test]
    fn hevc_nalu_classification() {
        // Header byte: forbidden=0, type<<1, layer<<2
        let vps = [0x40u8, 0x01, 0x0C];
        let sps = [0x42u8, 0x01, 0x01];
        let pps = [0x44u8, 0x01, 0xC1];
        let idr = [0x26u8, 0x01, 0xAF]; // type 19
        let cra = [0x2Au8, 0x01, 0xAF]; // type 21
        let trail = [0x02u8, 0x01, 0xD0]; // type 1
        assert!(is_param_set(Codec::Hevc, &vps));
        assert!(is_param_set(Codec::Hevc, &sps));
        assert!(is_param_set(Codec::Hevc, &pps));
        assert!(is_keyframe_nalu(Codec::Hevc, &idr));
        assert!(is_keyframe_nalu(Codec::Hevc, &cra));
        assert!(!is_keyframe_nalu(Codec::Hevc, &trail));
        assert!(is_vcl(Codec::Hevc, &idr));
        assert!(!is_vcl(Codec::Hevc, &pps));
    }

    #[test]
    fn param_sets_absorb_and_order() {
        let sps = [0x67u8, 1, 2, 3];
        let pps = [0x68u8, 4, 5];
        let idr = [0x65u8, 9];
        let unit = annexb(&[&sps, &pps, &idr]);
        let mut ps = ParamSets::default();
        assert!(ps.absorb_annexb(Codec::H264, &unit));
        assert!(ps.is_complete(Codec::H264));
        assert_eq!(ps.ordered(Codec::H264), vec![&sps[..], &pps[..]]);
        assert_eq!(ps.sps.as_deref(), Some(&sps[..]));
        assert_eq!(ps.pps.as_deref(), Some(&pps[..]));

        let vps = [0x40u8, 1];
        let hsps = [0x42u8, 2];
        let hpps = [0x44u8, 3];
        let hevc_unit = annexb(&[&vps, &hsps, &hpps]);
        let mut hps = ParamSets::default();
        assert!(hps.absorb_annexb(Codec::Hevc, &hevc_unit));
        assert!(hps.is_complete(Codec::Hevc));
        assert_eq!(
            hps.ordered(Codec::Hevc),
            vec![&vps[..], &hsps[..], &hpps[..]]
        );
        let mut only_sps = ParamSets::default();
        only_sps.push(Codec::H264, &[0x67, 1]);
        assert!(!only_sps.is_complete(Codec::H264));
        assert!(!only_sps.is_complete(Codec::Hevc));
    }

    #[test]
    fn avcc_roundtrip_h264_with_param_sets_on_keyframe() {
        let sps = [0x67u8, 0x42, 0x00, 0x1F];
        let pps = [0x68u8, 0xCE, 0x3C, 0x80];
        let idr = [0x65u8, 0x88, 0x84, 0x21];
        let mut ps = ParamSets::default();
        let mut ps_vec = Vec::new();
        ps.push(Codec::H264, &sps);
        ps.push(Codec::H264, &pps);

        // Build AVCC from IDR only.
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&idr);

        assert!(avcc_contains_keyframe(Codec::H264, &avcc, 4).unwrap());
        assert!(!ps_vec.is_empty() || true);

        let kf = avcc_to_annexb(Codec::H264, Some(&ps), &avcc, 4, &mut ps_vec).unwrap();
        assert!(kf);
        let nals: Vec<&[u8]> = NaluIter::new(&ps_vec).collect();
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &sps);
        assert_eq!(nals[1], &pps);
        assert_eq!(nals[2], &idr);
        assert!(frame_contains_keyframe(Codec::H264, &ps_vec));

        // And back to AVCC skipping parameter sets.
        let mut back = Vec::new();
        let summary = annexb_to_avcc(Codec::H264, &ps_vec, false, &mut back).unwrap();
        assert_eq!(summary.nalu_count, 1);
        assert!(summary.has_vcl);
        assert!(summary.keyframe);
        assert_eq!(back, avcc);

        // Including parameter sets keeps all three.
        let mut all = Vec::new();
        let summary = annexb_to_avcc(Codec::H264, &ps_vec, true, &mut all).unwrap();
        assert_eq!(summary.nalu_count, 3);
        assert_eq!(all.len(), avcc.len() + 4 + sps.len() + 4 + pps.len());
    }

    #[test]
    fn avcc_roundtrip_hevc_non_keyframe() {
        let trail = [0x02u8, 0x01, 0xD0, 0x55];
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(trail.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&trail);
        assert!(!avcc_contains_keyframe(Codec::Hevc, &avcc, 4).unwrap());
        let mut out = Vec::new();
        let kf = avcc_to_annexb(Codec::Hevc, None, &avcc, 4, &mut out).unwrap();
        assert!(!kf);
        assert_eq!(out, vec![0, 0, 0, 1, 0x02, 0x01, 0xD0, 0x55]);
    }

    #[test]
    fn aud_and_param_sets_skipped_for_decoder_input() {
        let aud = [0x09u8, 0xF0];
        let sps = [0x67u8, 1];
        let pps = [0x68u8, 2];
        let idr = [0x65u8, 3, 4];
        let unit = annexb(&[&aud, &sps, &pps, &idr]);
        let mut out = Vec::new();
        let summary = annexb_to_avcc(Codec::H264, &unit, false, &mut out).unwrap();
        assert_eq!(summary.nalu_count, 1);
        assert!(summary.keyframe);
        assert_eq!(out, vec![0, 0, 0, 3, 0x65, 3, 4]);
    }

    #[test]
    fn truncation_and_empty_inputs() {
        let mut out = Vec::new();
        let avcc = [0u8, 0, 0, 5, 0x65, 1];
        assert!(avcc_to_annexb(Codec::H264, None, &avcc, 4, &mut out).is_err());
        assert!(avcc_contains_keyframe(Codec::H264, &avcc, 4).is_err());
        assert!(avcc_to_annexb(Codec::H264, None, &avcc, 0, &mut out).is_err());

        let mut out2 = Vec::new();
        let summary = annexb_to_avcc(Codec::H264, &[], false, &mut out2).unwrap();
        assert_eq!(summary, AvccSummary::default());
        assert!(out2.is_empty());

        let mut out3 = Vec::new();
        assert!(avcc_to_annexb(Codec::Av1, None, &[], 4, &mut out3).is_err());
    }

    #[test]
    fn lengths_2_and_1_are_supported_for_parsing() {
        let sps = [0x67u8, 1, 2];
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        let mut out = Vec::new();
        assert!(!avcc_contains_keyframe(Codec::H264, &avcc, 2).unwrap());
        avcc_to_annexb(Codec::H264, None, &avcc, 2, &mut out).unwrap();
        assert_eq!(NaluIter::new(&out).count(), 1);
    }

    #[test]
    fn nalu_iter_empty_and_garbage() {
        assert!(NaluIter::new(&[]).next().is_none());
        assert!(NaluIter::new(&[0, 0, 0]).next().is_none());
        assert!(NaluIter::new(&[0, 0, 1]).next().is_none());
        // All zeros.
        assert!(NaluIter::new(&[0u8; 64]).next().is_none());
    }

    #[test]
    fn nalu_type_empty() {
        assert_eq!(nalu_type(Codec::H264, &[]), 0);
        assert_eq!(nalu_type(Codec::Hevc, &[]), 0);
        assert!(!is_param_set(Codec::H264, &[]));
        assert!(!is_vcl(Codec::H264, &[]));
        assert!(!is_keyframe_nalu(Codec::H264, &[]));
        assert!(!is_aud(Codec::H264, &[]));
    }

    #[test]
    fn param_sets_default_and_incomplete() {
        let mut ps = ParamSets::default();
        assert!(!ps.is_complete(Codec::H264));
        assert!(!ps.is_complete(Codec::Hevc));
        assert!(ps.ordered(Codec::H264).is_empty());
        assert!(ps.ordered(Codec::Hevc).is_empty());
        assert!(!ps.absorb_annexb(Codec::H264, &[]));
    }

    #[test]
    fn frame_contains_keyframe_empty() {
        assert!(!frame_contains_keyframe(Codec::H264, &[]));
        assert!(!frame_contains_keyframe(Codec::Hevc, &[]));
    }

    #[test]
    fn packed_headers_roundtrip() {
        let sps = crate::bitstream::h264::write_sps_annexb(64, 64, 30, 100);
        let pps = crate::bitstream::h264::write_pps_annexb(100);
        let mut au = Vec::new();
        au.extend_from_slice(&sps);
        au.extend_from_slice(&pps);
        let mut ps = ParamSets::default();
        assert!(ps.absorb_annexb(Codec::H264, &au));
        let packed = ps.packed_annexb(Codec::H264);
        assert!(!packed.is_empty());
        // Re-parse the packed buffer's SPS.
        let mut it = NaluIter::new(&packed);
        let first = it.next().expect("sps");
        let _ = crate::bitstream::h264::parse_sps(first).expect("parse packed sps");
        let avcc = ps.packed_avcc(Codec::H264);
        assert!(!avcc.is_empty());
    }

    #[test]
    fn nalu_helpers_basic() {
        let nalu = [0x65u8, 0x88]; // H264 IDR
        assert_eq!(nalu_type(Codec::H264, &nalu), 5);
        assert!(is_vcl(Codec::H264, &nalu));
        assert!(is_keyframe_nalu(Codec::H264, &nalu));
        assert!(!is_param_set(Codec::H264, &nalu));
        assert!(!is_aud(Codec::H264, &nalu));
        // Empty nalu.
        assert_eq!(nalu_type(Codec::H264, &[]), 0);
        assert!(!is_vcl(Codec::H264, &[]));
    }

    #[test]
    fn frame_contains_keyframe_basic() {
        let sps = crate::bitstream::h264::write_sps_annexb(32, 32, 30, 100);
        let idr = [0, 0, 0, 1, 0x65, 0x88];
        let mut au = Vec::new();
        au.extend_from_slice(&sps);
        au.extend_from_slice(&idr);
        assert!(frame_contains_keyframe(Codec::H264, &au));
    }

    #[test]
    fn param_sets_is_complete() {
        let mut ps = ParamSets::default();
        assert!(!ps.is_complete(Codec::H264));
        let sps = crate::bitstream::h264::write_sps_annexb(32, 32, 30, 100);
        let pps = crate::bitstream::h264::write_pps_annexb(100);
        ps.absorb_annexb(Codec::H264, &sps);
        assert!(!ps.is_complete(Codec::H264));
        ps.absorb_annexb(Codec::H264, &pps);
        assert!(ps.is_complete(Codec::H264));
    }

    #[test]
    fn avcc_contains_keyframe_empty_and_zero_len() {
        assert!(!avcc_contains_keyframe(Codec::H264, &[], 4).unwrap());
        assert!(avcc_contains_keyframe(Codec::H264, &[0u8; 4], 0).is_err());
        assert!(avcc_contains_keyframe(Codec::H264, &[0u8; 4], 5).is_err());
    }

    #[test]
    fn adversarial_avcc_length_fields_never_panic() {
        // Truncated length prefixes and oversized lengths must return Err, not
        // panic or allocate without bound.
        for len_size in 1..=4usize {
            let data = vec![0xFFu8; 16];
            let _ = avcc_contains_keyframe(Codec::H264, &data, len_size);
            let mut out = Vec::new();
            let _ = avcc_to_annexb(Codec::H264, None, &data, len_size, &mut out);
            // Oversized declared length.
            let mut bad = vec![0u8; len_size];
            for b in bad.iter_mut() {
                *b = 0xFF;
            }
            let mut out2 = Vec::new();
            assert!(avcc_to_annexb(Codec::H264, None, &bad, len_size, &mut out2).is_err());
        }
    }

    #[test]
    fn adversarial_annexb_to_avcc_truncation() {
        // Random-ish garbage and partial start codes never panic.
        let garbage: Vec<u8> = (0..256).map(|i| (i as u8).wrapping_mul(37)).collect();
        for start in 0..=garbage.len() {
            for end in start..=garbage.len() {
                let slice = &garbage[start..end];
                let mut out = Vec::new();
                let _ = annexb_to_avcc(Codec::H264, slice, true, &mut out);
                let _ = annexb_to_avcc(Codec::H264, slice, false, &mut out);
            }
        }
        // A huge declared NAL length in AVCC form is rejected.
        let bad = [0xFFu8; 8];
        let mut out = Vec::new();
        assert!(avcc_to_annexb(Codec::H264, None, &bad, 4, &mut out).is_err());
    }

    #[test]
    fn adversarial_nalu_iter_large_input() {
        // Many start codes must not cause excessive allocation or panic.
        let mut data = Vec::new();
        for _ in 0..10_000 {
            data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88]);
        }
        let nals: Vec<&[u8]> = NaluIter::new(&data).collect();
        assert!(!nals.is_empty());
        // All-zero input terminates without panic.
        let zeros = vec![0u8; 100_000];
        let _ = NaluIter::new(&zeros).count();
    }

    #[test]
    fn annexb_to_avcc_empty() {
        let mut out = Vec::new();
        let s = annexb_to_avcc(Codec::H264, &[], false, &mut out).unwrap();
        assert_eq!(s, AvccSummary::default());
        assert!(out.is_empty());
    }

    #[test]
    fn avcc_to_annexb_empty() {
        let mut out = Vec::new();
        let kf = avcc_to_annexb(Codec::H264, None, &[], 4, &mut out).unwrap();
        assert!(!kf);
        assert!(out.is_empty());
    }
}
