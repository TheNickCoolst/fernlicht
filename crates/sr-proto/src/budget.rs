//! Steady-state memory budget for sr-proto.
//!
//! Constants and a small calculator. Numbers are for the host/client hot path
//! with default configuration. No dynamic allocation occurs after warmup when
//! callers reuse the provided pools and reassemblers.

/// Default reassembler max in-flight frames.
pub const REASSEMBLER_MAX_INFLIGHT: usize = 8;
/// Default per-frame cap (bytes).
pub const REASSEMBLER_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Default total reassembly bytes cap.
pub const REASSEMBLER_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Default fragmenter datagram capacity.
pub const FRAGMENTER_BUF_BYTES: usize = 1200;
/// Default buffer pool slots.
pub const BUFPOOL_SLOTS: usize = 64;
/// Default buffer pool buffer size.
pub const BUFPOOL_BUF_BYTES: usize = 1200;
/// Default ring buffer (feedback records) capacity.
pub const FEEDBACK_RING_CAP: usize = 2048;

/// Steady-state memory budget summary (bytes).
#[derive(Debug, Clone, Copy)]
/// MemoryBudget
pub struct MemoryBudget {
    /// Reassembler slot buffers (8 * avg 200 KiB retained).
    pub reassembler_bytes: usize,
    /// Fragmenter scratch buffer.
    pub fragmenter_bytes: usize,
    /// Buffer pool (64 * 1200 B).
    pub bufpool_bytes: usize,
    /// Feedback ring (2048 records).
    pub feedback_ring_bytes: usize,
    /// Total estimated steady-state bytes for sr-proto hot path.
    pub total_bytes: usize,
}

impl MemoryBudget {
    /// Compute with default (typical) retained sizes.
    pub fn default_budget() -> Self {
        // 8 slots * 200 KiB retained avg = 1.6 MiB
        let reassembler_bytes = 8 * 200 * 1024;
        let fragmenter_bytes = FRAGMENTER_BUF_BYTES;
        let bufpool_bytes = BUFPOOL_SLOTS * BUFPOOL_BUF_BYTES;
        let feedback_ring_bytes = FEEDBACK_RING_CAP * 16;
        let total_bytes =
            reassembler_bytes + fragmenter_bytes + bufpool_bytes + feedback_ring_bytes;
        MemoryBudget {
            reassembler_bytes,
            fragmenter_bytes,
            bufpool_bytes,
            feedback_ring_bytes,
            total_bytes,
        }
    }
}

/// Documented steady-state budget (approximate, bytes).
pub const STEADY_STATE_BYTES: usize = 8 * 200 * 1024 // reassembler retained
    + 1200 // fragmenter
    + 64 * 1200 // bufpool
    + 2048 * 16; // feedback ring
                 // ≈ 1.6 MiB + 77 KiB + 32 KiB = ~1.7 MiB for sr-proto hot path.
