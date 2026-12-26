//! Negative acknowledgement.

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// NACK for missing fragments of one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Nack
pub struct Nack {
    /// Frame id.
    pub frame_id: u32,
    /// Missing fragment indices.
    pub indices: Vec<u16>,
}

impl Nack {
    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if self.indices.len() > u8::MAX as usize {
            return Err(Error::TooLarge(self.indices.len()));
        }
        let mut w = Writer::new(buf);
        w.u32(self.frame_id)?;
        w.u8(self.indices.len() as u8)?;
        for i in &self.indices {
            w.u16(*i)?;
        }
        Ok(w.finish())
    }

    /// decode
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let frame_id = r.u32()?;
        let count = r.u8()? as usize;
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push(r.u16()?);
        }
        r.finish()?;
        Ok(Nack { frame_id, indices })
    }
}
