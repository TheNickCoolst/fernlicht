//! Bounded channel with drop-oldest overflow and close wakeup.
//!
//! Used for the video queue (small capacity, newest frame matters) and the
//! input queue (fixed capacity, no per-push allocation). Push never blocks;
//! a full ring overwrites the oldest entry and counts the drop.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

struct Inner<T> {
    slots: Vec<Option<T>>,
    head: usize,
    len: usize,
    closed: bool,
    dropped: u64,
}

/// Thread-safe bounded ring buffer.
pub struct Ring<T> {
    inner: Mutex<Inner<T>>,
    not_empty: Condvar,
}

impl<T> Ring<T> {
    /// Create a ring with a fixed capacity (at least 1).
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(None);
        }
        Ring {
            inner: Mutex::new(Inner {
                slots,
                head: 0,
                len: 0,
                closed: false,
                dropped: 0,
            }),
            not_empty: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<T>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fixed capacity.
    pub fn capacity(&self) -> usize {
        self.lock().slots.len()
    }

    /// Current number of entries.
    pub fn len(&self) -> usize {
        self.lock().len
    }

    /// True when no entries are queued.
    pub fn is_empty(&self) -> bool {
        self.lock().len == 0
    }

    /// Total entries dropped due to overflow.
    pub fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    /// Push an item. Never blocks. Returns the number of items dropped to make
    /// room (0 or 1). Returns `Err(item)` when the ring is closed.
    pub fn push(&self, item: T) -> Result<u64, T> {
        let mut inner = self.lock();
        if inner.closed {
            return Err(item);
        }
        let cap = inner.slots.len();
        if inner.len == cap {
            // Drop the oldest entry (at head) and place the new one at head.
            let head = inner.head;
            let dropped = inner.slots[head].replace(item);
            debug_assert!(dropped.is_some());
            inner.dropped += 1;
            inner.head = (inner.head + 1) % cap;
            drop(inner);
            self.not_empty.notify_one();
            return Ok(1);
        }
        let idx = (inner.head + inner.len) % cap;
        inner.slots[idx] = Some(item);
        inner.len += 1;
        drop(inner);
        self.not_empty.notify_one();
        Ok(0)
    }

    /// Pop the oldest item without blocking.
    pub fn try_pop(&self) -> Option<T> {
        let mut inner = self.lock();
        pop_locked(&mut inner)
    }

    /// Pop the oldest item, waiting at most `timeout`. Returns `None` on
    /// timeout or when the ring is closed and empty.
    pub fn pop_timeout(&self, timeout: Duration) -> Option<T> {
        let mut inner = self.lock();
        if inner.len == 0 && !inner.closed {
            let (guard, _) = self
                .not_empty
                .wait_timeout(inner, timeout)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
        pop_locked(&mut inner)
    }

    /// Pop the oldest item, blocking until one arrives or the ring closes.
    pub fn pop(&self) -> Option<T> {
        let mut inner = self.lock();
        while inner.len == 0 && !inner.closed {
            inner = self
                .not_empty
                .wait(inner)
                .unwrap_or_else(|e| e.into_inner());
        }
        pop_locked(&mut inner)
    }

    /// Close the ring: further pushes fail, waiters wake up and drain what is
    /// left before `pop` returns `None`.
    pub fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        drop(inner);
        self.not_empty.notify_all();
    }

    /// True when [`Ring::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

fn pop_locked<T>(inner: &mut Inner<T>) -> Option<T> {
    if inner.len == 0 {
        return None;
    }
    let cap = inner.slots.len();
    let item = inner.slots[inner.head].take();
    inner.head = (inner.head + 1) % cap;
    inner.len -= 1;
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn fifo_and_capacity() {
        let r = Ring::new(3);
        assert_eq!(r.push(1), Ok(0));
        assert_eq!(r.push(2), Ok(0));
        assert_eq!(r.push(3), Ok(0));
        assert_eq!(r.len(), 3);
        assert_eq!(r.try_pop(), Some(1));
        assert_eq!(r.try_pop(), Some(2));
        assert_eq!(r.try_pop(), Some(3));
        assert_eq!(r.try_pop(), None);
    }

    #[test]
    fn drops_oldest_on_overflow() {
        let r = Ring::new(2);
        r.push(1).unwrap();
        r.push(2).unwrap();
        assert_eq!(r.push(3), Ok(1));
        assert_eq!(r.dropped(), 1);
        assert_eq!(r.len(), 2);
        assert_eq!(r.try_pop(), Some(2));
        assert_eq!(r.try_pop(), Some(3));
    }

    #[test]
    fn push_wraps_ring() {
        let r = Ring::new(3);
        for i in 0..10 {
            // keep at most 2 entries to exercise wrap
            while !r.is_empty() {
                r.try_pop();
            }
            r.push(i).unwrap();
        }
        assert_eq!(r.try_pop(), Some(9));
    }

    #[test]
    fn pop_timeout_returns_none() {
        let r: Ring<u32> = Ring::new(1);
        assert_eq!(r.pop_timeout(Duration::from_millis(5)), None);
    }

    #[test]
    fn pop_wakes_on_push_from_other_thread() {
        let r = Arc::new(Ring::new(1));
        let r2 = Arc::clone(&r);
        let h = std::thread::spawn(move || r2.pop());
        std::thread::sleep(Duration::from_millis(10));
        r.push(42).unwrap();
        assert_eq!(h.join().unwrap(), Some(42));
    }

    #[test]
    fn close_wakes_waiter_and_blocks_push() {
        let r = Arc::new(Ring::new(2));
        let r2 = Arc::clone(&r);
        let h = std::thread::spawn(move || r2.pop());
        std::thread::sleep(Duration::from_millis(10));
        r.close();
        assert_eq!(h.join().unwrap(), None);
        assert_eq!(r.push(1), Err(1));
        assert!(r.is_closed());
    }

    #[test]
    fn multiple_waiters_are_woken_one_per_push_and_all_on_close() {
        let r = Arc::new(Ring::new(1));
        let mut joins = Vec::new();
        for _ in 0..3 {
            let r2 = Arc::clone(&r);
            joins.push(std::thread::spawn(move || r2.pop()));
        }
        std::thread::sleep(Duration::from_millis(15));
        r.push(10).unwrap();
        // At least one waiter gets the item.
        std::thread::sleep(Duration::from_millis(15));
        r.push(11).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        r.close();
        let mut got: Vec<u32> = joins
            .into_iter()
            .filter_map(|j| j.join().unwrap())
            .collect();
        got.sort_unstable();
        assert_eq!(got, vec![10, 11]);
    }

    #[test]
    fn push_pop_interleaved_matches_model() {
        let r = Ring::new(5);
        let mut model = std::collections::VecDeque::new();
        let mut dropped = 0u64;
        let mut x: u64 = 0x1234_5678;
        for i in 0..2_000 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            if x >> 33 & 1 == 0 {
                let v = i as u32;
                let _ = r.push(v);
                if model.len() == 5 {
                    model.pop_front();
                    dropped += 1;
                }
                model.push_back(v);
            } else {
                assert_eq!(r.try_pop(), model.pop_front());
            }
            assert_eq!(r.len(), model.len());
            assert_eq!(r.dropped(), dropped);
        }
    }

    #[test]
    fn pop_timeout_returns_ready_item_immediately() {
        let r = Ring::new(2);
        r.push(5).unwrap();
        let t0 = std::time::Instant::now();
        assert_eq!(r.pop_timeout(Duration::from_secs(5)), Some(5));
        assert!(t0.elapsed() < Duration::from_millis(100));
        // Closed, non-empty ring returns remaining items without waiting.
        r.push(6).unwrap();
        r.close();
        assert_eq!(r.pop_timeout(Duration::from_secs(5)), Some(6));
        assert_eq!(r.pop_timeout(Duration::from_secs(5)), None);
    }

    #[test]
    fn pop_timeout_wakes_on_close() {
        let r = Arc::new(Ring::<u32>::new(1));
        let r2 = Arc::clone(&r);
        let h = std::thread::spawn(move || r2.pop_timeout(Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(10));
        let t0 = std::time::Instant::now();
        r.close();
        assert_eq!(h.join().unwrap(), None);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn closed_ring_drains_remaining() {
        let r = Ring::new(2);
        r.push(7).unwrap();
        r.close();
        assert_eq!(r.pop(), Some(7));
        assert_eq!(r.pop(), None);
    }
}
