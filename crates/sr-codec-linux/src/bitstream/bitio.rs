//! Bit-level writer/reader, Exp-Golomb codes, RBSP/EBSP helpers and Annex-B
//! NAL splitting. Pure Rust; runs and is tested on every OS.

/// Error returned by the bit reader when the input ends early or a code is
/// malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Error returned by bit-level read helpers.
pub struct BitError;

impl std::fmt::Display for BitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bitstream truncated or malformed")
    }
}

impl std::error::Error for BitError {}

/// MSB-first bit writer with Exp-Golomb support.
#[derive(Debug, Default)]
/// Bit-level writer (MSB-first).
pub struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    nbits: u8,
}

impl BitWriter {
    /// Create an empty writer.
    pub fn new() -> Self {
        BitWriter::default()
    }

    /// Create an empty writer with space for `bytes` bytes.
    pub fn with_capacity(bytes: usize) -> Self {
        BitWriter {
            buf: Vec::with_capacity(bytes),
            cur: 0,
            nbits: 0,
        }
    }

    /// Number of bits written so far.
    pub fn bit_len(&self) -> usize {
        self.buf.len() * 8 + self.nbits as usize
    }

    /// True when the writer is byte-aligned.
    pub fn is_aligned(&self) -> bool {
        self.nbits == 0
    }

    /// Clear the writer for reuse without freeing its buffer.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.cur = 0;
        self.nbits = 0;
    }

    /// Write one bit.
    #[inline]
    /// Write a single bit.
    pub fn write_bit(&mut self, bit: bool) {
        self.cur = (self.cur << 1) | bit as u8;
        self.nbits += 1;
        if self.nbits == 8 {
            self.buf.push(self.cur);
            self.cur = 0;
            self.nbits = 0;
        }
    }

    /// Write the low `bits` bits of `value`, most significant bit first.
    /// `bits` must be `0..=32`.
    pub fn write_bits(&mut self, value: u32, bits: u32) {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return;
        }
        let mut left = bits;
        while left > 0 {
            let take = left.min(8 - self.nbits as u32);
            let shift = left - take;
            let chunk = ((value >> shift) & ((1u32 << take) - 1)) as u8;
            self.cur = (((self.cur as u32) << take) | chunk as u32) as u8;
            self.nbits += take as u8;
            left -= take;
            if self.nbits == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.nbits = 0;
            }
        }
    }

    /// Write an unsigned Exp-Golomb `ue(v)` code.
    pub fn write_ue(&mut self, value: u32) {
        let code = value + 1;
        let leading = 31 - code.leading_zeros();
        for _ in 0..leading {
            self.write_bit(false);
        }
        self.write_bits(code, leading + 1);
    }

    /// Write a signed Exp-Golomb `se(v)` code.
    pub fn write_se(&mut self, value: i32) {
        let code = if value > 0 {
            (value as u32) * 2 - 1
        } else {
            (-value) as u32 * 2
        };
        self.write_ue(code);
    }

    /// Pad with zero bits to the next byte boundary.
    pub fn align_zero(&mut self) {
        if self.nbits != 0 {
            let pad = 8 - self.nbits;
            self.write_bits(0, pad as u32);
        }
    }

    /// Alias for [`BitWriter::align_zero`] (byte alignment with zero padding).
    /// Kept for callers that expect the shorter name used by `BitReader::align`.
    pub fn align(&mut self) {
        self.align_zero();
    }

    /// Write `rbsp_trailing_bits()`: a stop bit (`1`) and zero padding.
    pub fn rbsp_trailing_bits(&mut self) {
        self.write_bit(true);
        self.align_zero();
    }

    /// Append raw bytes; the writer must be byte-aligned.
    pub fn write_bytes(&mut self, data: &[u8]) {
        debug_assert!(self.is_aligned());
        self.buf.extend_from_slice(data);
    }

    /// Finish and return the bytes. Pads a trailing partial byte with zeros.
    pub fn into_vec(mut self) -> Vec<u8> {
        self.align_zero();
        self.buf
    }

    /// Borrow the bytes written so far (partial trailing byte is not included
    /// unless aligned; call [`BitWriter::align_zero`] first).
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }
}

/// MSB-first bit reader.
#[derive(Debug, Clone)]
/// Bit-level reader (MSB-first).
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    /// Create a reader over `data`.
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, bit_pos: 0 }
    }

    /// Current position in bits from the start of `data`.
    pub fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    /// Total number of bits available.
    pub fn bit_len(&self) -> usize {
        self.data.len() * 8
    }

    /// Bits left to read.
    pub fn remaining_bits(&self) -> usize {
        self.bit_len().saturating_sub(self.bit_pos)
    }

    /// Read one bit.
    pub fn read_bit(&mut self) -> Result<u32, BitError> {
        if self.bit_pos >= self.bit_len() {
            return Err(BitError);
        }
        let byte = self.data[self.bit_pos / 8];
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Ok(((byte >> shift) & 1) as u32)
    }

    /// Read `bits` bits as an unsigned integer (MSB first).
    pub fn read_bits(&mut self, bits: u32) -> Result<u32, BitError> {
        if bits == 0 {
            return Ok(0);
        }
        if bits > 32 || self.remaining_bits() < bits as usize {
            return Err(BitError);
        }
        // Fast path: byte-aligned reads of whole bytes.
        if self.bit_pos.is_multiple_of(8) && bits.is_multiple_of(8) {
            let mut v = 0u32;
            for i in 0..(bits / 8) {
                v = (v << 8) | self.data[self.bit_pos / 8 + i as usize] as u32;
            }
            self.bit_pos += bits as usize;
            return Ok(v);
        }
        let mut v = 0u32;
        for _ in 0..bits {
            v = (v << 1) | self.read_bit()?;
        }
        Ok(v)
    }

    /// Read an unsigned Exp-Golomb `ue(v)` code.
    pub fn read_ue(&mut self) -> Result<u32, BitError> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(BitError);
            }
        }
        if zeros == 0 {
            return Ok(0);
        }
        let rest = self.read_bits(zeros)?;
        Ok((1u32 << zeros) - 1 + rest)
    }

    /// Read a signed Exp-Golomb `se(v)` code.
    pub fn read_se(&mut self) -> Result<i32, BitError> {
        let code = self.read_ue()?;
        if code % 2 == 1 {
            Ok(code.div_ceil(2) as i32)
        } else {
            Ok(-((code / 2) as i32))
        }
    }

    /// Skip to the next byte boundary.
    pub fn align(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
        if self.bit_pos > self.bit_len() {
            self.bit_pos = self.bit_len();
        }
    }

    /// True while more RBSP data remains (stop bit not yet reached). Stops at
    /// the trailing byte containing only the stop bit and zeros as well.
    pub fn more_rbsp_data(&self) -> bool {
        if self.bit_pos >= self.bit_len() {
            return false;
        }
        // Find the last nonzero byte; everything after it is trailing zero.
        let mut last_nonzero = None;
        for (i, &b) in self.data.iter().enumerate().rev() {
            if b != 0 {
                last_nonzero = Some(i);
                break;
            }
        }
        let Some(last) = last_nonzero else {
            return false;
        };
        // Stop bit is the least-significant 1-bit of the last nonzero byte.
        let stop_bit_index = last * 8 + (7 - self.data[last].trailing_zeros() as usize);
        self.bit_pos < stop_bit_index
    }
}

/// Convert an RBSP to an EBSP by inserting emulation prevention bytes
/// (`00 00 03` before any byte <= 3 that follows two zero bytes).
pub fn add_emulation_prevention(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len().saturating_add(rbsp.len() / 64 + 4));
    add_emulation_prevention_into(rbsp, &mut out);
    out
}

/// Append the emulation-prevention encoding of `rbsp` into `out` (clearing it
/// first). Lets callers reuse a buffer across frames with no allocation.
pub fn add_emulation_prevention_into(rbsp: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(rbsp.len().saturating_add(rbsp.len() / 64 + 4));
    let mut zeros = 0u32;
    for &b in rbsp {
        if zeros == 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
}

/// Remove emulation prevention bytes (`00 00 03` -> `00 00`).
pub fn remove_emulation_prevention(ebsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ebsp.len());
    remove_emulation_prevention_into(ebsp, &mut out);
    out
}

/// Append the emulation-prevention-decoded bytes of `ebsp` into `out`
/// (clearing it first). Lets callers reuse a buffer across frames.
pub fn remove_emulation_prevention_into(ebsp: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(ebsp.len());
    let mut zeros = 0u32;
    for &b in ebsp {
        if zeros == 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
}

/// Split an Annex-B byte stream into NAL units. Returned slices include the
/// NAL header byte and exclude start codes and trailing zero padding.
pub fn annexb_split(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let len = data.len();
    let mut i = 0usize;
    // Find the first start code.
    let mut nal_start = None;
    while i + 2 < len {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            nal_start = Some(i + 3);
            i += 3;
            break;
        }
        i += 1;
    }
    let Some(mut start) = nal_start else {
        return out;
    };
    loop {
        // Find the next start code.
        let mut j = start;
        let mut found = None;
        while j + 2 < len {
            if data[j] == 0 && data[j + 1] == 0 && data[j + 2] == 1 {
                found = Some(j);
                break;
            }
            j += 1;
        }
        let mut end = found.unwrap_or(len);
        // Zero bytes directly before a start code belong to its prefix.
        let min_end = start;
        while end > min_end && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            out.push(&data[start..end]);
        }
        match found {
            Some(p) => {
                start = p + 3;
                i = start;
            }
            None => break,
        }
    }
    let _ = i;
    out
}

/// Start-code prefix used for every NAL unit we write.
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Split a byte stream into start-code-delimited NAL units, keeping the NAL
/// header, returning owned slices (convenience for callers that need to keep
/// the data while mutating something else).
pub fn annexb_nal_types(data: &[u8]) -> Vec<u8> {
    annexb_split(data)
        .iter()
        .filter_map(|n| n.first().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_writer_reader_roundtrip() {
        let mut w = BitWriter::new();
        w.write_bit(true);
        w.write_bits(0b101, 3);
        w.write_bits(0xdead_beef, 32);
        w.write_ue(0);
        w.write_ue(1);
        w.write_ue(42);
        w.write_ue(1000);
        w.write_se(0);
        w.write_se(1);
        w.write_se(-1);
        w.write_se(123);
        w.write_se(-456);
        w.write_bits(7, 3);
        let bytes = w.into_vec();

        let mut r = BitReader::new(&bytes);
        assert_eq!(r.read_bit().unwrap(), 1);
        assert_eq!(r.read_bits(3).unwrap(), 0b101);
        assert_eq!(r.read_bits(32).unwrap(), 0xdead_beef);
        assert_eq!(r.read_ue().unwrap(), 0);
        assert_eq!(r.read_ue().unwrap(), 1);
        assert_eq!(r.read_ue().unwrap(), 42);
        assert_eq!(r.read_ue().unwrap(), 1000);
        assert_eq!(r.read_se().unwrap(), 0);
        assert_eq!(r.read_se().unwrap(), 1);
        assert_eq!(r.read_se().unwrap(), -1);
        assert_eq!(r.read_se().unwrap(), 123);
        assert_eq!(r.read_se().unwrap(), -456);
        assert_eq!(r.read_bits(3).unwrap(), 7);
    }

    #[test]
    fn exp_golomb_known_encodings() {
        let cases: &[(u32, &[u8])] = &[
            (0, &[0b1000_0000]),
            (1, &[0b0100_0000]),
            (2, &[0b0110_0000]),
            (3, &[0b0010_0000]),
            (4, &[0b0010_1000]),
            (5, &[0b0011_0000]),
            (6, &[0b0011_1000]),
        ];
        for &(v, bits) in cases {
            let mut w = BitWriter::new();
            w.write_ue(v);
            w.align_zero();
            let got = w.into_vec();
            assert_eq!(got[0], bits[0], "ue({v})");
        }
        let mut w = BitWriter::new();
        w.write_se(-1);
        w.align_zero();
        assert_eq!(w.into_vec()[0], 0b0110_0000);
    }

    #[test]
    fn adversarial_bitreader_never_panics() {
        // Random-ish garbage must not panic; reads return Err or values.
        let garbage = [0u8, 1, 2, 255, 0xff, 0x00, 0xaa, 0x55];
        for start in 0..=garbage.len() {
            for end in start..=garbage.len() {
                let slice = &garbage[start..end];
                let mut r = BitReader::new(slice);
                let _ = r.read_bit();
                let _ = r.read_bits(0);
                let _ = r.read_bits(1);
                let _ = r.read_bits(32);
                let _ = r.read_ue();
                let _ = r.read_se();
                r.align();
                let _ = r.more_rbsp_data();
                let _ = r.remaining_bits();
            }
        }
        // Oversized bit counts are rejected.
        let mut r = BitReader::new(&[0xff; 4]);
        assert!(r.read_bits(33).is_err());
        assert!(r.read_bits(64).is_err());
    }

    #[test]
    fn adversarial_emulation_prevention_large_input() {
        // A moderately large input must complete in bounded time and memory.
        let input = vec![0u8; 1 << 20];
        let e = add_emulation_prevention(&input);
        assert!(e.len() >= input.len());
        let r = remove_emulation_prevention(&e);
        assert_eq!(r, input);
    }

    #[test]
    fn adversarial_emulation_prevention_no_panic() {
        // Including all-zero and 00 00 03 patterns.
        let inputs: &[&[u8]] = &[
            &[],
            &[0],
            &[0, 0],
            &[0, 0, 0],
            &[0, 0, 1],
            &[0, 0, 2],
            &[0, 0, 3],
            &[0, 0, 4],
            &[0, 0, 0, 0, 0, 0, 0, 0],
            &[0, 0, 3, 0, 0, 3, 0, 0, 3],
        ];
        for inp in inputs {
            let e = add_emulation_prevention(inp);
            let r = remove_emulation_prevention(&e);
            assert_eq!(r, *inp);
        }
        // remove on arbitrary bytes never panics.
        for b in 0u8..=255 {
            let _ = remove_emulation_prevention(&[b; 16]);
        }
    }

    #[test]
    fn bitwriter_align_alias_and_rbsp_trailing() {
        let mut w = BitWriter::new();
        w.write_bits(0b101, 3);
        w.align();
        assert!(w.is_aligned());
        assert_eq!(w.as_bytes(), &[0b1010_0000]);
        let mut w2 = BitWriter::new();
        w2.write_bits(0b101, 3);
        w2.rbsp_trailing_bits();
        assert!(w2.is_aligned());
        // trailing stop bit + zeros.
        assert_eq!(w2.as_bytes(), &[0b1011_0000]);
    }

    #[test]
    fn bitio_zero_bit_fast_paths() {
        let mut w = BitWriter::new();
        w.write_bits(0xFFFF, 0);
        w.write_bit(false);
        assert_eq!(w.bit_len(), 1);
        let bytes = w.into_vec();
        let mut r = BitReader::new(&bytes);
        assert_eq!(r.read_bits(0).unwrap(), 0);
        assert_eq!(r.read_bit().unwrap(), 0);
    }

    #[test]
    fn bitio_ue_se_roundtrip() {
        for v in [0u32, 1, 2, 5, 100, 1000] {
            let mut w = BitWriter::new();
            w.write_ue(v);
            let b = w.into_vec();
            let mut r = BitReader::new(&b);
            assert_eq!(r.read_ue().unwrap(), v);
        }
        for v in [-5i32, -1, 0, 1, 5] {
            let mut w = BitWriter::new();
            w.write_se(v);
            let b = w.into_vec();
            let mut r = BitReader::new(&b);
            assert_eq!(r.read_se().unwrap(), v);
        }
    }

    #[test]
    fn bitio_read_past_end_errors() {
        let mut r = BitReader::new(&[0u8]);
        assert!(r.read_bits(9).is_err());
        let mut r = BitReader::new(&[]);
        assert!(r.read_bit().is_err());
        assert!(r.read_ue().is_err());
    }

    #[test]
    fn bitreader_more_rbsp_data() {
        // A buffer with trailing bits.
        let data = [0x80u8];
        let mut r = BitReader::new(&data);
        let _ = r.read_bit();
        // After consuming the stop bit, no more rbsp data.
        assert!(!r.more_rbsp_data());
    }

    #[test]
    fn adversarial_annexb_split_no_panic() {
        let inputs: &[&[u8]] = &[
            &[],
            &[0],
            &[0, 0],
            &[0, 0, 0],
            &[0, 0, 1],
            &[0, 0, 0, 1],
            &[0, 0, 0, 1, 0x67],
            &[0, 0, 1, 0, 0, 1],
        ];
        for inp in inputs {
            let _ = annexb_split(inp);
            let _ = annexb_nal_types(inp);
        }
        // Large input of zeros does not allocate excessively / panic.
        let big = vec![0u8; 1024];
        let _ = annexb_split(&big);
    }

    #[test]
    fn reader_rejects_truncation() {
        let mut r = BitReader::new(&[0x01]);
        assert_eq!(r.read_bits(8).unwrap(), 1);
        assert_eq!(r.read_bit(), Err(BitError));
        assert_eq!(r.read_bits(1), Err(BitError));
    }

    #[test]
    fn emulation_prevention_into_roundtrip() {
        let rbsp = vec![0u8, 0, 0, 1, 2, 3, 0, 0, 0, 4];
        let mut out = Vec::new();
        add_emulation_prevention_into(&rbsp, &mut out);
        let e = out.clone();
        assert_eq!(add_emulation_prevention(&rbsp), e);
        let mut back = Vec::new();
        remove_emulation_prevention_into(&e, &mut back);
        assert_eq!(back, rbsp);
        // Reuse: second call clears.
        add_emulation_prevention_into(&[5u8, 6], &mut out);
        assert_eq!(out, add_emulation_prevention(&[5u8, 6]));
    }

    #[test]
    fn emulation_prevention_roundtrip() {
        let rbsp = [0, 0, 0, 0, 1, 0, 0, 3, 0, 0, 2, 0, 0];
        let ebsp = add_emulation_prevention(&rbsp);
        assert_eq!(ebsp, [0, 0, 3, 0, 0, 3, 1, 0, 0, 3, 3, 0, 0, 3, 2, 0, 0]);
        assert_eq!(remove_emulation_prevention(&ebsp), rbsp);
        // A clean stream is unchanged.
        let plain = [0x67, 0x42, 0x00, 0x1e, 0xab];
        assert_eq!(add_emulation_prevention(&plain), plain);
        assert_eq!(remove_emulation_prevention(&plain), plain);
    }

    #[test]
    fn annexb_split_handles_3_and_4_byte_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 0xaa, 0, 0, 1, 0x68, 0xbb, 0xcc, 0, 0, 0, 0, 1, 0x65, 0xdd, 0, 0, 0,
            1, 0x41, 0xee, 0,
        ];
        let nals = annexb_split(&stream);
        assert_eq!(nals.len(), 4);
        assert_eq!(nals[0], &[0x67, 0xaa]);
        assert_eq!(nals[1], &[0x68, 0xbb, 0xcc]);
        assert_eq!(nals[2], &[0x65, 0xdd]);
        assert_eq!(nals[3], &[0x41, 0xee]);
        assert!(annexb_split(&[]).is_empty());
        assert!(annexb_split(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn trailing_bits_and_more_rbsp_data() {
        let mut w = BitWriter::new();
        w.write_bits(0b1010_1010, 8);
        w.rbsp_trailing_bits();
        let bytes = w.into_vec();
        assert_eq!(bytes, [0xaa, 0x80]);
        let r = BitReader::new(&bytes[..1]);
        assert!(r.more_rbsp_data());
        let mut r = BitReader::new(&bytes);
        assert_eq!(r.read_bits(8).unwrap(), 0xaa);
        assert!(!r.more_rbsp_data());
        let mut r = BitReader::new(&bytes);
        assert!(r.more_rbsp_data());
        let _ = r.read_bits(7).unwrap();
        assert!(r.more_rbsp_data());
        let _ = r.read_bit().unwrap();
        assert!(!r.more_rbsp_data());
    }

    #[test]
    fn bitwriter_write_bits_boundaries() {
        let mut w = BitWriter::new();
        // 0 bits is a no-op.
        w.write_bits(0, 0);
        assert!(w.as_bytes().is_empty());
        // Single bit.
        w.write_bit(true);
        w.write_bit(false);
        w.write_bits(0b101, 3);
        // Align and check length.
        w.align_zero();
        assert_eq!(w.as_bytes().len(), 1);
    }

    #[test]
    fn bitreader_read_bits_boundaries() {
        let bytes = [0xFF, 0x00];
        let mut r = BitReader::new(&bytes);
        assert_eq!(r.read_bits(1).unwrap(), 1);
        assert_eq!(r.read_bits(7).unwrap(), 0x7F);
        assert_eq!(r.read_bits(8).unwrap(), 0x00);
        // Reading past end returns error.
        let mut r2 = BitReader::new(&[]);
        assert!(r2.read_bits(1).is_err());
        assert!(r2.read_ue().is_err());
        assert!(r2.read_se().is_err());
    }

    #[test]
    fn annexb_split_and_types_edge_cases() {
        // Empty.
        assert!(annexb_split(&[]).is_empty());
        assert!(annexb_nal_types(&[]).is_empty());
        // Leading zeros without start code.
        let data = [0u8, 0, 0, 0, 0, 0];
        let _ = annexb_split(&data);
        let _ = annexb_nal_types(&data);
        // Mixed start codes.
        let mixed = [0, 0, 0, 1, 0x65, 1, 0, 0, 1, 0x67, 2];
        let parts = annexb_split(&mixed);
        assert_eq!(parts.len(), 2);
        let types = annexb_nal_types(&mixed);
        assert_eq!(types.len(), 2);
    }

    #[test]
    fn emulation_prevention_roundtrip_large() {
        // All 0x00 bytes.
        let zeros = vec![0u8; 256];
        let e = add_emulation_prevention(&zeros);
        let r = remove_emulation_prevention(&e);
        assert_eq!(r, zeros);
        // Pattern 00 00 00 repeated.
        let pat = [0u8; 100]
            .chunks(1)
            .flat_map(|_| [0u8, 0, 0])
            .collect::<Vec<_>>();
        let e = add_emulation_prevention(&pat);
        let r = remove_emulation_prevention(&e);
        assert_eq!(r, pat);
    }
}
