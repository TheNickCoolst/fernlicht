//! Control-channel ack.

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Cumulative + selective ack for control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// ControlAck
pub struct ControlAck {
    /// Highest contiguous received seq + 1.
    pub cum_ack: u32,
    /// Base seq for the selective ack bitmap.
    pub sack_base: u32,
    /// Selective ack bits for `sack_base..sack_base+64`.
    pub sack_bits: u64,
}

impl ControlAck {
    /// SIZE
    pub const SIZE: usize = 4 + 4 + 8;

    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u32(self.cum_ack)?;
        w.u32(self.sack_base)?;
        w.u64(self.sack_bits)?;
        Ok(w.finish())
    }

    /// decode
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let cum_ack = r.u32()?;
        let sack_base = r.u32()?;
        let sack_bits = r.u64()?;
        r.finish()?;
        Ok(ControlAck {
            cum_ack,
            sack_base,
            sack_bits,
        })
    }
}
