//! Top-level packet parse/encode helpers.

use crate::error::{Error, Result};
use crate::header::{Header, PacketType, PROTOCOL_VERSION};
use crate::wire::Writer;

/// A parsed packet borrowing its payload from the input buffer.
///
/// # Examples
///
/// ```
/// use sr_proto::{Packet, PacketType};
/// let mut buf = [0u8; 64];
/// let n = Packet::encode(&mut buf, PacketType::Ping, 0, 1, 1, 1000, b"").unwrap();
/// let p = Packet::parse(&buf[..n]).unwrap();
/// assert_eq!(p.header.session_id, 1);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Packet<'a> {
    /// Parsed header.
    pub header: Header,
    /// Payload bytes after the header.
    pub payload: &'a [u8],
}

impl<'a> Packet<'a> {
    /// Parse a packet from `buf`.
    pub fn parse(buf: &'a [u8]) -> Result<Self> {
        let (header, payload) = Header::decode(buf)?;
        Ok(Packet { header, payload })
    }

    /// Encode a packet: header + payload into `buf`. Returns bytes written.
    pub fn encode(
        buf: &mut [u8],
        packet_type: PacketType,
        flags: u16,
        session_id: u32,
        seq: u32,
        timestamp_us: u32,
        payload: &[u8],
    ) -> Result<usize> {
        let total = match Header::SIZE.checked_add(payload.len()) {
            Some(v) => v,
            None => {
                return Err(Error::BufferTooSmall {
                    need: usize::MAX,
                    have: buf.len(),
                })
            }
        };
        if buf.len() < total {
            return Err(Error::BufferTooSmall {
                need: total,
                have: buf.len(),
            });
        }
        let header = Header {
            version: PROTOCOL_VERSION,
            packet_type: packet_type.as_u8(),
            flags,
            session_id,
            seq,
            timestamp_us,
        };
        let mut pos = header.encode(buf)?;
        let mut w = Writer::new(&mut buf[pos..]);
        w.slice(payload)?;
        pos = Header::SIZE + w.finish();
        Ok(pos)
    }

    /// Convenience: packet type of this packet.
    pub fn packet_type(&self) -> Result<PacketType> {
        PacketType::from_u8(self.header.packet_type)
    }
}
