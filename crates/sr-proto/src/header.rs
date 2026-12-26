//! Common packet header (16 bytes).

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Protocol version carried in the header.
pub const PROTOCOL_VERSION: u8 = 1;

/// Packet type byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
/// PacketType
pub enum PacketType {
    /// Video fragment (reliable-ish via NACK/FEC).
    VideoFragment = 1,
    /// Audio packet (Opus).
    Audio = 2,
    /// FEC parity shard.
    FecParity = 3,
    /// Reliable ordered control message.
    Control = 4,
    /// Input batch.
    Input = 5,
    /// Cursor position update.
    CursorPosition = 6,
    /// Cursor shape (sprite).
    CursorShape = 7,
    /// Receiver report (feedback).
    Feedback = 8,
    /// Negative acknowledgement.
    Nack = 9,
    /// Ping.
    Ping = 10,
    /// Pong.
    Pong = 11,
    /// Control-channel cumulative/selective ack.
    ControlAck = 12,
    /// Gamepad rumble packet.
    Rumble = 13,
}

impl PacketType {
    /// Convert a raw byte to a packet type.
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(PacketType::VideoFragment),
            2 => Ok(PacketType::Audio),
            3 => Ok(PacketType::FecParity),
            4 => Ok(PacketType::Control),
            5 => Ok(PacketType::Input),
            6 => Ok(PacketType::CursorPosition),
            7 => Ok(PacketType::CursorShape),
            8 => Ok(PacketType::Feedback),
            9 => Ok(PacketType::Nack),
            10 => Ok(PacketType::Ping),
            11 => Ok(PacketType::Pong),
            12 => Ok(PacketType::ControlAck),
            13 => Ok(PacketType::Rumble),
            _ => Err(Error::UnknownPacketType(v)),
        }
    }

    /// Raw byte value.
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

// Common header flags (bits 0..=4 defined; 5..=15 reserved, must be 0 on send).
/// Packet carries a keyframe video frame.
pub const FLAG_KEYFRAME: u16 = 1 << 0;
/// This is the last fragment of a video frame.
pub const FLAG_LAST_FRAGMENT: u16 = 1 << 1;
/// Packet is a retransmission.
pub const FLAG_RETRANSMIT: u16 = 1 << 2;
/// Packet is padding/probe traffic (not application data).
pub const FLAG_PADDING: u16 = 1 << 3;
/// Packet is an FEC parity shard.
pub const FLAG_FEC_PARITY: u16 = 1 << 4;

/// Fixed 16-byte header.
///
/// # Examples
///
/// ```
/// use sr_proto::Header;
/// let h = Header { version: 1, packet_type: 1, flags: 0, session_id: 7, seq: 1, timestamp_us: 1000 };
/// let mut buf = [0u8; Header::SIZE];
/// h.encode(&mut buf).unwrap();
/// let (h2, _) = Header::decode(&buf).unwrap();
/// assert_eq!(h, h2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Protocol version (must equal [`PROTOCOL_VERSION`]).
    pub version: u8,
    /// Packet type.
    pub packet_type: u8,
    /// Flags bitmask.
    pub flags: u16,
    /// Session id.
    pub session_id: u32,
    /// Transport sequence number (wrapping).
    pub seq: u32,
    /// Sender timestamp in microseconds, low 32 bits (wrapping).
    pub timestamp_us: u32,
}

impl Header {
    /// Size of the encoded header in bytes.
    pub const SIZE: usize = 16;

    /// Encode into `buf` (must have at least `SIZE` bytes). Returns bytes written.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u8(self.version)?;
        w.u8(self.packet_type)?;
        w.u16(self.flags)?;
        w.u32(self.session_id)?;
        w.u32(self.seq)?;
        w.u32(self.timestamp_us)?;
        Ok(w.finish())
    }

    /// Decode from `buf`. Returns header and the remaining payload slice.
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8])> {
        if buf.len() < Self::SIZE {
            return Err(Error::UnexpectedEof {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut r = Reader::new(buf);
        let version = r.u8()?;
        if version != PROTOCOL_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let packet_type = r.u8()?;
        // validate packet type
        let _ = PacketType::from_u8(packet_type)?;
        let flags = r.u16()?;
        let session_id = r.u32()?;
        let seq = r.u32()?;
        let timestamp_us = r.u32()?;
        let rest = &buf[Self::SIZE..];
        Ok((
            Header {
                version,
                packet_type,
                flags,
                session_id,
                seq,
                timestamp_us,
            },
            rest,
        ))
    }
}
