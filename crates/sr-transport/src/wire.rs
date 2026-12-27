//! Private datagram header used until `sr-proto` publishes its wire API.
//!
//! Layout (little endian, 32 bytes):
//!
//! ```text
//! 0      magic 0x53
//! 1      version 1
//! 2      kind
//! 3      flags (bit0 keyframe, bit1 last fragment, bit2 video id in ping)
//! 4..8   seq        (datagram sequence, for feedback)
//! 8..12  frame_id   (video frame id / audio seq / input seq / control seq / ping id)
//! 12..20 pts_us
//! 20..22 frag_index
//! 22..24 frag_count
//! 24..26 payload_len
//! 26..30 aux        (FEC metadata / last video frame on a ping)
//! 30..32 reserved
//! ```

/// Fixed header size.
pub const HEADER_LEN: usize = 32;
/// Header magic byte.
pub const MAGIC: u8 = 0x53;
/// Header version.
pub const VERSION: u8 = 1;
/// Keyframe flag.
pub const FLAG_KEYFRAME: u8 = 0x01;
/// Last-fragment flag.
pub const FLAG_LAST: u8 = 0x02;
/// This ping carries the last video frame id in aux. Older peers ignore both.
pub const FLAG_VIDEO_ID: u8 = 0x04;

/// Logical packet kind / channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Kind {
    /// Video data fragment.
    #[default]
    Video = 1,
    /// FEC parity shard for a group of video fragments.
    VideoParity = 2,
    /// Audio packet.
    Audio = 3,
    /// Input packet with redundant recent events.
    Input = 4,
    /// Reliable control message.
    Control = 5,
    /// Cumulative control acknowledgement.
    Ack = 6,
    /// Negative acknowledgement for missing video fragments.
    Nack = 7,
    /// RTT probe.
    Ping = 8,
    /// RTT reply.
    Pong = 9,
    /// Request for a sound packet that did not come.
    SoundNack = 10,
    /// "Can you hear me here?" The answer goes back the same way, whichever way
    /// is in use.
    Way = 11,
    /// The answer to that.
    WayOpen = 12,
}

impl Kind {
    /// Parse a kind byte.
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Video,
            2 => Kind::VideoParity,
            3 => Kind::Audio,
            4 => Kind::Input,
            5 => Kind::Control,
            6 => Kind::Ack,
            7 => Kind::Nack,
            8 => Kind::Ping,
            9 => Kind::Pong,
            10 => Kind::SoundNack,
            11 => Kind::Way,
            12 => Kind::WayOpen,
            _ => return None,
        })
    }
}

/// Decoded datagram header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Header {
    /// Packet kind.
    pub kind: Kind,
    /// Flag bits.
    pub flags: u8,
    /// Datagram sequence.
    pub seq: u32,
    /// Frame id or channel-specific sequence.
    pub frame_id: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Fragment index within the frame or FEC group start.
    pub frag_index: u16,
    /// Fragment count or FEC group data shard count.
    pub frag_count: u16,
    /// Payload length in bytes (after the header, before the AEAD tag).
    pub payload_len: u16,
    /// Auxiliary field (FEC metadata or last video frame id).
    pub aux: u32,
}

impl Header {
    /// Encode into `out`, returning the number of bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < HEADER_LEN {
            return None;
        }
        out[0] = MAGIC;
        out[1] = VERSION;
        out[2] = self.kind as u8;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..12].copy_from_slice(&self.frame_id.to_le_bytes());
        out[12..20].copy_from_slice(&self.pts_us.to_le_bytes());
        out[20..22].copy_from_slice(&self.frag_index.to_le_bytes());
        out[22..24].copy_from_slice(&self.frag_count.to_le_bytes());
        out[24..26].copy_from_slice(&self.payload_len.to_le_bytes());
        out[26..30].copy_from_slice(&self.aux.to_le_bytes());
        out[30] = 0;
        out[31] = 0;
        Some(HEADER_LEN)
    }

    /// Decode from the start of `buf`.
    pub fn decode(buf: &[u8]) -> Option<Header> {
        if buf.len() < HEADER_LEN || buf[0] != MAGIC || buf[1] != VERSION {
            return None;
        }
        let kind = Kind::from_u8(buf[2])?;
        let seq = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let frame_id = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let mut pts = [0u8; 8];
        pts.copy_from_slice(&buf[12..20]);
        let pts_us = u64::from_le_bytes(pts);
        let frag_index = u16::from_le_bytes([buf[20], buf[21]]);
        let frag_count = u16::from_le_bytes([buf[22], buf[23]]);
        let payload_len = u16::from_le_bytes([buf[24], buf[25]]);
        let aux = u32::from_le_bytes([buf[26], buf[27], buf[28], buf[29]]);
        Some(Header {
            kind,
            flags: buf[3],
            seq,
            frame_id,
            pts_us,
            frag_index,
            frag_count,
            payload_len,
            aux,
        })
    }
}

/// Compact steady-state header size (saves 24 bytes / 75% vs [`HEADER_LEN`]).
pub const COMPACT_HEADER_LEN: usize = 8;
/// Magic byte distinguishing an 8-byte [`CompactHeader`] from [`Header`].
pub const COMPACT_MAGIC: u8 = 0x54;

/// Compact 8-byte datagram header for steady-state packets (single-packet
/// audio, input, ACK, ping/pong, or small video frames) once both peers agree
/// on compact framing. Full 32-bit `seq`/`frame_id` are reconstructed via
/// wrapping 16-bit deltas from the receiver's last seen value.
///
/// Layout (little endian, 8 bytes):
/// ```text
/// 0      magic 0x54
/// 1      kind (low 4 bits) | flags (high 4 bits)
/// 2..4   seq_lo      (low 16 bits of datagram seq)
/// 4..6   frame_lo    (low 16 bits of frame_id / audio seq / input seq)
/// 6..8   payload_len (exact payload bytes after header, before AEAD tag)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompactHeader {
    /// Packet kind (values 1..=12 fit in 4 bits).
    pub kind: Kind,
    /// Low 4 flag bits (`FLAG_KEYFRAME | FLAG_LAST | FLAG_VIDEO_ID`).
    pub flags: u8,
    /// Low 16 bits of datagram sequence number.
    pub seq_lo: u16,
    /// Low 16 bits of frame/channel sequence number.
    pub frame_lo: u16,
    /// Payload length in bytes (after header, before AEAD tag).
    pub payload_len: u16,
}

impl CompactHeader {
    /// Convert a full [`Header`] when it needs no fragmentation, `pts_us`, or `aux`.
    pub fn from_header(h: &Header) -> Option<Self> {
        let kind_bits = h.kind as u8;
        if kind_bits > 0x0F || (h.flags & 0xF0) != 0 {
            return None;
        }
        if h.frag_index != 0 || h.frag_count > 1 || h.pts_us != 0 || h.aux != 0 {
            return None;
        }
        Some(CompactHeader {
            kind: h.kind,
            flags: h.flags,
            seq_lo: h.seq as u16,
            frame_lo: h.frame_id as u16,
            payload_len: h.payload_len,
        })
    }

    /// Encode into `out`, returning [`COMPACT_HEADER_LEN`].
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let kind_bits = self.kind as u8;
        if out.len() < COMPACT_HEADER_LEN || kind_bits > 0x0F || (self.flags & 0xF0) != 0 {
            return None;
        }
        out[0] = COMPACT_MAGIC;
        out[1] = (kind_bits & 0x0F) | ((self.flags & 0x0F) << 4);
        out[2..4].copy_from_slice(&self.seq_lo.to_le_bytes());
        out[4..6].copy_from_slice(&self.frame_lo.to_le_bytes());
        out[6..8].copy_from_slice(&self.payload_len.to_le_bytes());
        Some(COMPACT_HEADER_LEN)
    }

    /// Decode from the start of `buf`.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < COMPACT_HEADER_LEN || buf[0] != COMPACT_MAGIC {
            return None;
        }
        let kind = Kind::from_u8(buf[1] & 0x0F)?;
        let flags = buf[1] >> 4;
        let seq_lo = u16::from_le_bytes([buf[2], buf[3]]);
        let frame_lo = u16::from_le_bytes([buf[4], buf[5]]);
        let payload_len = u16::from_le_bytes([buf[6], buf[7]]);
        Some(CompactHeader {
            kind,
            flags,
            seq_lo,
            frame_lo,
            payload_len,
        })
    }

    /// Expand back to a full [`Header`] using the receiver's last seen 32-bit
    /// `last_seq` and `last_frame_id` for wrapping upper-bit recovery.
    pub fn expand(&self, last_seq: u32, last_frame_id: u32) -> Header {
        Header {
            kind: self.kind,
            flags: self.flags,
            seq: unwrap_u16(last_seq, self.seq_lo),
            frame_id: unwrap_u16(last_frame_id, self.frame_lo),
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: self.payload_len,
            aux: 0,
        }
    }
}

/// Recover the nearest 32-bit value whose low 16 bits match `lo` relative to `reference`.
#[inline]
fn unwrap_u16(reference: u32, lo: u16) -> u32 {
    let delta = lo.wrapping_sub(reference as u16) as i16;
    reference.wrapping_add(i32::from(delta) as u32)
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    #[test]
    fn compact_header_roundtrips_and_saves_24_bytes() {
        assert_eq!(HEADER_LEN - COMPACT_HEADER_LEN, 24);
        let h = Header {
            kind: Kind::Audio,
            flags: FLAG_LAST,
            seq: 0x1234_5678,
            frame_id: 0x0001_FFFF,
            frag_count: 1,
            payload_len: 160,
            ..Header::default()
        };
        let c = CompactHeader::from_header(&h).unwrap();
        let mut buf = [0u8; COMPACT_HEADER_LEN];
        assert_eq!(c.encode(&mut buf), Some(COMPACT_HEADER_LEN));
        let decoded = CompactHeader::decode(&buf).unwrap();
        assert_eq!(decoded, c);
        assert_eq!(decoded.expand(0x1234_5670, 0x0001_FFFA), h);
        // Reject full header magic, short buffers, and fragmented/timestamped headers.
        let mut full = [0u8; HEADER_LEN];
        h.encode(&mut full);
        assert!(CompactHeader::decode(&full).is_none());
        assert!(CompactHeader::decode(&buf[..COMPACT_HEADER_LEN - 1]).is_none());
        assert!(CompactHeader::from_header(&Header { frag_count: 2, ..h }).is_none());
        assert!(CompactHeader::from_header(&Header { pts_us: 42, ..h }).is_none());
        // Wrap-around across u16 boundary.
        assert_eq!(unwrap_u16(0x0000_FFFF, 0x0002), 0x0001_0002);
        assert_eq!(unwrap_u16(0x0001_0002, 0xFFFF), 0x0000_FFFF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = Header {
            kind: Kind::Video,
            flags: FLAG_KEYFRAME | FLAG_LAST,
            seq: 42,
            frame_id: 7,
            pts_us: 123_456_789,
            frag_index: 3,
            frag_count: 10,
            payload_len: 1150,
            aux: 2,
        };
        let mut buf = [0u8; HEADER_LEN];
        assert_eq!(h.encode(&mut buf), Some(HEADER_LEN));
        assert_eq!(Header::decode(&buf), Some(h));
    }

    #[test]
    fn short_and_bad_headers_rejected() {
        assert!(Header::decode(&[]).is_none());
        assert!(Header::decode(&[0u8; HEADER_LEN]).is_none());
        let mut buf = [0u8; HEADER_LEN];
        buf[0] = MAGIC;
        buf[1] = VERSION;
        buf[2] = 99;
        assert!(Header::decode(&buf).is_none());
        buf[2] = Kind::Audio as u8;
        assert!(Header::decode(&buf).is_some());
    }

    #[test]
    fn encode_needs_space() {
        let h = Header::default();
        let mut buf = [0u8; 8];
        assert!(h.encode(&mut buf).is_none());
    }

    #[test]
    fn from_u8_covers_all_variants() {
        for v in 1u8..=12 {
            assert!(Kind::from_u8(v).is_some(), "kind {} should parse", v);
        }
        assert!(Kind::from_u8(0).is_none());
        assert!(Kind::from_u8(13).is_none());
        assert!(Kind::from_u8(255).is_none());
    }

    #[test]
    fn default_header_roundtrips() {
        let h = Header::default();
        let mut buf = [0u8; HEADER_LEN];
        assert_eq!(h.encode(&mut buf), Some(HEADER_LEN));
        assert_eq!(Header::decode(&buf), Some(h));
    }

    #[test]
    fn roundtrip_all_kinds() {
        for k in [
            Kind::Video,
            Kind::VideoParity,
            Kind::Audio,
            Kind::Input,
            Kind::Control,
            Kind::Ack,
            Kind::Nack,
            Kind::Ping,
            Kind::Pong,
        ] {
            let h = Header {
                kind: k,
                flags: 0xFF,
                seq: u32::MAX,
                frame_id: 1,
                pts_us: u64::MAX,
                frag_index: u16::MAX,
                frag_count: u16::MAX,
                payload_len: u16::MAX,
                aux: u32::MAX,
            };
            let mut buf = [0u8; HEADER_LEN];
            assert_eq!(h.encode(&mut buf), Some(HEADER_LEN));
            assert_eq!(Header::decode(&buf), Some(h));
        }
    }

    #[test]
    fn decode_rejects_bad_magic_and_version() {
        let h = Header::default();
        let mut buf = [0u8; HEADER_LEN];
        h.encode(&mut buf);
        buf[0] = 0x00;
        assert!(Header::decode(&buf).is_none());
        buf[0] = MAGIC;
        buf[1] = 0;
        assert!(Header::decode(&buf).is_none());
        buf[1] = VERSION;
        assert!(Header::decode(&buf).is_some());
    }

    #[test]
    fn decode_rejects_short() {
        for n in 0..HEADER_LEN {
            assert!(Header::decode(&vec![0u8; n]).is_none());
        }
    }

    #[test]
    fn encode_into_larger_buffer() {
        let h = Header::default();
        let mut buf = [0u8; HEADER_LEN + 100];
        assert_eq!(h.encode(&mut buf), Some(HEADER_LEN));
    }

    #[test]
    fn encode_flags_preserved() {
        let h = Header {
            flags: FLAG_KEYFRAME | FLAG_LAST,
            ..Header::default()
        };
        let mut buf = [0u8; HEADER_LEN];
        h.encode(&mut buf);
        let d = Header::decode(&buf).unwrap();
        assert_eq!(d.flags, FLAG_KEYFRAME | FLAG_LAST);
    }
}
