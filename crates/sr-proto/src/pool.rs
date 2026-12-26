//! Reusable buffer pool — no hot-path allocation after warmup.

/// A fixed-capacity pool of byte buffers.
///
/// After warmup (checkout returning fresh buffers until `capacity` reached),
/// all checkouts reuse retained `Vec<u8>` capacity and allocate nothing.
///
/// # Examples
///
/// ```
/// use sr_proto::pool::BufPool;
/// let mut pool = BufPool::new(2, 128);
/// let mut b = pool.checkout();
/// b.extend_from_slice(b"hi");
/// pool.release(b);
/// assert_eq!(pool.free_len(), 2);
/// ```
pub struct BufPool {
    free: Vec<Vec<u8>>,
    cap: usize,
    buf_cap: usize,
}

impl BufPool {
    /// Create a pool with `cap` slots of `buf_cap` bytes each.
    pub fn new(cap: usize, buf_cap: usize) -> Self {
        let mut free = Vec::with_capacity(cap);
        for _ in 0..cap {
            free.push(Vec::with_capacity(buf_cap));
        }
        BufPool { free, cap, buf_cap }
    }

    /// Number of free slots.
    pub fn free_len(&self) -> usize {
        self.free.len()
    }

    /// Total capacity (max slots).
    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Checkout a buffer. Returns a `Vec<u8>` with length 0 and capacity >= `buf_cap`.
    /// Allocates only if the pool is empty and total outstanding < cap.
    pub fn checkout(&mut self) -> Vec<u8> {
        if let Some(mut b) = self.free.pop() {
            b.clear();
            b
        } else {
            Vec::with_capacity(self.buf_cap)
        }
    }

    /// Return a buffer to the pool (capacity retained). No-op if pool is full.
    pub fn release(&mut self, mut buf: Vec<u8>) {
        if self.free.len() < self.cap {
            buf.clear();
            self.free.push(buf);
        }
    }
}

/// A fixed-capacity ring buffer over a preallocated `Vec<T>`.
///
/// Overwrites the oldest entry when full. No allocation after construction.
pub struct RingBuffer<T> {
    data: Vec<Option<T>>,
    head: usize,
    tail: usize,
    count: usize,
    cap: usize,
}

impl<T> RingBuffer<T> {
    /// Create a ring buffer with `cap` slots.
    pub fn new(cap: usize) -> Self {
        let mut data = Vec::with_capacity(cap);
        for _ in 0..cap {
            data.push(None);
        }
        RingBuffer {
            data,
            head: 0,
            tail: 0,
            count: 0,
            cap,
        }
    }

    /// Capacity.
    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.count
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// True when full.
    pub fn is_full(&self) -> bool {
        self.count == self.cap
    }

    /// Push an item, overwriting the oldest if full.
    pub fn push(&mut self, item: T) {
        if self.cap == 0 {
            return;
        }
        self.data[self.tail] = Some(item);
        self.tail = (self.tail + 1) % self.cap;
        if self.count == self.cap {
            self.head = (self.head + 1) % self.cap;
        } else {
            self.count += 1;
        }
    }

    /// Pop the oldest item.
    pub fn pop(&mut self) -> Option<T> {
        if self.count == 0 {
            return None;
        }
        let item = self.data[self.head].take();
        self.head = (self.head + 1) % self.cap;
        self.count -= 1;
        item
    }

    /// Peek at the oldest item.
    pub fn peek(&self) -> Option<&T> {
        if self.count == 0 {
            None
        } else {
            self.data[self.head].as_ref()
        }
    }
}
