//! Ping / Pong.

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Ping message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Ping
pub struct Ping {
    /// Nonce for matching.
    pub nonce: u32,
}

impl Ping {
    /// SIZE
    pub const SIZE: usize = 4;
    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u32(self.nonce)?;
        Ok(w.finish())
    }
    /// decode
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let nonce = r.u32()?;
        r.finish()?;
        Ok(Ping { nonce })
    }
}

/// Pong message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Pong
pub struct Pong {
    /// Nonce echoed from Ping.
    pub nonce: u32,
    /// Ping sender timestamp (low 32 bits µs) echoed.
    pub ping_timestamp: u32,
}

impl Pong {
    /// SIZE
    pub const SIZE: usize = 8;
    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u32(self.nonce)?;
        w.u32(self.ping_timestamp)?;
        Ok(w.finish())
    }
    /// decode
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let nonce = r.u32()?;
        let ping_timestamp = r.u32()?;
        r.finish()?;
        Ok(Pong {
            nonce,
            ping_timestamp,
        })
    }
}
