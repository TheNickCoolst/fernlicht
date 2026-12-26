//! Audio packet (Opus payload).

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Audio packet with borrowed Opus payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// AudioPacket
pub struct AudioPacket<'a> {
    /// Audio sequence number.
    pub audio_seq: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Opus payload bytes (borrowed).
    pub payload: &'a [u8],
}

impl<'a> AudioPacket<'a> {
    /// Encoded size.
    pub fn encoded_len(payload_len: usize) -> usize {
        4 + 8 + payload_len
    }

    /// Encode into `buf`.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::encoded_len(self.payload.len()) {
            return Err(Error::BufferTooSmall {
                need: Self::encoded_len(self.payload.len()),
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u32(self.audio_seq)?;
        w.u64(self.pts_us)?;
        w.slice(self.payload)?;
        Ok(w.finish())
    }

    /// Decode from payload bytes.
    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let audio_seq = r.u32()?;
        let pts_us = r.u64()?;
        let payload = r.bytes(r.remaining())?;
        r.finish()?;
        Ok(AudioPacket {
            audio_seq,
            pts_us,
            payload,
        })
    }
}
