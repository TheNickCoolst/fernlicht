//! Pure-Rust Annex-B helpers (H.264 / HEVC), compiled on every OS.
//!
//! SuperRemote carries H.264 and HEVC access units in **Annex-B** form (start
//! codes `00 00 01` / `00 00 00 01`) with parameter sets repeated in front of
//! every keyframe. VideoToolbox speaks **AVCC** (4-byte big-endian NALU
//! lengths) internally, so the encoder converts AVCC -> Annex-B on the output
//! path and the decoder converts Annex-B -> AVCC on the input path.
//!
//! Nothing in this module allocates except where explicit `Vec` outputs are
//! requested; the hot-path conversion functions write into a caller-provided
//! buffer.

use sr_core::{Codec, Error, Result};

/// Number of bytes used for NALU lengths inside VideoToolbox buffers.
pub const AVCC_NALU_LEN_SIZE: usize = 4;

/// Iterator over the NAL units of an Annex-B buffer.
///
/// Start codes (`00 00 01` and `00 00 00 01`) are removed, trailing zero
/// bytes (the extra zero of a 4-byte start code / `trailing_zero_8bits`) are
/// trimmed and empty NALUs are skipped.
#[derive(Debug, Clone)]
pub struct NaluIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> NaluIter<'a> {
    /// Create an iterator over `data`.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::annexb::NaluIter;
    /// let data = [0u8, 0, 0, 1, 0x65, 1, 2, 0, 0, 0, 1, 0x67, 3];
    /// let nals: Vec<&[u8]> = NaluIter::new(&data).collect();
    /// assert_eq!(nals.len(), 2);
    /// assert_eq!(nals[0], &[0x65, 1, 2]);
    /// ```
    pub fn new(data: &'a [u8]) -> Self {
        NaluIter { data, pos: 0 }
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if from + 3 > data.len() {
        return None;
    }
    let mut i = from;
    while i + 2 < data.len() {
        let rel = memchr::memchr(1, &data[i..])?;
        let j = i + rel;
        if j >= 2 {
            let start = j - 2;
            if start >= from && start + 2 < data.len() && data[start] == 0 && data[start + 1] == 0 {
                return Some((start, start + 3));
            }
        }
        i = j + 1;
        if i <= from {
            i = from + 1;
        }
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
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::nalu_type;
/// use sr_core::Codec;
/// assert_eq!(nalu_type(Codec::H264, &[0x67, 1, 2]), 7);
/// assert_eq!(nalu_type(Codec::H264, &[]), 0);
/// ```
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
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::is_param_set;
/// use sr_core::Codec;
/// assert!(is_param_set(Codec::H264, &[0x67, 1, 2])); // SPS
/// assert!(!is_param_set(Codec::H264, &[0x65, 1, 2])); // IDR
/// ```
pub fn is_param_set(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => matches!(t, 7 | 8),
        Codec::Hevc => matches!(t, 32..=34),
        Codec::Av1 => false,
    }
}

/// True for access-unit delimiter NAL units.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::is_aud;
/// use sr_core::Codec;
/// assert!(is_aud(Codec::H264, &[0x09, 0xF0]));
/// assert!(!is_aud(Codec::H264, &[0x65, 1, 2]));
/// ```
pub fn is_aud(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => t == 9,
        Codec::Hevc => t == 35,
        Codec::Av1 => false,
    }
}

/// True for coded slices (VCL NAL units).
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::is_vcl;
/// use sr_core::Codec;
/// assert!(is_vcl(Codec::H264, &[0x65, 1, 2])); // IDR slice
/// assert!(!is_vcl(Codec::H264, &[0x67, 1, 2])); // SPS
/// ```
pub fn is_vcl(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => (1..=5).contains(&t),
        Codec::Hevc => t < 32,
        Codec::Av1 => !nalu.is_empty(),
    }
}

/// True when `nalu` is an IDR / IRAP random-access slice.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::is_keyframe_nalu;
/// use sr_core::Codec;
/// assert!(is_keyframe_nalu(Codec::H264, &[0x65, 1, 2]));
/// assert!(!is_keyframe_nalu(Codec::H264, &[0x41, 1, 2]));
/// ```
pub fn is_keyframe_nalu(codec: Codec, nalu: &[u8]) -> bool {
    let t = nalu_type(codec, nalu);
    match codec {
        Codec::H264 => t == 5,
        Codec::Hevc => (16..=23).contains(&t),
        Codec::Av1 => false,
    }
}

/// Parameter sets (VPS / SPS / PPS) collected from a stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParamSets {
    /// HEVC VPS (unused for H.264).
    pub vps: Option<Vec<u8>>,
    /// SPS. For AV1 the `av1C` record, which holds the sequence header.
    pub sps: Option<Vec<u8>>,
    /// PPS.
    pub pps: Option<Vec<u8>>,
}

impl ParamSets {
    /// True when the set needed to build a format description is present.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::annexb::ParamSets;
    /// use sr_core::Codec;
    /// let mut ps = ParamSets::default();
    /// ps.push(Codec::H264, &[0x67, 1]); // SPS
    /// assert!(!ps.is_complete(Codec::H264));
    /// ps.push(Codec::H264, &[0x68, 2]); // PPS
    /// assert!(ps.is_complete(Codec::H264));
    /// ```
    pub fn is_complete(&self, codec: Codec) -> bool {
        match codec {
            Codec::H264 => self.sps.is_some() && self.pps.is_some(),
            Codec::Hevc => self.vps.is_some() && self.sps.is_some() && self.pps.is_some(),
            Codec::Av1 => self.sps.is_some(),
        }
    }

    /// Add one parameter-set NALU. Returns true when it was a parameter set.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::annexb::ParamSets;
    /// use sr_core::Codec;
    /// let mut ps = ParamSets::default();
    /// assert!(ps.push(Codec::H264, &[0x67, 1, 2]));
    /// assert!(!ps.push(Codec::H264, &[0x65, 1, 2]));
    /// ```
    pub fn push(&mut self, codec: Codec, nalu: &[u8]) -> bool {
        let t = nalu_type(codec, nalu);
        match codec {
            Codec::H264 => match t {
                7 => {
                    if self.sps.as_deref() != Some(nalu) {
                        self.sps = Some(nalu.to_vec());
                    }
                    true
                }
                8 => {
                    if self.pps.as_deref() != Some(nalu) {
                        self.pps = Some(nalu.to_vec());
                    }
                    true
                }
                _ => false,
            },
            Codec::Hevc => match t {
                32 => {
                    if self.vps.as_deref() != Some(nalu) {
                        self.vps = Some(nalu.to_vec());
                    }
                    true
                }
                33 => {
                    if self.sps.as_deref() != Some(nalu) {
                        self.sps = Some(nalu.to_vec());
                    }
                    true
                }
                34 => {
                    if self.pps.as_deref() != Some(nalu) {
                        self.pps = Some(nalu.to_vec());
                    }
                    true
                }
                _ => false,
            },
            Codec::Av1 => false,
        }
    }

    /// Merge parameter sets found in an Annex-B access unit into `self`.
    /// Returns true when at least one parameter-set NALU was seen.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::annexb::{ParamSets, annexb_to_avcc};
    /// use sr_core::Codec;
    /// let sps = [0x67u8, 1, 2, 3];
    /// let pps = [0x68u8, 4, 5];
    /// let mut data = Vec::new();
    /// data.extend_from_slice(&[0, 0, 0, 1]); data.extend_from_slice(&sps);
    /// data.extend_from_slice(&[0, 0, 0, 1]); data.extend_from_slice(&pps);
    /// let mut ps = ParamSets::default();
    /// assert!(ps.absorb_annexb(Codec::H264, &data));
    /// assert!(ps.is_complete(Codec::H264));
    /// ```
    pub fn absorb_annexb(&mut self, codec: Codec, data: &[u8]) -> bool {
        let mut seen = false;
        for nalu in NaluIter::new(data) {
            if self.push(codec, nalu) {
                seen = true;
            }
        }
        seen
    }

    /// Parameter sets in the order VideoToolbox expects.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::annexb::ParamSets;
    /// use sr_core::Codec;
    /// let sps = [0x67u8, 1, 2, 3];
    /// let pps = [0x68u8, 4, 5];
    /// let mut ps = ParamSets::default();
    /// ps.push(Codec::H264, &sps);
    /// ps.push(Codec::H264, &pps);
    /// assert_eq!(ps.ordered(Codec::H264), vec![&sps[..], &pps[..]]);
    /// ```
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
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::frame_contains_keyframe;
/// use sr_core::Codec;
/// let data = [0u8, 0, 0, 1, 0x65, 1, 2];
/// assert!(frame_contains_keyframe(Codec::H264, &data));
/// ```
pub fn frame_contains_keyframe(codec: Codec, annexb: &[u8]) -> bool {
    NaluIter::new(annexb).any(|n| is_keyframe_nalu(codec, n))
}

/// Scan an AVCC payload (length-prefixed NALUs) and report whether it contains
/// a keyframe NALU. Does not allocate.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::avcc_contains_keyframe;
/// use sr_core::Codec;
/// let mut avcc = Vec::new();
/// avcc.extend_from_slice(&[0, 0, 0, 3]);
/// avcc.extend_from_slice(&[0x65, 1, 2]);
/// assert!(avcc_contains_keyframe(Codec::H264, &avcc, 4).unwrap());
/// ```
pub fn avcc_contains_keyframe(codec: Codec, avcc: &[u8], nalu_len_size: usize) -> Result<bool> {
    if nalu_len_size == 0 || nalu_len_size > 4 {
        return Err(Error::invalid_argument("NALU length size must be 1..=4"));
    }
    let mut pos = 0usize;
    while pos + nalu_len_size <= avcc.len() {
        let len = match nalu_len_size {
            1 => avcc[pos] as usize,
            2 => ((avcc[pos] as usize) << 8) | avcc[pos + 1] as usize,
            3 => {
                ((avcc[pos] as usize) << 16)
                    | ((avcc[pos + 1] as usize) << 8)
                    | avcc[pos + 2] as usize
            }
            4 => {
                ((avcc[pos] as usize) << 24)
                    | ((avcc[pos + 1] as usize) << 16)
                    | ((avcc[pos + 2] as usize) << 8)
                    | avcc[pos + 3] as usize
            }
            _ => 0,
        };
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
///
/// When `param_sets` is `Some`, its parameter sets are written first (used on
/// keyframes). Returns true when the payload contains a keyframe NALU.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::{ParamSets, avcc_to_annexb};
/// use sr_core::Codec;
/// let idr = [0x65u8, 0x88, 0x84, 0x21];
/// let mut avcc = Vec::new();
/// avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
/// avcc.extend_from_slice(&idr);
/// let mut out = Vec::new();
/// let kf = avcc_to_annexb(Codec::H264, None, &avcc, 4, &mut out).unwrap();
/// assert!(kf);
/// assert_eq!(out, vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);
/// ```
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
    // Reserve enough for the input plus start codes and (on keyframes) the
    // parameter sets, avoiding a realloc in the common case.
    let mut extra = 64usize;
    if let Some(ps) = param_sets {
        if let Some(v) = &ps.vps {
            extra += v.len() + 4;
        }
        if let Some(s) = &ps.sps {
            extra += s.len() + 4;
        }
        if let Some(p) = &ps.pps {
            extra += p.len() + 4;
        }
    }
    out.reserve(avcc.len() + extra);
    if let Some(ps) = param_sets {
        // Write parameter sets in VideoToolbox order without allocating a Vec.
        match codec {
            Codec::H264 => {
                if let Some(s) = &ps.sps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(s);
                }
                if let Some(p) = &ps.pps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(p);
                }
            }
            Codec::Hevc => {
                if let Some(v) = &ps.vps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(v);
                }
                if let Some(s) = &ps.sps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(s);
                }
                if let Some(p) = &ps.pps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(p);
                }
            }
            Codec::Av1 => {}
        }
    }
    let mut keyframe = false;
    let mut pos = 0usize;
    while pos + nalu_len_size <= avcc.len() {
        let len = match nalu_len_size {
            1 => avcc[pos] as usize,
            2 => ((avcc[pos] as usize) << 8) | avcc[pos + 1] as usize,
            3 => {
                ((avcc[pos] as usize) << 16)
                    | ((avcc[pos + 1] as usize) << 8)
                    | avcc[pos + 2] as usize
            }
            4 => {
                ((avcc[pos] as usize) << 24)
                    | ((avcc[pos + 1] as usize) << 16)
                    | ((avcc[pos + 2] as usize) << 8)
                    | avcc[pos + 3] as usize
            }
            _ => 0,
        };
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AvccSummary {
    /// Number of NALUs written.
    pub nalu_count: usize,
    /// True when at least one VCL slice was written.
    pub has_vcl: bool,
    /// True when a keyframe NALU was written.
    pub keyframe: bool,
}

/// Convert an Annex-B access unit to AVCC, writing into `out` (appended).
///
/// When `include_param_sets` is false (the decoder path), VPS/SPS/PPS and AUD
/// NALUs are skipped: they go into the format description instead.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::annexb::annexb_to_avcc;
/// use sr_core::Codec;
/// let data = [0u8, 0, 0, 1, 0x65, 3, 4];
/// let mut out = Vec::new();
/// let s = annexb_to_avcc(Codec::H264, &data, false, &mut out).unwrap();
/// assert!(s.has_vcl);
/// assert_eq!(out, vec![0, 0, 0, 3, 0x65, 3, 4]);
/// ```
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

    // --- adversarial / untrusted-input tests ---

    #[test]
    fn adversarial_nalu_iter_terminates_on_garbage() {
        for pattern in [
            vec![0u8; 1024],
            vec![0x00, 0x00, 0x01],
            vec![0x00, 0x00, 0x00, 0x01],
            (0..255u8).collect::<Vec<_>>(),
            vec![0xFF; 4096],
        ] {
            // Must terminate (loop bound by input length) and not panic.
            let count = NaluIter::new(&pattern).count();
            let _ = count;
        }
    }

    #[test]
    fn adversarial_avcc_truncated_and_oversized_lengths() {
        // Truncated: claims 5 bytes, only 1 present.
        let avcc = [0u8, 0, 0, 5, 0x65];
        let mut out = Vec::new();
        assert!(avcc_to_annexb(Codec::H264, None, &avcc, 4, &mut out).is_err());
        assert!(avcc_contains_keyframe(Codec::H264, &avcc, 4).is_err());

        // Length prefix larger than buffer.
        let avcc = [0u8, 0, 0x10, 0x00];
        let mut out = Vec::new();
        assert!(avcc_to_annexb(Codec::H264, None, &avcc, 4, &mut out).is_err());

        // nalu_len_size out of range.
        let mut out = Vec::new();
        assert!(avcc_to_annexb(Codec::H264, None, &[0x65], 0, &mut out).is_err());
        assert!(avcc_to_annexb(Codec::H264, None, &[0x65], 5, &mut out).is_err());
    }

    #[test]
    fn adversarial_annexb_to_avcc_does_not_panic() {
        for data in [
            vec![0u8; 0],
            vec![0u8; 1],
            vec![0, 0, 1],
            vec![0, 0, 0, 1],
            vec![0, 0, 0, 1, 0x65],
            (0..=255u8).collect::<Vec<_>>(),
        ] {
            let mut out = Vec::new();
            let _ = annexb_to_avcc(Codec::H264, &data, false, &mut out);
            let _ = annexb_to_avcc(Codec::H264, &data, true, &mut out);
            let _ = frame_contains_keyframe(Codec::H264, &data);
        }
    }

    #[test]
    fn adversarial_param_sets_absorb_garbage() {
        let mut ps = ParamSets::default();
        // Should never panic, even on garbage.
        let garbage = vec![0u8, 0, 0, 1, 0x67, 0xFF, 0xFF, 0, 0, 0, 1, 0x65, 0x00];
        let _ = ps.absorb_annexb(Codec::H264, &garbage);
        let _ = ps.absorb_annexb(Codec::Hevc, &garbage);
        let _ = ps.is_complete(Codec::H264);
        let _ = ps.is_complete(Codec::Hevc);
        let _ = ps.ordered(Codec::H264);
        let _ = ps.ordered(Codec::Hevc);
    }

    #[test]
    fn adversarial_av1_rejected() {
        let mut out = Vec::new();
        assert!(avcc_to_annexb(Codec::Av1, None, &[], 4, &mut out).is_err());
        assert!(annexb_to_avcc(Codec::Av1, &[], false, &mut out).is_err());
    }

    #[test]
    fn param_sets_ordered_empty() {
        let ps = ParamSets::default();
        assert!(ps.ordered(Codec::H264).is_empty());
        assert!(ps.ordered(Codec::Hevc).is_empty());
        assert!(ps.ordered(Codec::Av1).is_empty());
    }

    #[test]
    fn absorb_annexb_returns_false_without_param_sets() {
        let idr = [0x65u8, 0x88, 0x84, 0x21];
        let mut data = Vec::new();
        data.extend_from_slice(&[0, 0, 0, 1]);
        data.extend_from_slice(&idr);
        let mut ps = ParamSets::default();
        assert!(!ps.absorb_annexb(Codec::H264, &data));
        assert!(!ps.is_complete(Codec::H264));
    }

    #[test]
    fn nalu_iter_empty_and_no_start_code() {
        assert!(NaluIter::new(&[]).next().is_none());
        assert!(NaluIter::new(&[1, 2, 3, 4]).next().is_none());
        assert_eq!(NaluIter::new(&[1, 2, 3, 4]).count(), 0);
    }

    #[test]
    fn avcc_to_annexb_empty_input() {
        let mut out = Vec::new();
        let _ = avcc_to_annexb(sr_core::Codec::H264, None, &[], 4, &mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn annexb_to_avcc_empty_input() {
        let mut out = Vec::new();
        let summary = annexb_to_avcc(sr_core::Codec::H264, &[], false, &mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(summary.nalu_count, 0);
    }

    #[test]
    fn nalu_iter_empty_input() {
        let v: Vec<&[u8]> = NaluIter::new(&[]).collect();
        assert!(v.is_empty());
    }

    #[test]
    fn frame_contains_keyframe_empty() {
        assert!(!frame_contains_keyframe(sr_core::Codec::H264, &[]));
    }

    #[test]
    fn is_vcl_av1_non_empty() {
        assert!(is_vcl(Codec::Av1, &[0x01]));
        assert!(!is_vcl(Codec::Av1, &[]));
    }
}
