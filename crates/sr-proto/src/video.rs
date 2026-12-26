//! Video fragment encode/decode.

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// A borrowed video fragment (zero-copy payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// VideoFragment
pub struct VideoFragment<'a> {
    /// Stream id.
    pub stream_id: u8,
    /// Frame id.
    pub frame_id: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Original (unfragmented) frame length in bytes.
    pub orig_len: u32,
    /// Fragment index (0-based).
    pub frag_index: u16,
    /// Total fragment count.
    pub frag_count: u16,
    /// Byte offset of this fragment's payload within the original frame.
    pub frag_offset: u32,
    /// FEC group id.
    pub fec_group_id: u16,
    /// Shard index within the FEC group.
    pub fec_shard_index: u8,
    /// Data shard count in the FEC group.
    pub fec_data_count: u8,
    /// Parity shard count in the FEC group.
    pub fec_parity_count: u8,
    /// Fragment payload bytes (borrowed).
    pub data: &'a [u8],
}

impl<'a> VideoFragment<'a> {
    /// Size of the fixed fragment header (excluding common header and payload).
    pub const HEADER_SIZE: usize = 30;

    /// Encoded size for the given payload length.
    pub fn encoded_len(payload_len: usize) -> usize {
        Self::HEADER_SIZE + payload_len
    }

    /// Encode into `buf`. Returns bytes written.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        let need = Self::encoded_len(self.data.len());
        if buf.len() < need {
            return Err(Error::BufferTooSmall {
                need,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u8(self.stream_id)?;
        w.u32(self.frame_id)?;
        w.u64(self.pts_us)?;
        w.u32(self.orig_len)?;
        w.u16(self.frag_index)?;
        w.u16(self.frag_count)?;
        w.u32(self.frag_offset)?;
        w.u16(self.fec_group_id)?;
        w.u8(self.fec_shard_index)?;
        w.u8(self.fec_data_count)?;
        w.u8(self.fec_parity_count)?;
        w.slice(self.data)?;
        Ok(w.finish())
    }

    /// Decode from `payload` (the bytes after the common header).
    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let stream_id = r.u8()?;
        let frame_id = r.u32()?;
        let pts_us = r.u64()?;
        let orig_len = r.u32()?;
        let frag_index = r.u16()?;
        let frag_count = r.u16()?;
        let frag_offset = r.u32()?;
        let fec_group_id = r.u16()?;
        let fec_shard_index = r.u8()?;
        let fec_data_count = r.u8()?;
        let fec_parity_count = r.u8()?;
        let data = r.bytes(r.remaining())?;
        r.finish()?;
        if frag_count == 0 {
            return Err(Error::InvalidValue("frag_count must be > 0"));
        }
        if frag_index >= frag_count {
            return Err(Error::InvalidValue("frag_index >= frag_count"));
        }
        // Placement must fit within orig_len without overflow.
        let end = match (frag_offset as u64).checked_add(data.len() as u64) {
            Some(v) => v,
            None => return Err(Error::InvalidValue("fragment placement overflow")),
        };
        if end > orig_len as u64 {
            return Err(Error::InvalidValue("fragment placement exceeds orig_len"));
        }
        Ok(VideoFragment {
            stream_id,
            frame_id,
            pts_us,
            orig_len,
            frag_index,
            frag_count,
            frag_offset,
            fec_group_id,
            fec_shard_index,
            fec_data_count,
            fec_parity_count,
            data,
        })
    }
}
