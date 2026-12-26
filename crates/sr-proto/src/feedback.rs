//! Receiver report (TWCC-like feedback).

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Maximum statuses in one report.
pub const MAX_STATUSES: usize = 1024;

/// One packet status entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// PacketStatus
pub struct PacketStatus {
    /// True if received.
    pub received: bool,
    /// Arrival delta in 250 µs units from previous received packet (or recv_time for first).
    /// Only meaningful when `received` is true.
    pub delta_250us: u32,
}

/// Receiver report.
#[derive(Debug, Clone, PartialEq, Eq)]
/// ReceiverReport
pub struct ReceiverReport {
    /// First seq covered.
    pub base_seq: u16,
    /// Monotonic feedback sequence.
    pub feedback_seq: u32,
    /// Receiver monotonic clock at emit time (µs).
    pub recv_time_us: u64,
    /// Statuses in seq order (one per seq in base_seq..base_seq+count).
    pub statuses: Vec<PacketStatus>,
}

impl ReceiverReport {
    /// Encoded size in bytes.
    pub fn encoded_len(&self) -> usize {
        let bitmap_bytes = self.statuses.len().div_ceil(8);
        let mut n = 2 + 4 + 8 + 2 + bitmap_bytes;
        for st in &self.statuses {
            if st.received {
                n += crate::wire::varint_len(st.delta_250us);
            }
        }
        n
    }

    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if self.statuses.len() > MAX_STATUSES {
            return Err(Error::TooLarge(self.statuses.len()));
        }
        let bitmap_bytes = self.statuses.len().div_ceil(8);
        let mut bitmap = [0u8; MAX_STATUSES / 8];
        for (i, st) in self.statuses.iter().enumerate() {
            if st.received {
                bitmap[i / 8] |= 1 << (i % 8);
            }
        }
        let mut w = Writer::new(buf);
        w.u16(self.base_seq)?;
        w.u32(self.feedback_seq)?;
        w.u64(self.recv_time_us)?;
        w.u16(self.statuses.len() as u16)?;
        w.slice(&bitmap[..bitmap_bytes])?;
        for st in &self.statuses {
            if st.received {
                w.varint_u32(st.delta_250us)?;
            }
        }
        Ok(w.finish())
    }

    /// decode
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let base_seq = r.u16()?;
        let feedback_seq = r.u32()?;
        let recv_time_us = r.u64()?;
        let count = r.u16()? as usize;
        if count == 0 || count > MAX_STATUSES {
            return Err(Error::InvalidValue("status_count out of range"));
        }
        let bitmap_bytes = count.div_ceil(8);
        if bitmap_bytes > r.remaining() {
            return Err(Error::TooLarge(bitmap_bytes));
        }
        let bitmap = r.bytes(bitmap_bytes)?;
        let mut statuses = Vec::with_capacity(count);
        for i in 0..count {
            let received = (bitmap[i / 8] >> (i % 8)) & 1 != 0;
            let delta = if received { r.varint_u32()? } else { 0 };
            statuses.push(PacketStatus {
                received,
                delta_250us: delta,
            });
        }
        r.finish()?;
        Ok(ReceiverReport {
            base_seq,
            feedback_seq,
            recv_time_us,
            statuses,
        })
    }
}
