//! Receiver-side feedback generation (TWCC-like, RFC 8888 §3).
//!
//! The generator records packet arrivals in a bounded, ordered window and emits
//! a [`TransportFeedback`] every `interval_us` (25 ms by default) or earlier
//! when the window is about to overflow. The struct is plain and uncompressed;
//! `sr-proto` owns the bit-packing for the wire.
//!
//! Loss is declared only after `reorder_window` newer sequence numbers arrived,
//! so a reordered packet is not reported lost. Emission only ever covers a
//! contiguous range of sequence numbers (`base_seq` .. `base_seq + len`), which
//! is the constraint `sr-proto`'s decoder needs.

use crate::seq_lt;

/// Hard cap for statuses in one feedback message.
pub const MAX_STATUSES: u16 = 1024;

/// One packet as seen by the receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceivedPacket {
    /// Packet sequence number (wrapping 16-bit).
    pub seq: u16,
    /// Receiver arrival time in microseconds (monotonic).
    pub arrival_us: u64,
    /// Payload size in bytes (used for receive-rate statistics).
    pub size: u16,
}

/// Status of one sequence number in a feedback message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketStatus {
    /// Packet arrived at `arrival_us`.
    Received {
        /// Receiver arrival time, microseconds, monotonic.
        arrival_us: u64,
    },
    /// Packet did not arrive in time (declared lost).
    Lost,
}

/// Feedback configuration; see [`FeedbackConfig::default`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedbackConfig {
    /// Nominal time between feedback messages, microseconds (25 ms).
    pub interval_us: u64,
    /// Maximum statuses in one message (clamped to `1..=MAX_STATUSES`).
    pub max_statuses: u16,
    /// Newer sequence numbers to wait for before declaring a hole lost.
    pub reorder_window: u16,
}

impl Default for FeedbackConfig {
    fn default() -> Self {
        FeedbackConfig {
            interval_us: 25_000,
            max_statuses: MAX_STATUSES,
            reorder_window: 64,
        }
    }
}

impl FeedbackConfig {
    /// Clamp the values to safe limits.
    pub fn sanitized(&self) -> Self {
        FeedbackConfig {
            interval_us: self.interval_us.clamp(1_000, 1_000_000),
            max_statuses: self.max_statuses.clamp(1, MAX_STATUSES),
            reorder_window: self.reorder_window.min(MAX_STATUSES),
        }
    }
}

/// One feedback message: statuses for `base_seq .. base_seq + statuses.len()`.
///
/// `statuses[i]` describes sequence number `base_seq.wrapping_add(i as u16)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransportFeedback {
    /// First sequence number covered.
    pub base_seq: u16,
    /// Monotonic counter per feedback sender, starts at 0.
    pub feedback_seq: u32,
    /// Receiver clock at emit time, microseconds.
    pub recv_time_us: u64,
    /// Per-sequence statuses, in sequence order, no holes.
    pub statuses: Vec<PacketStatus>,
}

impl TransportFeedback {
    /// Number of statuses in the message.
    pub fn len(&self) -> usize {
        self.statuses.len()
    }

    /// True when the message covers no sequence numbers.
    pub fn is_empty(&self) -> bool {
        self.statuses.is_empty()
    }

    /// Status for `seq` when it is covered by this message.
    pub fn status(&self, seq: u16) -> Option<PacketStatus> {
        let delta = seq.wrapping_sub(self.base_seq);
        self.statuses.get(delta as usize).copied()
    }

    /// Number of received packets covered.
    pub fn received_count(&self) -> usize {
        self.statuses
            .iter()
            .filter(|s| matches!(s, PacketStatus::Received { .. }))
            .count()
    }

    /// Number of lost packets covered.
    pub fn lost_count(&self) -> usize {
        self.statuses
            .iter()
            .filter(|s| matches!(s, PacketStatus::Lost))
            .count()
    }
}

/// Counters exposed for host/client statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeedbackStats {
    /// Packets accepted into the window.
    pub received: u64,
    /// Duplicate or too-old packets dropped.
    pub duplicates: u64,
    /// Sequence numbers declared lost.
    pub lost: u64,
    /// EWMA of inter-arrival jitter, microseconds.
    pub jitter_us: u64,
    /// Smoothed receive rate, bits per second.
    pub recv_rate_bps: u32,
    /// Arrival time of the newest accepted packet, microseconds.
    pub max_arrival_us: u64,
}

#[derive(Debug)]
struct Entry {
    seq: u16,
    arrival_us: u64,
}

/// Receiver-side feedback generator.
///
/// Buffers are sized in [`FeedbackGenerator::new`]; steady-state operation does
/// not allocate.
#[derive(Debug)]
pub struct FeedbackGenerator {
    cfg: FeedbackConfig,
    entries: Vec<Entry>,
    statuses: Vec<PacketStatus>,
    base_seq: u16,
    started: bool,
    last_emit_us: Option<u64>,
    feedback_seq: u32,
    stats: FeedbackStats,
    // Rate accounting.
    rate_bytes: u64,
    rate_start_us: u64,
    last_arrival_us: Option<u64>,
}

impl FeedbackGenerator {
    /// Create a generator with `config` (values are clamped).
    pub fn new(config: FeedbackConfig) -> Self {
        let cfg = config.sanitized();
        let cap = cfg.max_statuses as usize + cfg.reorder_window as usize;
        FeedbackGenerator {
            cfg,
            entries: Vec::with_capacity(cap),
            statuses: Vec::with_capacity(cfg.max_statuses as usize),
            base_seq: 0,
            started: false,
            last_emit_us: None,
            feedback_seq: 0,
            stats: FeedbackStats::default(),
            rate_bytes: 0,
            rate_start_us: 0,
            last_arrival_us: None,
        }
    }

    /// Effective configuration.
    pub fn config(&self) -> &FeedbackConfig {
        &self.cfg
    }

    /// Current counters.
    pub fn stats(&self) -> FeedbackStats {
        self.stats
    }

    /// Number of packets held in the window.
    pub fn pending(&self) -> usize {
        self.entries.len()
    }

    /// Record one arriving packet.
    ///
    /// Duplicates and packets that fall behind the emitted window are dropped
    /// and counted. Returns `true` when the packet was accepted.
    pub fn on_packet_received(&mut self, pkt: ReceivedPacket) -> bool {
        // Clamp a backward jump: arrival times are monotonic per call site.
        let mut now = pkt.arrival_us;
        if let Some(last) = self.last_arrival_us {
            if now < last {
                now = last;
            }
        }
        if !self.started {
            self.started = true;
            self.base_seq = pkt.seq;
            self.rate_start_us = now;
            self.last_emit_us = None;
        }

        // Packet behind the current window: too old / already reported.
        if seq_lt(pkt.seq, self.base_seq) || pkt.seq == self.base_seq.wrapping_sub(1) {
            self.stats.duplicates += 1;
            return false;
        }
        // Guard against a huge forward jump (dead sender / long pause).
        // `pkt.seq` is >= `base_seq` here, so the wrapping difference is the
        // forward distance; compare in u16 (an i16 cast wraps for > 32767).
        if pkt.seq.wrapping_sub(self.base_seq) > 30_000 {
            self.base_seq = pkt.seq;
            self.entries.clear();
        }

        // Duplicate inside the window.
        if self.find(pkt.seq).is_some() {
            self.stats.duplicates += 1;
            return false;
        }

        if self.entries.len() == self.entries.capacity() {
            // Make room; the caller is expected to flush via build_if_due, but
            // keep the newest packet rather than dropping it. The dropped
            // sequence becomes a hole and is counted as lost at emit time.
            self.entries.remove(0);
        }
        // Insert in sequence order (usually at the end).
        let pos = self.entries.partition_point(|e| seq_lt(e.seq, pkt.seq));
        self.entries.insert(
            pos,
            Entry {
                seq: pkt.seq,
                arrival_us: now,
            },
        );

        // Statistics.
        self.stats.received += 1;
        self.stats.max_arrival_us = self.stats.max_arrival_us.max(now);
        if let Some(last) = self.last_arrival_us {
            // `now` is clamped to be >= `last`, so delta is |D|.
            let delta = now - last;
            self.stats.jitter_us = self.stats.jitter_us - self.stats.jitter_us / 16 + delta / 16;
        }
        self.last_arrival_us = Some(now);
        self.rate_bytes += pkt.size as u64;
        let elapsed = now.saturating_sub(self.rate_start_us);
        if elapsed >= 1_000_000 {
            let bps = (self.rate_bytes as f64 * 8.0 * 1_000_000.0 / elapsed as f64) as u32;
            // 1 s EWMA so the value does not jump on a short burst.
            let blended = if self.stats.recv_rate_bps == 0 {
                bps as u64
            } else {
                (self.stats.recv_rate_bps as u64 * 3 + bps as u64) / 4
            };
            self.stats.recv_rate_bps = blended.min(u32::MAX as u64) as u32;
            self.rate_bytes = 0;
            self.rate_start_us = now;
        }
        true
    }

    fn find(&self, seq: u16) -> Option<usize> {
        // Entries are kept sorted by seq (non-wrapping within the window),
        // so a binary search is valid and O(log n).
        self.entries.binary_search_by_key(&seq, |e| e.seq).ok()
    }

    /// Emit a feedback message when it is due or the window is under pressure.
    ///
    /// Returns `None` when there is nothing to report or the interval has not
    /// elapsed yet.
    pub fn build_if_due(&mut self, now_us: u64) -> Option<TransportFeedback> {
        if self.entries.is_empty() {
            return None;
        }
        let due = match self.last_emit_us {
            Some(last) => now_us.saturating_sub(last) >= self.cfg.interval_us,
            None => true,
        };
        let pressure = self.entries.len() >= self.cfg.max_statuses as usize;
        if !due && !pressure {
            return None;
        }
        Some(self.build(now_us, pressure))
    }

    /// Emit immediately (keyframe request, stream stop, teardown).
    ///
    /// Unlike [`build_if_due`](Self::build_if_due) this also reports trailing
    /// holes as lost.
    pub fn force_build(&mut self, now_us: u64) -> Option<TransportFeedback> {
        if self.entries.is_empty() {
            return None;
        }
        Some(self.build(now_us, true))
    }

    fn build(&mut self, now_us: u64, flush_all: bool) -> TransportFeedback {
        let highest = self.entries[self.entries.len() - 1].seq;
        let closed = highest.wrapping_sub(self.cfg.reorder_window);
        let end_limit = if flush_all { highest } else { closed };

        let start_base = self.base_seq;
        self.statuses.clear();
        let max = self.cfg.max_statuses as usize;
        let mut seq = start_base;
        let mut i = 0usize;
        loop {
            if i < self.entries.len() && self.entries[i].seq == seq {
                self.statuses.push(PacketStatus::Received {
                    arrival_us: self.entries[i].arrival_us,
                });
                i += 1;
            } else if (!flush_all && seq_lt(end_limit, seq))
                || (flush_all && i >= self.entries.len() && seq_lt(highest, seq))
            {
                break;
            } else {
                self.statuses.push(PacketStatus::Lost);
                self.stats.lost += 1;
            }
            seq = seq.wrapping_add(1);
            if self.statuses.len() >= max {
                break;
            }
        }

        // Unemitted entries stay for the next message; their seqs are > seq.
        self.entries.drain(..i);
        self.base_seq = seq;

        self.last_emit_us = Some(now_us);
        let fb = TransportFeedback {
            base_seq: start_base,
            feedback_seq: self.feedback_seq,
            recv_time_us: now_us,
            statuses: self.statuses.clone(),
        };
        self.feedback_seq = self.feedback_seq.wrapping_add(1);
        fb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gen() -> FeedbackGenerator {
        FeedbackGenerator::new(FeedbackConfig {
            interval_us: 1_000,
            max_statuses: 64,
            reorder_window: 4,
        })
    }

    fn rx(g: &mut FeedbackGenerator, seq: u16, t: u64) {
        assert!(g.on_packet_received(ReceivedPacket {
            seq,
            arrival_us: t,
            size: 1200
        }));
    }

    #[test]
    fn in_order_feedback_is_all_received() {
        let mut g = gen();
        for s in 0..10 {
            rx(&mut g, s, 1000 * (s as u64 + 1));
        }
        let fb = g.build_if_due(100_000).unwrap();
        assert_eq!(fb.base_seq, 0);
        assert_eq!(fb.len(), 10);
        assert_eq!(fb.received_count(), 10);
        assert_eq!(fb.feedback_seq, 0);
        assert_eq!(g.stats().received, 10);
    }

    #[test]
    fn hole_declared_lost_after_reorder_window() {
        let mut g = gen();
        rx(&mut g, 0, 1);
        rx(&mut g, 1, 2);
        // 2 missing, 3..6 arrive -> 6 newer
        for s in 3..7u16 {
            rx(&mut g, s, 10 + s as u64);
        }
        let fb = g.build_if_due(100_000).unwrap();
        assert_eq!(fb.status(2), Some(PacketStatus::Lost));
        assert_eq!(fb.received_count(), 6);
        assert_eq!(fb.lost_count(), 1);
    }

    #[test]
    fn reordered_packet_is_not_lost() {
        let mut g = gen();
        rx(&mut g, 0, 1);
        rx(&mut g, 2, 2);
        rx(&mut g, 1, 3); // arrives late, inside the window
        let fb = g.build_if_due(100_000).unwrap();
        assert_eq!(fb.base_seq, 0);
        assert_eq!(fb.received_count(), 3);
        assert_eq!(fb.lost_count(), 0);
    }

    #[test]
    fn interval_gates_emission() {
        let mut g = gen();
        rx(&mut g, 0, 1_000);
        assert!(g.build_if_due(1_000).is_some());
        rx(&mut g, 1, 1_500);
        assert!(g.build_if_due(1_500).is_none());
        assert!(g.build_if_due(2_000).is_some());
    }

    #[test]
    fn duplicate_dropped() {
        let mut g = gen();
        rx(&mut g, 0, 1);
        assert!(!g.on_packet_received(ReceivedPacket {
            seq: 0,
            arrival_us: 2,
            size: 1
        }));
        assert_eq!(g.stats().duplicates, 1);
        assert_eq!(g.stats().received, 1);
    }

    #[test]
    fn sequence_wrap() {
        let mut g = gen();
        for s in [65534u16, 65535, 0, 1] {
            rx(&mut g, s, 10 + s as u64 % 5);
        }
        let fb = g.build_if_due(100_000).unwrap();
        assert_eq!(fb.base_seq, 65534);
        assert_eq!(fb.len(), 4);
        assert_eq!(fb.received_count(), 4);
    }

    #[test]
    fn pressure_flushes_early() {
        let mut g = gen();
        for s in 0..64u16 {
            rx(&mut g, s, 10 + s as u64);
        }
        let fb = g.build_if_due(20).unwrap();
        assert_eq!(fb.len(), 64);
        assert_eq!(g.pending(), 0);
    }

    #[test]
    fn statuses_stay_contiguous() {
        let mut g = gen();
        rx(&mut g, 5, 1);
        rx(&mut g, 7, 2);
        let fb = g.build_if_due(100_000).unwrap();
        for i in 0..fb.len() {
            assert_eq!(
                fb.base_seq.wrapping_add(i as u16),
                5u16.wrapping_add(i as u16)
            );
        }
    }

    #[test]
    fn stats_rate_and_jitter() {
        let mut g = gen();
        for s in 0..1200u16 {
            rx(&mut g, s, 1_000_000 + s as u64 * 1000); // 1 pkt/ms, 1200 B
        }
        let st = g.stats();
        assert!(st.recv_rate_bps > 5_000_000, "rate {}", st.recv_rate_bps);
        assert!(st.max_arrival_us > 1_000_000);
    }
}
