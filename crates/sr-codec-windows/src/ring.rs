//! Ring buffer helpers for the encoder input-sample ring and the decoder
//! output-texture ring.
//!
//! Both rings are fixed-capacity and indexed with a head/tail cursor. Keeping
//! the bookkeeping here (pure, no allocation) lets the Windows hot path avoid
//! per-frame heap work and makes the indexing logic unit-testable on the dev
//! machine.

/// A fixed-capacity ring cursor. `head` is the next slot to write, `tail` the
/// next slot to read. `count` tracks occupancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// # Examples
///
/// ```ignore
/// let _ = RingCursor::new();
/// ```
pub struct RingCursor {
    /// Capacity (number of slots). 0 means disabled.
    pub capacity: usize,
    /// Next write index.
    pub head: usize,
    /// Next read index.
    pub tail: usize,
    /// Number of occupied slots.
    pub count: usize,
}

impl RingCursor {
    /// Create a cursor for a ring of `capacity` slots.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub const fn new(capacity: usize) -> Self {
        RingCursor {
            capacity,
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    /// True when the ring is full.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `is_full` with valid arguments.
    /// let _ = is_full();
    /// ```
    pub const fn is_full(&self) -> bool {
        self.count >= self.capacity
    }

    /// True when the ring is empty.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `is_empty` with valid arguments.
    /// let _ = is_empty();
    /// ```
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Reserve the next write slot. Returns `None` when full.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `reserve_write` with valid arguments.
    /// let _ = reserve_write();
    /// ```
    pub fn reserve_write(&mut self) -> Option<usize> {
        if self.capacity == 0 || self.is_full() {
            return None;
        }
        let slot = self.head;
        // Fast path for power-of-two capacities (single mask, no division).
        self.head = if self.capacity & (self.capacity - 1) == 0 {
            (self.head + 1) & (self.capacity - 1)
        } else {
            (self.head + 1) % self.capacity
        };
        self.count += 1;
        Some(slot)
    }

    /// Consume the next read slot. Returns `None` when empty.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `consume_read` with valid arguments.
    /// let _ = consume_read();
    /// ```
    pub fn consume_read(&mut self) -> Option<usize> {
        if self.capacity == 0 || self.is_empty() {
            return None;
        }
        let slot = self.tail;
        self.tail = if self.capacity & (self.capacity - 1) == 0 {
            (self.tail + 1) & (self.capacity - 1)
        } else {
            (self.tail + 1) % self.capacity
        };
        self.count -= 1;
        Some(slot)
    }

    /// Reset to empty (teardown).
    /// # Examples
    ///
    /// ```ignore
    /// // Call `reset` with valid arguments.
    /// let _ = reset();
    /// ```
    pub fn reset(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.count = 0;
    }

    /// Cancel the most recent reserved write (rollback on failure). Returns
    /// `false` when the ring is empty.
    pub fn cancel_write(&mut self) -> bool {
        if self.count == 0 || self.capacity == 0 {
            return false;
        }
        self.head = if self.capacity & (self.capacity - 1) == 0 {
            (self.head + self.capacity - 1) & (self.capacity - 1)
        } else {
            (self.head + self.capacity - 1) % self.capacity
        };
        self.count -= 1;
        true
    }
}

/// Recommended encoder input-sample ring size (matches OVERLAP_ENCODER_RING).
/// # Examples
///
/// ```
/// use sr_codec_windows::ring::ENCODER_INPUT_RING;
/// let _ = ENCODER_INPUT_RING;
/// ```
pub const ENCODER_INPUT_RING: usize = 3;
/// Recommended decoder output-texture ring size (DPB depth + present hold).
/// # Examples
///
/// ```
/// use sr_codec_windows::ring::DECODER_OUTPUT_RING;
/// let _ = DECODER_OUTPUT_RING;
/// ```
pub const DECODER_OUTPUT_RING: usize = 4;

/// State of a slot in the decoder output-texture ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// # Examples
///
/// ```ignore
/// let _ = TextureSlotState::Free;
/// ```
pub enum TextureSlotState {
    /// Slot is free for a new decode.
    #[default]
    Free,
    /// Slot is being written by the decoder.
    Decoding,
    /// Slot is currently presented (held by the compositor); not reusable.
    Presented,
}

/// Fixed-capacity ring of decoder output textures. Tracks which slots are free,
/// decoding, or currently presented, so a slot is never overwritten while it
/// is on screen (zero-copy present).
#[derive(Debug, Clone)]
/// # Examples
///
/// ```ignore
/// let _ = TextureRing::new(4);
/// ```
pub struct TextureRing {
    states: Vec<TextureSlotState>,
}

impl TextureRing {
    /// Create a ring with `capacity` slots, all free. Capacity is clamped to
    /// [`MAX_TEXTURE_RING`] (1..=1024) to bound memory.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.clamp(1, 1024);
        TextureRing {
            states: vec![TextureSlotState::Free; cap],
        }
    }

    /// Number of slots.
    pub fn capacity(&self) -> usize {
        self.states.len()
    }

    /// Acquire a free slot for decoding. Returns `None` when all slots are busy.
    pub fn acquire_decode(&mut self) -> Option<usize> {
        for (i, s) in self.states.iter_mut().enumerate() {
            if *s == TextureSlotState::Free {
                *s = TextureSlotState::Decoding;
                return Some(i);
            }
        }
        None
    }

    /// Mark a decoded slot as presented (held by the compositor).
    pub fn mark_presented(&mut self, slot: usize) -> bool {
        if slot >= self.states.len() {
            return false;
        }
        if self.states[slot] != TextureSlotState::Decoding {
            return false;
        }
        self.states[slot] = TextureSlotState::Presented;
        true
    }

    /// Release a presented slot back to free.
    pub fn release_presented(&mut self, slot: usize) -> bool {
        if slot >= self.states.len() {
            return false;
        }
        if self.states[slot] != TextureSlotState::Presented {
            return false;
        }
        self.states[slot] = TextureSlotState::Free;
        true
    }

    /// Mark a decoding slot as free (decode failed / cancelled).
    pub fn release_decode(&mut self, slot: usize) -> bool {
        if slot >= self.states.len() {
            return false;
        }
        if self.states[slot] != TextureSlotState::Decoding {
            return false;
        }
        self.states[slot] = TextureSlotState::Free;
        true
    }

    /// Number of free slots.
    pub fn free_count(&self) -> usize {
        self.states
            .iter()
            .filter(|s| **s == TextureSlotState::Free)
            .count()
    }

    /// Reset all slots to free (teardown).
    pub fn reset(&mut self) {
        self.states.fill(TextureSlotState::Free);
    }
}

/// Maximum texture-ring capacity accepted (guards against huge allocations).
pub const MAX_TEXTURE_RING: usize = 1024;

/// Slot index for a frame counter in a ring of `capacity`.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `ring_slot` with valid arguments.
/// let _ = ring_slot();
/// ```
pub const fn ring_slot(frame_counter: u64, capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        (frame_counter as usize) % capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_cursor_basic_flow() {
        let mut r = RingCursor::new(3);
        assert!(r.is_empty());
        assert!(!r.is_full());
        assert_eq!(r.reserve_write(), Some(0));
        assert_eq!(r.reserve_write(), Some(1));
        assert_eq!(r.reserve_write(), Some(2));
        assert!(r.is_full());
        assert_eq!(r.reserve_write(), None);
        assert_eq!(r.consume_read(), Some(0));
        assert_eq!(r.consume_read(), Some(1));
        assert!(!r.is_full());
        assert_eq!(r.reserve_write(), Some(0)); // wraps
    }

    #[test]
    fn ring_cursor_zero_capacity() {
        let mut r = RingCursor::new(0);
        assert!(r.is_empty());
        assert!(r.is_full()); // 0 >= 0
        assert_eq!(r.reserve_write(), None);
        assert_eq!(r.consume_read(), None);
    }

    #[test]
    fn ring_cursor_cancel_write() {
        let mut r = RingCursor::new(3);
        assert_eq!(r.reserve_write(), Some(0));
        assert_eq!(r.reserve_write(), Some(1));
        assert!(r.cancel_write());
        assert_eq!(r.count, 1);
        assert_eq!(r.reserve_write(), Some(1));
        // cancel on empty fails
        let mut r2 = RingCursor::new(2);
        assert!(!r2.cancel_write());
    }

    #[test]
    fn ring_cursor_reset() {
        let mut r = RingCursor::new(4);
        r.reserve_write();
        r.reserve_write();
        r.reset();
        assert!(r.is_empty());
        assert_eq!(r.head, 0);
        assert_eq!(r.tail, 0);
        assert_eq!(r.count, 0);
    }

    #[test]
    fn ring_slot_wraps() {
        assert_eq!(ring_slot(0, 4), 0);
        assert_eq!(ring_slot(3, 4), 3);
        assert_eq!(ring_slot(4, 4), 0);
        assert_eq!(ring_slot(100, 0), 0);
    }

    #[test]
    fn ring_constants_sane() {
        const { assert!(ENCODER_INPUT_RING >= 1) };
        const { assert!(DECODER_OUTPUT_RING >= ENCODER_INPUT_RING) };
    }

    #[test]
    fn texture_ring_basic_flow() {
        let mut r = TextureRing::new(4);
        assert_eq!(r.capacity(), 4);
        assert_eq!(r.free_count(), 4);
        let s0 = r.acquire_decode().unwrap();
        let s1 = r.acquire_decode().unwrap();
        assert_ne!(s0, s1);
        assert_eq!(r.free_count(), 2);
        assert!(r.mark_presented(s0));
        assert!(!r.mark_presented(s0)); // already presented
        assert!(r.release_presented(s0));
        assert_eq!(r.free_count(), 3);
        assert!(r.release_decode(s1));
        assert_eq!(r.free_count(), 4);
    }

    #[test]
    fn texture_ring_exhaustion() {
        let mut r = TextureRing::new(2);
        let _ = r.acquire_decode().unwrap();
        let _ = r.acquire_decode().unwrap();
        assert!(r.acquire_decode().is_none());
    }

    #[test]
    fn texture_ring_clamps_capacity() {
        let r = TextureRing::new(0);
        assert_eq!(r.capacity(), 1);
        let r2 = TextureRing::new(10_000);
        assert_eq!(r2.capacity(), 1024);
    }

    #[test]
    fn texture_ring_reset() {
        let mut r = TextureRing::new(3);
        let s = r.acquire_decode().unwrap();
        r.mark_presented(s);
        r.reset();
        assert_eq!(r.free_count(), 3);
    }

    #[test]
    fn texture_ring_bounds_checks() {
        let mut r = TextureRing::new(2);
        assert!(!r.mark_presented(99));
        assert!(!r.release_presented(99));
        assert!(!r.release_decode(99));
    }

    #[test]
    fn ring_property_invariants() {
        // Hand-rolled property test: for capacities 1..=8, interleaved
        // reserve/consume never exceeds capacity and count stays consistent.
        for cap in 1usize..=8 {
            let mut r = RingCursor::new(cap);
            let mut expected: Vec<usize> = Vec::new();
            for seq in 0..(cap * 4) {
                if !r.is_full() {
                    let s = r.reserve_write().unwrap();
                    expected.push(s);
                    assert_eq!(r.count, expected.len());
                }
                if !r.is_empty() && (seq % 2 == 1) {
                    let s = r.consume_read().unwrap();
                    assert_eq!(s, expected.remove(0));
                    assert_eq!(r.count, expected.len());
                }
            }
            // drain
            while !r.is_empty() {
                r.consume_read().unwrap();
            }
            assert!(r.is_empty());
        }
    }

    #[test]
    fn ring_slot_property() {
        for cap in 1usize..=16 {
            for fc in 0u64..64 {
                let s = ring_slot(fc, cap);
                assert!(s < cap);
            }
        }
    }
}
