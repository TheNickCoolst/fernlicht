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
