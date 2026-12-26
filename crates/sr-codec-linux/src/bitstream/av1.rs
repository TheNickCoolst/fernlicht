//! AV1 OBU packed header writers.
//!
//! AV1 does not use Annex-B start codes; instead it carries OBU (Open Bitstream
//! Unit) payloads prefixed by a header and a LEB128 size. These helpers build
//! the framing that the encoder produces and the decoder consumes.

/// OBU types.
pub const OBU_SEQUENCE_HEADER: u8 = 1;
/// OBU type: temporal delimiter.
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
/// OBU type: frame header.
pub const OBU_FRAME_HEADER: u8 = 3;
/// OBU type: tile group.
pub const OBU_TILE_GROUP: u8 = 4;
/// OBU type: metadata.
pub const OBU_METADATA: u8 = 5;
/// OBU type: frame.
pub const OBU_FRAME: u8 = 6;
/// OBU type: redundant frame header.
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
/// OBU type: tile list.
pub const OBU_TILE_LIST: u8 = 8;
/// OBU type: padding.
pub const OBU_PADDING: u8 = 15;

/// Build an OBU header byte.
///
/// `obu_type` is the 4-bit OBU type. `extension` sets the extension flag.
/// `has_size` sets the size-field-present flag (always true for our output).
pub fn obu_header(obu_type: u8, extension: bool, has_size: bool) -> u8 {
    let mut b = (obu_type & 0x0F) << 3;
    if extension {
        b |= 0x04;
    }
    if has_size {
        b |= 0x02;
    }
    b
}

/// Append an unsigned LEB128 value to `out`.
pub fn write_leb128(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Read an unsigned LEB128 value from `data` starting at `pos`.
/// Returns `(value, bytes_consumed)` or `None` on truncation/overflow.
pub fn read_leb128(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    let mut i = pos;
    loop {
        if i >= data.len() || shift >= 63 {
            return None;
        }
        let byte = data[i];
        i += 1;
        result |= ((byte & 0x7F) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some((result, i - pos));
        }
        shift += 7;
    }
}

/// Pack a payload into a complete OBU with a size field.
pub fn pack_obu(obu_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push(obu_header(obu_type, false, true));
    write_leb128(&mut out, payload.len() as u64);
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_type() {
        for t in 0..=15u8 {
            let h = obu_header(t, false, true);
            assert_eq!((h >> 3) & 0x0F, t);
            assert_eq!(h & 0x02, 0x02);
        }
    }

    #[test]
    fn leb128_roundtrip() {
        for &v in &[0u64, 1, 127, 128, 1000, 1 << 20, u32::MAX as u64] {
            let mut buf = Vec::new();
            write_leb128(&mut buf, v);
            let (got, n) = read_leb128(&buf, 0).unwrap();
            assert_eq!(got, v);
            assert_eq!(n, buf.len());
        }
    }

    #[test]
    fn pack_obu_has_size() {
        let payload = [1u8, 2, 3];
        let obu = pack_obu(OBU_TEMPORAL_DELIMITER, &payload);
        assert_eq!((obu[0] >> 3) & 0x0F, OBU_TEMPORAL_DELIMITER);
        let (size, n) = read_leb128(&obu, 1).unwrap();
        assert_eq!(size, payload.len() as u64);
        assert_eq!(&obu[1 + n..], &payload);
    }

    #[test]
    fn truncated_leb128_returns_none() {
        // continuation bit set but no following byte
        assert!(read_leb128(&[0x80], 0).is_none());
    }
}
