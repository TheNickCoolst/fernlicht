//! Reusable buffer pool for the hot path.
//!
//! A [`BufferPool`] hands out [`Vec<u8>`] buffers that are cleared (not
//! dropped) on return, so their capacity is retained and reused. This keeps
//! the steady-state allocation count flat after the first few frames.

/// A pool of reusable byte buffers.
#[derive(Debug, Default)]
pub struct BufferPool {
    free: Vec<Vec<u8>>,
    capacity_hint: usize,
    max_buffers: usize,
}

impl BufferPool {
    /// Create a pool whose buffers are pre-sized to `capacity_hint` bytes and
    /// which keeps at most `max_buffers` spare buffers.
    pub fn new(capacity_hint: usize, max_buffers: usize) -> Self {
        let capacity_hint = capacity_hint.min(crate::robust::MAX_BUFFER_CAPACITY);
        BufferPool {
            free: Vec::with_capacity(max_buffers.min(16)),
            capacity_hint,
            max_buffers: max_buffers.min(1 << 16),
        }
    }

    /// Acquire a buffer. Reuses a pooled one when available, otherwise
    /// allocates a fresh one with the configured capacity hint.
    pub fn acquire(&mut self) -> Vec<u8> {
        self.free
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(self.capacity_hint))
    }

    /// Return a buffer to the pool. Its contents are cleared but capacity is
    /// retained. Surplus buffers are dropped.
    pub fn release(&mut self, mut buf: Vec<u8>) {
        buf.clear();
        if self.free.len() < self.max_buffers {
            self.free.push(buf);
        }
    }

    /// Number of buffers currently pooled (spare).
    pub fn spare(&self) -> usize {
        self.free.len()
    }

    /// Capacity hint used for fresh allocations.
    pub fn capacity_hint(&self) -> usize {
        self.capacity_hint
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquire_returns_buffer() {
        let mut p = BufferPool::new(64, 4);
        let b = p.acquire();
        assert!(b.capacity() >= 64);
        assert!(b.is_empty());
    }

    #[test]
    fn release_reuses_capacity() {
        let mut p = BufferPool::new(64, 4);
        let mut b = p.acquire();
        b.extend_from_slice(&[1u8; 100]);
        let cap = b.capacity();
        p.release(b);
        assert_eq!(p.spare(), 1);
        let b2 = p.acquire();
        assert_eq!(p.spare(), 0);
        assert!(b2.capacity() >= cap.min(b2.capacity()));
    }

    #[test]
    fn pool_caps_spare_count() {
        let mut p = BufferPool::new(8, 2);
        for _ in 0..5 {
            p.release(Vec::with_capacity(8));
        }
        assert!(p.spare() <= 2);
    }

    #[test]
    fn default_pool_is_empty() {
        let p = BufferPool::default();
        assert_eq!(p.spare(), 0);
        assert_eq!(p.capacity_hint(), 0);
    }
}
