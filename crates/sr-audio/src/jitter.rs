//! Adaptive jitter buffer for audio packets.

use bytes::Bytes;
use sr_core::{AudioFrame, Error, Result};
use std::collections::BTreeMap;

/// Maximum number of packets the jitter buffer may hold (security bound).
pub const MAX_JITTER_PACKETS: usize = 256;
/// Maximum bytes in a single packet (must exceed Opus max packet size).
pub const MAX_PACKET_BYTES: usize = 8192;

/// One buffered audio packet.
#[derive(Debug, Clone)]
pub struct JitterFrame {
    /// Sequence number (monotonic, may wrap).
    pub seq: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Encoded (Opus) or PCM payload.
    pub data: Vec<u8>,
}

/// Adaptive jitter buffer with drift compensation.
pub struct JitterBuffer {
    capacity: usize,
    target_depth: usize,
    byte_limit: usize,
    packets: BTreeMap<u32, JitterFrame>,
    buffered_bytes: usize,
    next_seq: Option<u32>,
    /// Consecutive misses for PLC.
    misses: u32,
}

impl JitterBuffer {
    /// Create a buffer holding at most `capacity` packets, targeting `target_depth`.
    pub fn new(capacity: usize, target_depth: usize) -> Self {
        let capacity = capacity.clamp(1, MAX_JITTER_PACKETS);
        let target_depth = target_depth.min(capacity);
        let byte_limit = capacity * MAX_PACKET_BYTES;
        Self {
            capacity,
            target_depth,
            byte_limit,
            packets: BTreeMap::new(),
            buffered_bytes: 0,
            next_seq: None,
            misses: 0,
        }
    }

    /// Default buffer: 20 packets capacity, 2 target (low-latency).
    /// At 10 ms per frame this targets ~20 ms of buffering.
    pub fn default_buffer() -> Self {
        Self::new(20, 2)
    }

    /// Validate and insert a packet. Drops oldest when full.
    pub fn push(&mut self, frame: JitterFrame) -> Result<()> {
        if frame.data.len() > MAX_PACKET_BYTES {
            return Err(Error::invalid_argument("jitter packet too large"));
        }
        // Enforce byte limit by dropping oldest until there is room.
        while (self.buffered_bytes + frame.data.len() > self.byte_limit
            || self.packets.len() >= self.capacity)
            && !self.packets.is_empty()
        {
            // Drop the oldest packet.
            if let Some((&k, v)) = self.packets.iter().next() {
                let len = v.data.len();
                self.packets.remove(&k);
                self.buffered_bytes = self.buffered_bytes.saturating_sub(len);
                if self.next_seq == Some(k) {
                    self.next_seq = Some(k.wrapping_add(1));
                }
            } else {
                break;
            }
        }
        if self.buffered_bytes + frame.data.len() > self.byte_limit {
            return Err(Error::invalid_argument("jitter buffer byte limit exceeded"));
        }
        // Replace duplicate seq.
        let frame_len = frame.data.len();
        let frame_seq = frame.seq;
        if let Some(old) = self.packets.insert(frame_seq, frame) {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(old.data.len());
        }
        self.buffered_bytes = self.buffered_bytes.saturating_add(frame_len);
        if self.next_seq.is_none() {
            self.next_seq = Some(frame_seq);
        }
        Ok(())
    }

    /// Pop the next packet in sequence order. Returns `None` if missing (PLC).
    pub fn pop(&mut self) -> Option<JitterFrame> {
        // Drift compensation: if buffered above target, drop oldest sooner to
        // keep playback latency low.
        while self.packets.len() > self.target_depth + 2 && !self.packets.is_empty() {
            if let Some((&k, v)) = self.packets.iter().next() {
                let len = v.data.len();
                self.packets.remove(&k);
                self.buffered_bytes = self.buffered_bytes.saturating_sub(len);
                // Advance expected seq past dropped packet.
                self.next_seq = Some(k.wrapping_add(1));
            } else {
                break;
            }
        }
        let seq = self.next_seq?;
        if let Some(f) = self.packets.remove(&seq) {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(f.data.len());
            self.next_seq = Some(seq.wrapping_add(1));
            self.misses = 0;
            Some(f)
        } else {
            // Missing: advance to keep timing, count miss.
            self.next_seq = Some(seq.wrapping_add(1));
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Current buffered packet count.
    pub fn len(&self) -> usize {
        self.packets.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// Target depth.
    pub fn target_depth(&self) -> usize {
        self.target_depth
    }

    /// Capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Consecutive misses.
    pub fn misses(&self) -> u32 {
        self.misses
    }

    /// Clear all buffered packets.
    pub fn clear(&mut self) {
        self.packets.clear();
        self.buffered_bytes = 0;
        self.next_seq = None;
        self.misses = 0;
    }

    /// Convert a packet into an AudioFrame (convenience), cloning the payload.
    pub fn to_audio_frame(f: &JitterFrame, sample_rate: u32, channels: u8) -> AudioFrame {
        AudioFrame::new(f.pts_us, sample_rate, channels, Bytes::from(f.data.clone()))
    }

    /// Convert a packet into an AudioFrame, moving the payload without copying.
    pub fn into_audio_frame(f: JitterFrame, sample_rate: u32, channels: u8) -> AudioFrame {
        AudioFrame::new(f.pts_us, sample_rate, channels, Bytes::from(f.data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u32, len: usize) -> JitterFrame {
        JitterFrame {
            seq,
            pts_us: seq as u64 * 10_000,
            data: vec![0u8; len],
        }
    }

    #[test]
    fn rejects_oversized_packet() {
        let mut jb = JitterBuffer::default_buffer();
        let f = frame(0, MAX_PACKET_BYTES + 1);
        assert!(jb.push(f).is_err());
        assert!(jb.is_empty());
    }

    #[test]
    fn bounded_by_capacity() {
        let mut jb = JitterBuffer::new(4, 2);
        for seq in 0..100 {
            jb.push(frame(seq, 10)).unwrap();
            assert!(jb.len() <= 4);
        }
    }

    #[test]
    fn bounded_by_byte_limit() {
        let mut jb = JitterBuffer::new(4, 2);
        for seq in 0..100 {
            jb.push(frame(seq, MAX_PACKET_BYTES)).unwrap();
            assert!(jb.len() <= 4);
        }
    }

    #[test]
    fn pop_in_order_and_plc_on_gap() {
        let mut jb = JitterBuffer::new(16, 4);
        jb.push(frame(0, 4)).unwrap();
        jb.push(frame(2, 4)).unwrap();
        assert_eq!(jb.pop().unwrap().seq, 0);
        assert!(jb.pop().is_none()); // seq 1 missing -> PLC
        assert_eq!(jb.pop().unwrap().seq, 2);
        assert_eq!(jb.misses(), 0);
    }

    #[test]
    fn duplicate_seq_replaces() {
        let mut jb = JitterBuffer::new(16, 4);
        jb.push(frame(0, 4)).unwrap();
        jb.push(frame(0, 8)).unwrap();
        assert_eq!(jb.len(), 1);
        assert_eq!(jb.pop().unwrap().data.len(), 8);
    }

    #[test]
    fn seq_wraparound() {
        let mut jb = JitterBuffer::new(16, 4);
        jb.push(frame(u32::MAX, 4)).unwrap();
        jb.push(frame(0, 4)).unwrap();
        assert_eq!(jb.pop().unwrap().seq, u32::MAX);
        assert_eq!(jb.pop().unwrap().seq, 0);
    }

    #[test]
    fn drift_drops_oldest() {
        let mut jb = JitterBuffer::new(32, 2);
        for seq in 0..20 {
            jb.push(frame(seq, 4)).unwrap();
        }
        // Pop should drop oldest to keep near target depth.
        let first = jb.pop().unwrap();
        assert!(first.seq > 0);
        assert!(jb.len() <= jb.target_depth() + 4);
    }

    #[test]
    fn clear_resets() {
        let mut jb = JitterBuffer::new(8, 2);
        jb.push(frame(0, 4)).unwrap();
        jb.clear();
        assert!(jb.is_empty());
        assert!(jb.pop().is_none());
    }

    #[test]
    fn adversarial_random_packets_do_not_panic() {
        let mut jb = JitterBuffer::new(8, 2);
        let mut x: u32 = 0x1234_5678;
        for _ in 0..500 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let seq = x;
            let len = (x as usize) % (MAX_PACKET_BYTES + 64);
            let _ = jb.push(frame(seq, len));
            let _ = jb.pop();
        }
        assert!(jb.len() <= 8);
    }

    #[test]
    fn new_clamps_capacity_and_target() {
        let jb = JitterBuffer::new(0, 10);
        assert_eq!(jb.capacity(), 1);
        assert_eq!(jb.target_depth(), 1);
        let jb = JitterBuffer::new(1000, 1000);
        assert_eq!(jb.capacity(), MAX_JITTER_PACKETS);
        assert_eq!(jb.target_depth(), MAX_JITTER_PACKETS);
        let jb = JitterBuffer::new(5, 10);
        assert_eq!(jb.target_depth(), 5);
    }

    #[test]
    fn default_buffer_fields() {
        let jb = JitterBuffer::default_buffer();
        assert_eq!(jb.capacity(), 20);
        assert_eq!(jb.target_depth(), 2);
        assert!(jb.is_empty());
        assert_eq!(jb.misses(), 0);
    }

    #[test]
    fn pop_empty_returns_none() {
        let mut jb = JitterBuffer::new(4, 2);
        assert!(jb.pop().is_none());
        assert_eq!(jb.misses(), 0);
    }

    #[test]
    fn pop_missing_increments_misses() {
        let mut jb = JitterBuffer::new(4, 2);
        jb.push(frame(0, 4)).unwrap();
        jb.push(frame(2, 4)).unwrap();
        assert!(jb.pop().is_some()); // seq 0
        assert!(jb.pop().is_none()); // seq 1 missing
        assert_eq!(jb.misses(), 1);
        assert!(jb.pop().is_some()); // seq 2
        assert_eq!(jb.misses(), 0);
    }

    #[test]
    fn to_audio_frame_copies_data() {
        let f = JitterFrame {
            seq: 7,
            pts_us: 1234,
            data: vec![1, 2, 3, 4],
        };
        let af = JitterBuffer::to_audio_frame(&f, 48_000, 2);
        assert_eq!(af.pts_us, 1234);
        assert_eq!(af.sample_rate, 48_000);
        assert_eq!(af.channels, 2);
        assert_eq!(af.data.as_ref(), &[1, 2, 3, 4]);
    }

    #[test]
    fn drift_drops_when_far_above_target() {
        let mut jb = JitterBuffer::new(64, 2);
        for seq in 0..30u32 {
            jb.push(frame(seq, 4)).unwrap();
        }
        assert!(jb.len() > jb.target_depth() + 4);
        let _ = jb.pop();
        assert!(jb.len() <= jb.target_depth() + 4);
    }

    #[test]
    fn push_duplicate_replaces_bytes() {
        let mut jb = JitterBuffer::new(8, 2);
        jb.push(frame(0, 100)).unwrap();
        jb.push(frame(0, 10)).unwrap();
        assert_eq!(jb.len(), 1);
        // After pop, buffer empty.
        assert!(jb.pop().is_some());
        assert!(jb.is_empty());
    }

    #[test]
    fn push_empty_data_ok() {
        let mut jb = JitterBuffer::new(4, 2);
        jb.push(frame(0, 0)).unwrap();
        assert_eq!(jb.len(), 1);
        assert!(jb.pop().is_some());
    }

    #[test]
    fn capacity_one_drops_oldest() {
        let mut jb = JitterBuffer::new(1, 1);
        jb.push(frame(0, 4)).unwrap();
        jb.push(frame(1, 4)).unwrap();
        assert_eq!(jb.len(), 1);
        assert_eq!(jb.pop().unwrap().seq, 1);
    }

    #[test]
    fn clear_resets_misses() {
        let mut jb = JitterBuffer::new(8, 2);
        jb.push(frame(0, 4)).unwrap();
        jb.push(frame(2, 4)).unwrap();
        let _ = jb.pop();
        let _ = jb.pop(); // miss
        assert_eq!(jb.misses(), 1);
        jb.clear();
        assert_eq!(jb.misses(), 0);
        assert!(jb.pop().is_none());
    }

    #[test]
    fn property_random_never_panics_and_bounded() {
        let mut jb = JitterBuffer::new(8, 3);
        let mut x: u32 = 0xA5A5_A5A5;
        for _ in 0..2000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let seq = x;
            let len = (x as usize) % 64;
            let _ = jb.push(JitterFrame {
                seq,
                pts_us: x as u64,
                data: vec![0u8; len],
            });
            if x & 1 == 0 {
                let _ = jb.pop();
            }
            assert!(jb.len() <= 8);
        }
    }
}
