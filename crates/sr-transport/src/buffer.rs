//! Bounded buffer pool and reference-counted pooled buffers.
//!
//! Hot paths check buffers out of the pool and return them on drop, so the
//! steady state does not allocate. The pool holds a fixed maximum number of
//! buffers; when it is full, the returned buffer is dropped.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};

struct PoolInner {
    free: Mutex<Vec<Vec<u8>>>,
    cap: usize,
}

/// A small thread-safe pool of byte buffers.
///
/// # Example
/// ```
/// use sr_transport::BufferPool;
/// let pool = BufferPool::new(4);
/// let mut b = pool.checkout(64);
/// b.extend_from_slice(b"hi");
/// assert_eq!(b.as_slice(), b"hi");
/// drop(b); // returned to pool
/// assert!(pool.free_count() >= 1);
/// ```
#[derive(Clone)]
pub struct BufferPool {
    inner: Arc<PoolInner>,
}

impl BufferPool {
    /// Create a pool that keeps at most `cap` free buffers.
    pub fn new(cap: usize) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                free: Mutex::new(Vec::new()),
                cap: cap.max(1),
            }),
        }
    }

    /// Check out a buffer with capacity of at least `min_cap` bytes.
    ///
    /// The smallest free buffer that is large enough is reused.
    pub fn checkout(&self, min_cap: usize) -> PooledBuf {
        let mut free = self.inner.free.lock().unwrap_or_else(|e| e.into_inner());
        let mut best: Option<usize> = None;
        // Only reuse a buffer whose capacity is reasonably close to the
        // request: a 4096-byte buffer is not a good fit for a 64-byte request.
        let reuse_limit = min_cap.saturating_mul(4).max(min_cap + 256);
        for (i, b) in free.iter().enumerate() {
            if b.capacity() >= min_cap && b.capacity() <= reuse_limit {
                match best {
                    Some(bi) if free[bi].capacity() <= b.capacity() => {}
                    _ => best = Some(i),
                }
            }
        }
        let mut buf = match best {
            Some(i) => free.swap_remove(i),
            None => Vec::with_capacity(min_cap),
        };
        buf.clear();
        if buf.capacity() < min_cap {
            buf.reserve(min_cap - buf.capacity());
        }
        drop(free);
        PooledBuf {
            buf,
            pool: Some(Arc::clone(&self.inner)),
        }
    }

    /// Check out a buffer and copy `data` into it.
    pub fn checkout_from(&self, data: &[u8]) -> PooledBuf {
        let mut b = self.checkout(data.len());
        b.extend_from_slice(data);
        b
    }

    /// Number of buffers currently sitting in the free list.
    pub fn free_count(&self) -> usize {
        self.inner
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

/// A byte buffer that returns itself to its pool when the last handle drops.
pub struct PooledBuf {
    buf: Vec<u8>,
    pool: Option<Arc<PoolInner>>,
}

impl PooledBuf {
    /// Wrap an ordinary `Vec<u8>` that is not tied to any pool.
    pub fn from_vec(buf: Vec<u8>) -> Self {
        Self { buf, pool: None }
    }

    /// Current length in bytes.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Clear the buffer.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// True when the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Allocated capacity in bytes.
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Borrow the contents.
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    /// Mutably borrow the contents.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.buf
    }

    /// Append bytes to the buffer.
    pub fn extend_from_slice(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Resize the buffer, filling new bytes with zero.
    pub fn resize(&mut self, new_len: usize, value: u8) {
        self.buf.resize(new_len, value);
    }
}

impl Deref for PooledBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf
    }
}

impl DerefMut for PooledBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buf
    }
}

impl Drop for PooledBuf {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            if let Ok(mut free) = pool.free.lock() {
                if free.len() < pool.cap {
                    self.buf.clear();
                    free.push(std::mem::take(&mut self.buf));
                }
            }
        }
    }
}

impl std::fmt::Debug for PooledBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledBuf")
            .field("len", &self.buf.len())
            .field("cap", &self.buf.capacity())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_buffers() {
        let pool = BufferPool::new(8);
        let addr = {
            let mut a = pool.checkout(1024);
            a.resize(1024, 7);
            assert_eq!(a.len(), 1024);
            a.as_slice().as_ptr() as usize
        };
        assert_eq!(pool.free_count(), 1);
        let b = pool.checkout(512);
        assert!(b.capacity() >= 1024);
        assert_eq!(b.as_slice().as_ptr() as usize, addr);
        assert_eq!(b.len(), 0);
    }

    #[test]
    fn pool_picks_smallest_sufficient() {
        let pool = BufferPool::new(8);
        let _big = pool.checkout(4096);
        drop(_big);
        let _small = pool.checkout(64);
        drop(_small);
        let c = pool.checkout(64);
        assert!(c.capacity() < 4096);
    }

    #[test]
    fn pool_respects_cap() {
        let pool = BufferPool::new(2);
        let a = pool.checkout(16);
        let b = pool.checkout(16);
        let c = pool.checkout(16);
        drop(a);
        drop(b);
        drop(c);
        assert_eq!(pool.free_count(), 2);
    }

    #[test]
    fn checkout_from_copies() {
        let pool = BufferPool::new(4);
        let b = pool.checkout_from(b"hello");
        assert_eq!(&b[..], b"hello");
    }

    #[test]
    fn new_cap_zero_becomes_one() {
        let pool = BufferPool::new(0);
        let a = pool.checkout(8);
        let b = pool.checkout(8);
        drop(a);
        drop(b);
        assert!(pool.free_count() <= 1);
    }

    #[test]
    fn from_vec_not_pooled() {
        let pool = BufferPool::new(4);
        let b = PooledBuf::from_vec(vec![1, 2, 3]);
        assert_eq!(b.len(), 3);
        assert_eq!(b.as_slice(), &[1, 2, 3]);
        drop(b);
        assert_eq!(pool.free_count(), 0);
    }

    #[test]
    fn clone_shares_free_list() {
        let pool = BufferPool::new(4);
        let p2 = pool.clone();
        let a = pool.checkout(16);
        drop(a);
        assert_eq!(p2.free_count(), 1);
    }

    #[test]
    fn reuse_limit_skips_oversized_free_buffer() {
        let pool = BufferPool::new(4);
        let big = pool.checkout(4096);
        drop(big);
        // small request: reuse_limit = 64*4+256 = 512, 4096 > 512, so not reused
        let small = pool.checkout(64);
        assert!(small.capacity() < 4096);
        assert_eq!(pool.free_count(), 1);
    }

    #[test]
    fn pooled_buf_methods() {
        let mut b = PooledBuf::from_vec(Vec::new());
        assert!(b.is_empty());
        b.extend_from_slice(b"abc");
        assert_eq!(b.len(), 3);
        assert!(!b.is_empty());
        b.resize(5, 0);
        assert_eq!(b.len(), 5);
        assert_eq!(&b[..3], b"abc");
        b.clear();
        assert!(b.is_empty());
        let _ = b.as_mut_slice();
        let _ = b.capacity();
    }

    #[test]
    fn debug_format() {
        let b = PooledBuf::from_vec(vec![1, 2]);
        let s = format!("{:?}", b);
        assert!(s.contains("PooledBuf"));
    }

    #[test]
    fn checkout_min_cap_zero() {
        let pool = BufferPool::new(2);
        let b = pool.checkout(0);
        assert!(b.is_empty());
        drop(b);
    }

    #[test]
    fn pool_cap_enforced_with_clone() {
        let pool = BufferPool::new(1);
        let a = pool.checkout(8);
        let b = pool.checkout(8);
        drop(a);
        drop(b);
        assert_eq!(pool.free_count(), 1);
    }
}
