//! Token-bucket pacer with a bounded latency escape.
//!
//! Tokens are tracked in `1e-6 byte` units (integers), so timing is
//! deterministic with a manual clock.

const SCALE: i64 = 1_000_000;

/// Token bucket pacing one send queue.
#[derive(Debug)]
pub struct Pacer {
    tokens_scaled: i64,
    last_us: u64,
    rate_bps: u32,
    burst_bytes: usize,
    max_delay_us: u64,
}

impl Pacer {
    /// Create a pacer with a full burst at `now_us`.
    pub fn new(rate_bps: u32, burst_bytes: usize, max_delay_us: u64, now_us: u64) -> Self {
        let burst_bytes = burst_bytes.max(1);
        Self {
            tokens_scaled: burst_bytes as i64 * SCALE,
            last_us: now_us,
            rate_bps: rate_bps.max(1),
            burst_bytes,
            max_delay_us,
        }
    }

    /// Update the send rate in bit/s.
    pub fn set_rate(&mut self, bps: u32) {
        self.rate_bps = bps.max(1);
    }

    /// Current rate in bit/s.
    pub fn rate(&self) -> u32 {
        self.rate_bps
    }

    /// Add tokens for elapsed time up to `now_us`.
    pub fn refill(&mut self, now_us: u64) {
        if now_us <= self.last_us {
            return;
        }
        let dt = now_us - self.last_us;
        self.last_us = now_us;
        // bytes = dt_us * bps / 8 / 1e6; scaled = dt_us * bps / 8
        let add = (dt as i128 * self.rate_bps as i128 / 8) as i64;
        let cap = self.burst_bytes as i64 * SCALE;
        self.tokens_scaled = self.tokens_scaled.saturating_add(add).min(cap);
    }

    /// True when a packet of `len` bytes may be sent now.
    ///
    /// A packet that waited longer than `max_delay_us` is always sendable so
    /// a slow rate never stalls a frame past the latency budget.
    pub fn can_send(&self, now_us: u64, len: usize, enqueue_us: u64) -> bool {
        if now_us.saturating_sub(enqueue_us) >= self.max_delay_us {
            return true;
        }
        self.tokens_scaled >= len as i64 * SCALE
    }

    /// Deduct tokens for a sent packet.
    pub fn consume(&mut self, len: usize) {
        self.tokens_scaled = self.tokens_scaled.saturating_sub(len as i64 * SCALE);
    }

    /// Absolute time when a packet of `len` bytes will be sendable, if known.
    pub fn wake_time_us(&self, now_us: u64, len: usize, enqueue_us: u64) -> u64 {
        if self.can_send(now_us, len, enqueue_us) {
            return now_us;
        }
        let need = len as i64 * SCALE;
        let deficit = (need - self.tokens_scaled).max(0) as i128;
        // time_us = deficit(bytes_scaled) * 8 / rate_bps
        let wait = (deficit * 8 / self.rate_bps as i128) as u64;
        let by_delay = enqueue_us.saturating_add(self.max_delay_us);
        now_us.saturating_add(wait).min(by_delay)
    }

    /// Available tokens in whole bytes (for tests and diagnostics).
    pub fn available_bytes(&self) -> i64 {
        self.tokens_scaled / SCALE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_rate_limit() {
        // 8 Mbit/s = 1 MB/s = 1 byte/us.
        let mut p = Pacer::new(8_000_000, 1000, 100_000, 0);
        // Burst of 1000 bytes is available immediately.
        for _ in 0..10 {
            assert!(p.can_send(0, 100, 0));
            p.consume(100);
        }
        // 101st packet of 100 bytes needs 100 us.
        assert!(!p.can_send(0, 100, 0));
        p.refill(50);
        assert!(!p.can_send(50, 100, 50));
        p.refill(100);
        assert!(p.can_send(100, 100, 100));
    }

    #[test]
    fn tokens_capped_at_burst() {
        let mut p = Pacer::new(8_000_000, 1000, 100_000, 0);
        p.refill(10_000_000);
        assert_eq!(p.available_bytes(), 1000);
    }

    #[test]
    fn max_delay_escape() {
        let mut p = Pacer::new(8_000_000, 100, 5_000, 0);
        for _ in 0..10 {
            p.consume(10);
        }
        p.tokens_scaled = 0;
        assert!(!p.can_send(1_000, 100, 1_000));
        assert!(p.can_send(6_001, 100, 1_000));
        assert_eq!(p.wake_time_us(1_000, 100, 1_000), 1_100);
    }

    #[test]
    fn rate_change() {
        let mut p = Pacer::new(8_000_000, 10_000, 100_000, 0);
        p.tokens_scaled = 0;
        p.set_rate(80_000_000); // 10 bytes/us
        p.refill(100); // +1000 bytes scaled
        assert!(p.available_bytes() >= 1000);
    }

    #[test]
    fn wake_time_computation() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 0);
        p.tokens_scaled = 0;
        // 100 bytes at 1 byte/us -> 100 us.
        assert_eq!(p.wake_time_us(0, 100, 0), 100);
    }

    #[test]
    fn refill_noop_when_not_advanced() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 5);
        let before = p.available_bytes();
        p.refill(5);
        assert_eq!(p.available_bytes(), before);
        p.refill(3);
        assert_eq!(p.available_bytes(), before);
    }

    #[test]
    fn new_clamps_rate_and_burst() {
        let p = Pacer::new(0, 0, 10, 0);
        assert_eq!(p.rate(), 1);
        assert_eq!(p.available_bytes(), 1); // burst max(1)
    }

    #[test]
    fn consume_saturates() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 0);
        p.tokens_scaled = 0;
        p.consume(50);
        assert_eq!(p.available_bytes(), -50);
    }

    #[test]
    fn can_send_false_when_insufficient_and_no_escape() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 0);
        p.tokens_scaled = 0;
        assert!(!p.can_send(0, 10, 0));
    }

    #[test]
    fn wake_time_returns_now_when_can_send() {
        let p = Pacer::new(8_000_000, 1000, 100_000, 0);
        assert_eq!(p.wake_time_us(5, 10, 5), 5);
    }

    #[test]
    fn wake_time_min_by_delay() {
        // very slow rate so wait huge, but max_delay caps
        let mut p = Pacer::new(1, 1, 10, 0);
        p.tokens_scaled = 0;
        let w = p.wake_time_us(0, 100, 0);
        assert!(w <= 10);
    }

    #[test]
    fn set_rate_updates() {
        let mut p = Pacer::new(100, 10, 100, 0);
        p.set_rate(0);
        assert_eq!(p.rate(), 1);
        p.set_rate(500);
        assert_eq!(p.rate(), 500);
    }

    #[test]
    fn available_bytes_floors() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 0);
        p.tokens_scaled = SCALE / 2;
        assert_eq!(p.available_bytes(), 0);
    }

    #[test]
    fn refill_caps_at_burst() {
        let mut p = Pacer::new(8_000_000, 100, 100_000, 0);
        p.refill(10_000);
        assert_eq!(p.available_bytes(), 100);
    }

    #[test]
    fn refill_large_dt_no_overflow() {
        let mut p = Pacer::new(8_000_000, 1000, 100_000, 0);
        p.refill(1_000_000);
        assert!(p.available_bytes() <= 1000);
    }
}
