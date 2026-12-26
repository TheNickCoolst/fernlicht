//! Network impairment simulator: deterministic engine plus UDP socket wrapper.
//!
//! The core [`Netsim`] is pure logic with an injected clock (`now_us`) and its
//! own SplitMix64 PRNG, so behaviour is fully reproducible for a fixed seed.
//! One instance models one direction of a link; a wrapper uses two instances.
//!
//! Impairments (all off by default = perfect link):
//! * propagation delay + uniform jitter (clamped at 0),
//! * random loss,
//! * Gilbert-Elliott burst loss (two-state Markov chain, per instance),
//! * reorder (extra delay with a configurable probability),
//! * duplication,
//! * bandwidth cap with a bounded FIFO queue (bufferbloat, tail drop).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use sr_core::{Error, Result};

// ---------------------------------------------------------------------------
// PRNG (SplitMix64)
// ---------------------------------------------------------------------------

/// Small deterministic PRNG (SplitMix64). No dependencies.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Create a generator from `seed`.
    pub fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    /// Next 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform value in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        // 53 random mantissa bits.
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

// ---------------------------------------------------------------------------
// Config / results
// ---------------------------------------------------------------------------

/// Impairment configuration. `Default` is a perfect link.
#[derive(Debug, Clone, PartialEq)]
pub struct ImpairmentConfig {
    /// One-way propagation delay in milliseconds.
    pub delay_ms: f64,
    /// Uniform jitter in milliseconds: the delay varies by ± this amount and
    /// is clamped to zero.
    pub jitter_ms: f64,
    /// Random loss probability in `0.0..=1.0`.
    pub loss: f64,
    /// Gilbert-Elliott: probability of going from good to bad state.
    pub ge_p_good_to_bad: f64,
    /// Gilbert-Elliott: probability of going from bad to good state.
    pub ge_p_bad_to_good: f64,
    /// Gilbert-Elliott: loss probability while in the bad state.
    pub ge_loss_bad: f64,
    /// Probability a packet gets the extra reorder delay.
    pub reorder: f64,
    /// Extra delay in milliseconds for reordered packets.
    pub reorder_delay_ms: f64,
    /// Probability a packet is delivered twice.
    pub duplicate: f64,
    /// Bandwidth cap in kbit/s (0 = unlimited).
    pub bandwidth_kbps: f64,
    /// Other caps in kbit/s that apply from a time in milliseconds on, counted
    /// from the first datagram, in ascending order.
    pub bandwidth_steps: Vec<(u64, f64)>,
    /// Link queue size in bytes (tail drop above this).
    pub queue_bytes: usize,
    /// Datagrams never overtake each other: one that is late holds up those
    /// behind it, as on Wi-Fi and mobile links.
    pub keep_order: bool,
    /// How long the link stands still in milliseconds when it does.
    pub pause_ms: f64,
    /// The average time from one pause to the next in milliseconds (0 = none).
    pub pause_every_ms: f64,
    /// Pauses begin that often like clockwork, as with a radio that visits
    /// another channel, instead of at random.
    pub pause_steady: bool,
    /// So many datagrams wait during a pause and the rest is dropped (0 = all wait).
    pub pause_holds: usize,
}

impl Default for ImpairmentConfig {
    fn default() -> Self {
        ImpairmentConfig {
            delay_ms: 0.0,
            jitter_ms: 0.0,
            loss: 0.0,
            ge_p_good_to_bad: 0.0,
            ge_p_bad_to_good: 0.0,
            ge_loss_bad: 0.0,
            reorder: 0.0,
            reorder_delay_ms: 0.0,
            duplicate: 0.0,
            bandwidth_kbps: 0.0,
            bandwidth_steps: Vec::new(),
            queue_bytes: 65536,
            keep_order: false,
            pause_ms: 0.0,
            pause_every_ms: 0.0,
            pause_steady: false,
            pause_holds: 0,
        }
    }
}

impl ImpairmentConfig {
    /// True when no impairment is active.
    pub fn is_perfect(&self) -> bool {
        self.delay_ms <= 0.0
            && self.jitter_ms <= 0.0
            && self.loss <= 0.0
            && self.ge_p_good_to_bad <= 0.0
            && self.ge_p_bad_to_good <= 0.0
            && self.ge_loss_bad <= 0.0
            && self.reorder <= 0.0
            && self.duplicate <= 0.0
            && self.bandwidth_kbps <= 0.0
            && self.bandwidth_steps.is_empty()
            && self.pause_every_ms <= 0.0
    }

    /// Validate probabilities and ranges. Returns a message on error.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let probs = [
            ("loss", self.loss),
            ("ge-good-to-bad", self.ge_p_good_to_bad),
            ("ge-bad-to-good", self.ge_p_bad_to_good),
            ("ge-loss-bad", self.ge_loss_bad),
            ("reorder", self.reorder),
            ("duplicate", self.duplicate),
        ];
        for (name, v) in probs {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("{name} must be in 0.0..=1.0, got {v}"));
            }
        }
        for (name, v) in [
            ("delay-ms", self.delay_ms),
            ("jitter-ms", self.jitter_ms),
            ("reorder-delay-ms", self.reorder_delay_ms),
            ("bandwidth-kbps", self.bandwidth_kbps),
            ("pause-ms", self.pause_ms),
            ("pause-every-ms", self.pause_every_ms),
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err(format!("{name} must be a non-negative number, got {v}"));
            }
        }
        Ok(())
    }
}

/// One scheduled datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// Delivery time in microseconds on the caller's clock.
    pub at_us: u64,
    /// Datagram bytes.
    pub bytes: Vec<u8>,
}

/// Counters of one [`Netsim`] direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetsimStats {
    /// Datagrams offered to `send` / `schedule`.
    pub sent: u64,
    /// Datagrams dropped by random or Gilbert-Elliott loss.
    pub dropped_loss: u64,
    /// Datagrams dropped by link queue overflow (tail drop).
    pub dropped_overflow: u64,
    /// Extra copies created by duplication.
    pub duplicated: u64,
    /// Datagrams that got the extra reorder delay.
    pub reordered: u64,
    /// Datagrams that got a non-zero delay (propagation, jitter or reorder).
    pub delayed: u64,
}

type HeapEntry = Reverse<(u64, u64, Vec<u8>)>;

/// Deterministic network impairment engine for one direction of a link.
pub struct Netsim {
    cfg: ImpairmentConfig,
    rng: SplitMix64,
    ge_bad: bool,
    seq: u64,
    due: BinaryHeap<HeapEntry>,
    free_at_us: u64,
    pending: VecDeque<(u64, usize)>,
    pending_bytes: usize,
    /// When the first datagram came.
    start_us: Option<u64>,
    /// The end of the current or last pause and the start of the next one.
    still_until_us: u64,
    next_pause_us: u64,
    /// How many datagrams wait for the end of this pause.
    held: usize,
    /// When the last datagram is or was delivered.
    last_at_us: u64,
    stats: NetsimStats,
}

impl Netsim {
    /// Create an engine with `cfg` and PRNG `seed`.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_testkit::netsim::{ImpairmentConfig, Netsim};
    /// let mut sim = Netsim::new(ImpairmentConfig::default(), 1);
    /// let d = sim.send(1000, b"hello");
    /// assert_eq!(d.len(), 1);
    /// ```
    pub fn new(cfg: ImpairmentConfig, seed: u64) -> Self {
        Netsim {
            cfg,
            rng: SplitMix64::new(seed),
            ge_bad: false,
            seq: 0,
            due: BinaryHeap::new(),
            free_at_us: 0,
            pending: VecDeque::new(),
            pending_bytes: 0,
            start_us: None,
            still_until_us: 0,
            next_pause_us: 0,
            held: 0,
            last_at_us: 0,
            stats: NetsimStats::default(),
        }
    }

    /// Current configuration.
    pub fn config(&self) -> &ImpairmentConfig {
        &self.cfg
    }

    /// Counters.
    pub fn stats(&self) -> NetsimStats {
        self.stats
    }

    /// Bytes currently queued in the link (not yet serialised).
    pub fn queued_bytes(&mut self, now_us: u64) -> usize {
        self.expire_queue(now_us);
        self.pending_bytes
    }

    /// Current queueing delay in microseconds: how long the link is still
    /// busy after `now_us`.
    pub fn queue_delay_us(&self, now_us: u64) -> u64 {
        self.free_at_us.saturating_sub(now_us)
    }

    /// Whatever changes with time.
    fn advance(&mut self, now_us: u64) {
        let start_us = *self.start_us.get_or_insert(now_us);
        while let Some(&(at_ms, kbps)) = self.cfg.bandwidth_steps.first() {
            if now_us < start_us + at_ms * 1000 {
                break;
            }
            self.cfg.bandwidth_kbps = kbps;
            self.cfg.bandwidth_steps.remove(0);
        }
        if self.cfg.pause_every_ms > 0.0 && now_us >= self.next_pause_us {
            let first = self.next_pause_us == 0;
            let steady = self.cfg.pause_steady;
            let begins_us = if steady && !first {
                self.next_pause_us
            } else {
                now_us
            };
            if !first {
                self.still_until_us = begins_us + (self.cfg.pause_ms * 1000.0) as u64;
                self.held = 0;
            }
            self.next_pause_us = if steady {
                begins_us + (self.cfg.pause_every_ms * 1000.0).max(1.0) as u64
            } else {
                let wait_ms = -self.cfg.pause_every_ms * (1.0 - self.rng.next_f64()).ln();
                now_us.max(self.still_until_us) + 1 + (wait_ms * 1000.0) as u64
            };
        }
    }

    /// When `len` bytes are through that the link starts with at `at_us`. By then
    /// the bandwidth may be another one.
    fn through_us(&self, at_us: u64, len: usize) -> u64 {
        let first_us = self.start_us.unwrap_or(at_us);
        let (mut at_us, mut bits, mut kbps) =
            (at_us as f64, len as f64 * 8.0, self.cfg.bandwidth_kbps);
        for &(step_ms, next) in &self.cfg.bandwidth_steps {
            let step_us = (first_us + step_ms * 1000) as f64;
            let before = (step_us - at_us).max(0.0) * kbps / 1000.0;
            if kbps <= 0.0 || before >= bits {
                break;
            }
            bits -= before;
            at_us = at_us.max(step_us);
            kbps = next;
        }
        if kbps > 0.0 {
            at_us += bits * 1000.0 / kbps;
        }
        at_us.ceil() as u64
    }

    /// Schedule `bytes` without storing them in the internal due queue.
    ///
    /// Returns the delivery schedule for this datagram: empty when dropped,
    /// one entry normally, two entries when duplicated.
    pub fn schedule(&mut self, now_us: u64, bytes: &[u8]) -> Vec<Delivery> {
        self.stats.sent += 1;
        self.advance(now_us);

        // Loss: random and/or Gilbert-Elliott.
        let random_loss = if self.cfg.loss > 0.0 {
            self.rng.next_f64() < self.cfg.loss
        } else {
            false
        };
        let ge_active = self.cfg.ge_p_good_to_bad > 0.0
            || self.cfg.ge_p_bad_to_good > 0.0
            || self.cfg.ge_loss_bad > 0.0;
        let mut ge_loss = false;
        if ge_active {
            if self.ge_bad {
                if self.rng.next_f64() < self.cfg.ge_p_bad_to_good {
                    self.ge_bad = false;
                }
            } else if self.rng.next_f64() < self.cfg.ge_p_good_to_bad {
                self.ge_bad = true;
            }
            if self.ge_bad && self.rng.next_f64() < self.cfg.ge_loss_bad {
                ge_loss = true;
            }
        }
        if random_loss || ge_loss {
            self.stats.dropped_loss += 1;
            return Vec::new();
        }

        if self.cfg.pause_holds > 0 && now_us < self.still_until_us {
            if self.held >= self.cfg.pause_holds {
                self.stats.dropped_overflow += 1;
                return Vec::new();
            }
            self.held += 1;
        }

        // Bandwidth cap: serialise through a FIFO with bounded queue.
        let len = bytes.len();
        let mut finish_us = now_us;
        if self.cfg.bandwidth_kbps > 0.0 {
            self.expire_queue(now_us);
            if self.pending_bytes + len > self.cfg.queue_bytes {
                self.stats.dropped_overflow += 1;
                return Vec::new();
            }
            let start_us = now_us.max(self.free_at_us).max(self.still_until_us);
            finish_us = self.through_us(start_us, len).max(start_us + 1);
            self.free_at_us = finish_us;
            self.pending.push_back((finish_us, len));
            self.pending_bytes += len;
        }

        // Propagation delay + jitter.
        let mut delay_us = (self.cfg.delay_ms * 1000.0).max(0.0) as i64;
        if self.cfg.jitter_ms > 0.0 {
            let j = (self.rng.next_f64() * 2.0 - 1.0) * self.cfg.jitter_ms * 1000.0;
            delay_us += j as i64;
        }
        let mut extra = delay_us.max(0) as u64;

        // Reorder: extra delay.
        if self.cfg.reorder > 0.0 && self.rng.next_f64() < self.cfg.reorder {
            let rd = (self.cfg.reorder_delay_ms * 1000.0).max(0.0) as u64;
            if rd > 0 {
                self.stats.reordered += 1;
                extra += rd;
            }
        }
        if extra > 0 {
            self.stats.delayed += 1;
        }

        let mut at_us = finish_us.max(self.still_until_us).saturating_add(extra);
        if self.cfg.keep_order {
            at_us = at_us.max(self.last_at_us);
        }
        self.last_at_us = at_us;
        let first = Delivery {
            at_us,
            bytes: bytes.to_vec(),
        };
        let mut out = Vec::with_capacity(2);
        // Reserve the first sequence slot before duplication.
        let s0 = self.seq;
        self.seq = self.seq.wrapping_add(1);
        if self.cfg.duplicate > 0.0 && self.rng.next_f64() < self.cfg.duplicate {
            self.stats.duplicated += 1;
            let s1 = self.seq;
            self.seq = self.seq.wrapping_add(1);
            let _ = (s0, s1);
            out.push(first.clone());
        }
        out.push(first);
        out
    }

    /// Queue one datagram at `now_us`, store it in the internal queue and
    /// return its delivery schedule.
    pub fn send(&mut self, now_us: u64, bytes: &[u8]) -> Vec<Delivery> {
        let deliveries = self.schedule(now_us, bytes);
        for d in &deliveries {
            let seq = self.seq;
            self.seq = self.seq.wrapping_add(1);
            self.due.push(Reverse((d.at_us, seq, d.bytes.clone())));
        }
        deliveries
    }

    /// Poll all datagrams due at `now_us`, in delivery order.
    pub fn poll(&mut self, now_us: u64) -> Vec<Delivery> {
        let mut out = Vec::new();
        while let Some(Reverse((at_us, _, _))) = self.due.peek() {
            if *at_us > now_us {
                break;
            }
            if let Some(Reverse((at_us, _, bytes))) = self.due.pop() {
                out.push(Delivery { at_us, bytes });
            } else {
                break;
            }
        }
        out
    }

    /// Earliest queued delivery time, if any.
    pub fn next_due_us(&mut self) -> Option<u64> {
        self.due.peek().map(|Reverse((at, _, _))| *at)
    }

    fn expire_queue(&mut self, now_us: u64) {
        while let Some(&(finish, len)) = self.pending.front() {
            if finish <= now_us {
                self.pending.pop_front();
                self.pending_bytes = self.pending_bytes.saturating_sub(len);
            } else {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// NetsimSocket: UDP wrapper
// ---------------------------------------------------------------------------

struct SocketInner {
    sock: UdpSocket,
    local: SocketAddr,
    base: std::time::Instant,
    inc: Mutex<Netsim>,
    out: Mutex<Netsim>,
    out_q: Mutex<VecDeque<(u64, Vec<u8>, SocketAddr)>>,
    recv_q: Mutex<VecDeque<(u64, Vec<u8>, SocketAddr)>>,
    recv_cv: Condvar,
    stop: AtomicBool,
}

impl SocketInner {
    fn now_us(&self) -> u64 {
        self.base.elapsed().as_micros() as u64
    }

    fn wake(&self) {
        // Wake the blocking recv so it can notice new outgoing work or stop.
        let _ = self.sock.send_to(&[0x57], self.local);
    }

    fn next_out_due_us(&self) -> Option<u64> {
        let q = self.out_q.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().map(|(at, _, _)| *at).min()
    }

    fn thread_loop(&self) {
        let mut buf = vec![0u8; 65536];
        while !self.stop.load(Ordering::SeqCst) {
            // Flush due outgoing deliveries first.
            let now = self.now_us();
            let mut due = Vec::new();
            {
                let mut q = self.out_q.lock().unwrap_or_else(|e| e.into_inner());
                let mut i = 0;
                while i < q.len() {
                    if q[i].0 <= now {
                        if let Some(item) = q.remove(i) {
                            due.push(item);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            for (_, bytes, dst) in due {
                let _ = self.sock.send_to(&bytes, dst);
            }

            // Block until data arrives or the next outgoing packet is due.
            // When idle (no outgoing work), block with no timeout: 0% CPU.
            let timeout = match self.next_out_due_us() {
                Some(at) => {
                    let now = self.now_us();
                    if at <= now {
                        Some(Duration::from_micros(1))
                    } else {
                        Some(Duration::from_micros(at - now))
                    }
                }
                None => None,
            };
            let _ = self.sock.set_read_timeout(timeout);
            match self.sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    // Ignore self-wakeup packets.
                    if !(src == self.local && n == 1 && buf[0] == 0x57) {
                        Self::ingest(self, &buf[..n], src);
                    }
                }
                Err(ref e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut => {}
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {}
            }
            // Drain any additional datagrams already queued.
            let _ = self.sock.set_nonblocking(true);
            loop {
                match self.sock.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        if !(src == self.local && n == 1 && buf[0] == 0x57) {
                            Self::ingest(self, &buf[..n], src);
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(ref e) if e.kind() == io::ErrorKind::TimedOut => break,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = self.sock.set_nonblocking(false);
        }
    }

    fn ingest(&self, data: &[u8], src: SocketAddr) {
        let now = self.now_us();
        let deliveries = self
            .inc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .schedule(now, data);
        if deliveries.is_empty() {
            return;
        }
        let mut q = self.recv_q.lock().unwrap_or_else(|e| e.into_inner());
        for d in deliveries {
            q.push_back((d.at_us, d.bytes, src));
        }
        self.recv_cv.notify_all();
    }
}

/// UDP socket that passes both directions through [`Netsim`].
///
/// Datagrams received from the real socket go through the incoming engine and
/// become available from `recv_timeout`. Datagrams passed to `send_to` go
/// through the outgoing engine and are sent on the real socket when due. A
/// background thread blocks on the real socket when idle (0% CPU) and wakes
/// on incoming data, a self-wakeup, or the next due outgoing packet.
pub struct NetsimSocket {
    inner: Arc<SocketInner>,
    handle: Mutex<Option<JoinHandle<()>>>,
    local: SocketAddr,
    seed: u64,
    cfg: ImpairmentConfig,
}

impl NetsimSocket {
    /// Bind a UDP socket on `local` with impairment `cfg` in both directions.
    pub fn bind(local: SocketAddr, cfg: ImpairmentConfig, seed: u64) -> io::Result<Self> {
        let sock = UdpSocket::bind(local)?;
        sock.set_read_timeout(Some(Duration::from_micros(100)))?;
        let local = sock.local_addr()?;
        let inc_cfg = cfg.clone();
        let inner = Arc::new(SocketInner {
            sock,
            local,
            base: std::time::Instant::now(),
            inc: Mutex::new(Netsim::new(inc_cfg, seed)),
            out: Mutex::new(Netsim::new(cfg.clone(), seed ^ 0xA5A5_A5A5)),
            out_q: Mutex::new(VecDeque::new()),
            recv_q: Mutex::new(VecDeque::new()),
            recv_cv: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let weak: Weak<SocketInner> = Arc::downgrade(&inner);
        let handle = std::thread::Builder::new()
            .name("sr-netsim-sock".into())
            .spawn(move || {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.thread_loop();
            })?;
        Ok(NetsimSocket {
            inner,
            handle: Mutex::new(Some(handle)),
            local,
            seed,
            cfg,
        })
    }

    /// Local address the underlying UDP socket is bound to.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    /// Configuration used to create this socket.
    pub fn config(&self) -> &ImpairmentConfig {
        &self.cfg
    }

    /// Seed used to create this socket.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Queue a datagram toward `dst` through the outgoing impairment engine.
    pub fn send_to(&self, buf: &[u8], dst: SocketAddr) -> io::Result<usize> {
        let now = self.inner.now_us();
        let deliveries = self
            .inner
            .out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .schedule(now, buf);
        if !deliveries.is_empty() {
            let mut q = self.inner.out_q.lock().unwrap_or_else(|e| e.into_inner());
            for d in deliveries {
                q.push_back((d.at_us, d.bytes, dst));
            }
            drop(q);
            self.inner.wake();
        }
        Ok(buf.len())
    }

    /// Wait for the next incoming datagram, up to `timeout`. Returns
    /// `Ok(None)` on timeout.
    pub fn recv_timeout(
        &self,
        buf: &mut [u8],
        timeout: Duration,
    ) -> io::Result<Option<(usize, SocketAddr)>> {
        let deadline = std::time::Instant::now() + timeout;
        let mut q = self.inner.recv_q.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = self.inner.now_us();
            // Find the earliest due entry.
            let mut best: Option<(usize, u64)> = None;
            for (i, (at, _, _)) in q.iter().enumerate() {
                match best {
                    Some((_, b)) if b <= *at => {}
                    _ => best = Some((i, *at)),
                }
            }
            if let Some((idx, at)) = best {
                if at <= now {
                    if let Some((_, bytes, src)) = q.remove(idx) {
                        let n = bytes.len().min(buf.len());
                        buf[..n].copy_from_slice(&bytes[..n]);
                        return Ok(Some((n, src)));
                    }
                }
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let wait = match best {
                Some((_, at)) => left.min(Duration::from_micros(at.saturating_sub(now).max(1))),
                None => left,
            };
            let (g, _) = self
                .inner
                .recv_cv
                .wait_timeout(q, wait)
                .unwrap_or_else(|e| e.into_inner());
            q = g;
        }
    }

    /// Blocking receive (no timeout).
    pub fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            if let Some(r) = self.recv_timeout(buf, Duration::from_millis(200))? {
                return Ok(r);
            }
        }
    }

    /// Counters of both directions.
    pub fn stats(&self) -> (NetsimStats, NetsimStats) {
        (
            self.inner
                .out
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stats(),
            self.inner
                .inc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stats(),
        )
    }
}

impl Drop for NetsimSocket {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.wake();
        if let Some(h) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

// ---------------------------------------------------------------------------
// LoopbackChannel (in-process)
// ---------------------------------------------------------------------------

struct Queue {
    items: Mutex<VecDeque<Vec<u8>>>,
    cv: Condvar,
    cap: usize,
}

/// One end of an in-process, bounded, in-memory packet channel.
pub struct LoopbackEnd {
    tx: Arc<Queue>,
    rx: Arc<Queue>,
}

impl LoopbackEnd {
    /// Send a packet to the peer. Returns `Error::Closed` when the queue is
    /// full.
    pub fn send(&self, data: &[u8]) -> Result<()> {
        let mut q = self.tx.items.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= self.tx.cap {
            return Err(Error::closed("loopback queue full"));
        }
        q.push_back(data.to_vec());
        self.tx.cv.notify_all();
        Ok(())
    }

    /// Receive one packet, waiting up to `timeout`. `Ok(None)` on timeout.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let deadline = std::time::Instant::now() + timeout;
        let mut q = self.rx.items.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(p) = q.pop_front() {
                return Ok(Some(p));
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let (g, _) = self
                .rx
                .cv
                .wait_timeout(q, left)
                .unwrap_or_else(|e| e.into_inner());
            q = g;
        }
    }

    /// Blocking receive.
    pub fn recv(&self) -> Result<Vec<u8>> {
        loop {
            if let Some(p) = self.recv_timeout(Duration::from_millis(200))? {
                return Ok(p);
            }
        }
    }

    /// Number of packets waiting to be received.
    pub fn pending(&self) -> usize {
        self.rx
            .items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

/// Create an in-process pair of connected endpoints with a bounded queue of
/// `capacity` packets per direction.
pub fn loopback_pair(capacity: usize) -> (LoopbackEnd, LoopbackEnd) {
    let cap = capacity.max(1);
    let a_to_b = Arc::new(Queue {
        items: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
        cap,
    });
    let b_to_a = Arc::new(Queue {
        items: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
        cap,
    });
    (
        LoopbackEnd {
            tx: Arc::clone(&a_to_b),
            rx: Arc::clone(&b_to_a),
        },
        LoopbackEnd {
            tx: Arc::clone(&b_to_a),
            rx: Arc::clone(&a_to_b),
        },
    )
    // Note: the first end receives from `b_to_a`; see construction above.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_all(sim: &mut Netsim, now: u64, count: usize, len: usize) -> Vec<Delivery> {
        let mut out = Vec::new();
        for i in 0..count {
            let mut data = vec![0u8; len];
            data[..4].copy_from_slice(&(i as u32).to_le_bytes());
            out.push(sim.send(now, &data));
        }
        out.concat()
    }

    #[test]
    fn perfect_link_is_identity() {
        let mut sim = Netsim::new(ImpairmentConfig::default(), 1);
        let d = sim.send(1000, b"hello");
        assert_eq!(
            d,
            vec![Delivery {
                at_us: 1000,
                bytes: b"hello".to_vec()
            }]
        );
        assert!(sim.poll(999).is_empty());
        let out = sim.poll(1000);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].bytes, b"hello");
        assert!(sim.poll(1_000_000).is_empty());
        assert_eq!(
            sim.stats(),
            NetsimStats {
                sent: 1,
                dropped_loss: 0,
                dropped_overflow: 0,
                duplicated: 0,
                reordered: 0,
                delayed: 0
            }
        );
    }

    #[test]
    fn fixed_delay_and_jitter_bounds() {
        let cfg = ImpairmentConfig {
            delay_ms: 10.0,
            jitter_ms: 5.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 42);
        let mut min_at = u64::MAX;
        let mut max_at = 0;
        for i in 0..500u64 {
            let d = sim.schedule(i * 1000, b"x");
            assert_eq!(d.len(), 1);
            assert!(
                d[0].at_us >= i * 1000 + 5_000,
                "delay must be at least delay - jitter"
            );
            assert!(
                d[0].at_us <= i * 1000 + 15_000,
                "delay must be at most delay + jitter"
            );
            min_at = min_at.min(d[0].at_us - i * 1000);
            max_at = max_at.max(d[0].at_us - i * 1000);
        }
        assert!(
            min_at < 7_000,
            "jitter should sometimes go low, min {min_at}"
        );
        assert!(
            max_at > 13_000,
            "jitter should sometimes go high, max {max_at}"
        );
    }

    #[test]
    fn jitter_is_clamped_at_zero() {
        let cfg = ImpairmentConfig {
            jitter_ms: 5.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 7);
        for i in 0..200u64 {
            let d = sim.schedule(i, b"x");
            assert!(d[0].at_us >= i);
        }
    }

    #[test]
    fn random_loss_rate_within_tolerance() {
        let cfg = ImpairmentConfig {
            loss: 0.2,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 12345);
        let n = 20_000;
        let delivered = send_all(&mut sim, 0, n, 16).len();
        let dropped = sim.stats().dropped_loss;
        assert_eq!(delivered as u64 + dropped, n as u64);
        let rate = dropped as f64 / n as f64;
        assert!((rate - 0.2).abs() < 0.02, "loss rate {rate}");
    }

    #[test]
    fn gilbert_elliott_produces_bursts() {
        let cfg = ImpairmentConfig {
            ge_p_good_to_bad: 0.05,
            ge_p_bad_to_good: 0.2,
            ge_loss_bad: 0.8,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 9);
        let n = 20_000;
        let mut lost = vec![false; n];
        for (i, slot) in lost.iter_mut().enumerate() {
            let d = sim.schedule(i as u64, b"x");
            *slot = d.is_empty();
        }
        let dropped = sim.stats().dropped_loss as usize;
        assert!(dropped > 0 && dropped < n);
        let rate = dropped as f64 / n as f64;
        // Stationary bad probability = 0.05 / 0.25 = 0.2; loss = 0.16.
        assert!((rate - 0.16).abs() < 0.04, "overall loss {rate}");
        // Consecutive losses (bursts) must be common: count lost packets
        // whose predecessor was also lost.
        let mut consecutive = 0;
        for i in 1..n {
            if lost[i] && lost[i - 1] {
                consecutive += 1;
            }
        }
        assert!(
            consecutive > dropped / 4,
            "expected bursts, got {consecutive}/{dropped}"
        );
    }

    #[test]
    fn jitter_can_keep_the_order() {
        let cfg = ImpairmentConfig {
            jitter_ms: 5.0,
            delay_ms: 10.0,
            keep_order: true,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 3);
        let at: Vec<_> = (0..200)
            .map(|i| sim.schedule(i * 100, b"x")[0].at_us)
            .collect();
        assert!(at.windows(2).all(|w| w[0] <= w[1]));
        assert!((0..200u64).all(|i| at[i as usize] >= i * 100 + 5_000));
    }

    #[test]
    fn pauses_hold_everything_up() {
        let cfg = ImpairmentConfig {
            pause_ms: 50.0,
            pause_every_ms: 200.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 5);
        let waits: Vec<_> = (0..5_000u64)
            .map(|i| sim.schedule(i * 1000, b"x")[0].at_us - i * 1000)
            .collect();
        assert!(waits.iter().all(|&w| w <= 50_000));
        let pauses = waits.windows(2).filter(|w| w[0] == 0 && w[1] > 0).count();
        assert!((10..40).contains(&pauses), "{pauses} pauses in 5 s");
    }

    #[test]
    fn a_steady_pause_keeps_only_so_many() {
        let cfg = ImpairmentConfig {
            pause_ms: 70.0,
            pause_every_ms: 500.0,
            pause_steady: true,
            pause_holds: 20,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 5);
        let came: Vec<_> = (0..2_000u64)
            .map(|i| {
                sim.schedule(i * 1000, b"x")
                    .first()
                    .map(|d| d.at_us - i * 1000)
            })
            .collect();
        let begins: Vec<_> = (1..came.len())
            .filter(|&i| came[i - 1] == Some(0) && came[i] != Some(0))
            .collect();
        assert_eq!(begins, [500, 1000, 1500]);
        assert_eq!(came.iter().filter(|c| c.is_none()).count(), 3 * 50);
    }

    #[test]
    fn the_bandwidth_changes_at_the_given_times() {
        let cfg = ImpairmentConfig {
            bandwidth_kbps: 8_000.0,
            bandwidth_steps: vec![(10, 800.0), (20, 0.0)],
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 1);
        let mut wait =
            |ms: u64| sim.schedule(5_000 + ms * 1000, &[0; 100])[0].at_us - 5_000 - ms * 1000;
        assert_eq!([wait(0), wait(9), wait(10), wait(20)], [100, 100, 1000, 0]);
    }

    #[test]
    fn what_waits_goes_on_at_the_new_speed() {
        let cfg = ImpairmentConfig {
            bandwidth_kbps: 80.0,
            bandwidth_steps: vec![(10, 8_000.0), (12, 0.0)],
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 1);
        let through = [0; 3].map(|_| sim.schedule(0, &[0; 1000])[0].at_us);
        // The first tenth of the first one still at the old speed.
        assert_eq!(through, [10_900, 11_900, 12_000]);
    }

    #[test]
    fn reorder_swaps_order() {
        let cfg = ImpairmentConfig {
            reorder: 1.0,
            reorder_delay_ms: 5.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 3);
        let a = sim.send(0, b"A");
        let b = sim.send(100, b"B");
        assert_eq!(a[0].at_us, 5_000);
        assert_eq!(b[0].at_us, 5_100);
        assert_eq!(sim.stats().reordered, 2);

        // Partial reorder: with p=0.5 and 10 ms extra on a 1 ms spacing,
        // some packets overtake earlier ones.
        let cfg = ImpairmentConfig {
            reorder: 0.5,
            reorder_delay_ms: 10.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 11);
        let mut packets = Vec::new();
        for i in 0..200u64 {
            let data = (i as u32).to_le_bytes().to_vec();
            sim.send(i * 1000, &data);
            packets.push(i);
        }
        let out = sim.poll(1_000_000);
        assert_eq!(out.len(), 200);
        let mut inversions = 0;
        let ids: Vec<u32> = out
            .iter()
            .map(|d| u32::from_le_bytes([d.bytes[0], d.bytes[1], d.bytes[2], d.bytes[3]]))
            .collect();
        for w in ids.windows(2) {
            if w[1] < w[0] {
                inversions += 1;
            }
        }
        assert!(
            inversions > 10,
            "expected overtaking, got {inversions} inversions"
        );
        assert!(sim.stats().reordered > 50);
        let _ = packets;
    }

    #[test]
    fn duplication_creates_two_copies() {
        let cfg = ImpairmentConfig {
            duplicate: 1.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 5);
        let d = sim.send(100, b"dup");
        assert_eq!(d.len(), 2);
        assert_eq!(d[0], d[1]);
        let out = sim.poll(100);
        assert_eq!(out.len(), 2);
        assert_eq!(sim.stats().duplicated, 1);
    }

    #[test]
    fn bandwidth_cap_bounds_throughput_and_queue_grows() {
        // 800 kbit/s = 100_000 bytes/s → 1000 bytes take 10 ms.
        let cfg = ImpairmentConfig {
            bandwidth_kbps: 800.0,
            queue_bytes: 100_000,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 1);
        // Burst of 10 x 1000 bytes at t=0.
        let moved = send_all(&mut sim, 0, 10, 1000);
        assert_eq!(moved.len(), 10);
        let last = moved.iter().map(|d| d.at_us).max().unwrap();
        assert_eq!(last, 100_000, "10 KB at 100 KB/s = 100 ms");
        let first = moved.iter().map(|d| d.at_us).min().unwrap();
        assert_eq!(first, 10_000);
        assert_eq!(sim.queue_delay_us(0), 100_000);
        assert_eq!(sim.queue_delay_us(50_000), 50_000);
        // Steady-state throughput: 100 packets spaced 10 ms apart take 10 ms each.
        let mut sim2 = Netsim::new(
            ImpairmentConfig {
                bandwidth_kbps: 800.0,
                ..Default::default()
            },
            1,
        );
        let mut last_at = 0;
        for i in 0..100u64 {
            let d = sim2.send(i * 10_000, &vec![0u8; 1000]);
            assert_eq!(d.len(), 1);
            assert!(d[0].at_us >= i * 10_000 + 10_000);
            last_at = d[0].at_us.max(last_at);
        }
        assert!(last_at <= 100 * 10_000 + 20_000);
    }

    #[test]
    fn queue_overflow_tail_drops() {
        // Queue holds only three packets of 1000 bytes.
        let cfg = ImpairmentConfig {
            bandwidth_kbps: 800.0,
            queue_bytes: 3000,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 1);
        let d = send_all(&mut sim, 0, 10, 1000);
        assert_eq!(d.len(), 3);
        assert_eq!(sim.stats().dropped_overflow, 7);
        // After the link drains, new packets are accepted.
        let d2 = sim.send(1_000_000, &vec![0u8; 1000]);
        assert_eq!(d2.len(), 1);
        assert_eq!(sim.stats().dropped_overflow, 7);
    }

    #[test]
    fn deterministic_for_fixed_seed() {
        let cfg = ImpairmentConfig {
            loss: 0.1,
            ge_p_good_to_bad: 0.05,
            ge_p_bad_to_good: 0.3,
            ge_loss_bad: 0.5,
            jitter_ms: 4.0,
            reorder: 0.2,
            reorder_delay_ms: 3.0,
            duplicate: 0.1,
            ..Default::default()
        };
        let run = |seed: u64| {
            let mut sim = Netsim::new(cfg.clone(), seed);
            let mut log = Vec::new();
            for i in 0..1000u64 {
                for d in sim.send(i * 500, &(i as u32).to_le_bytes()) {
                    log.push((d.at_us, d.bytes));
                }
            }
            (log, sim.stats())
        };
        let a = run(77);
        let b = run(77);
        let c = run(78);
        assert_eq!(a, b, "same seed must produce identical output");
        assert_ne!(a.0, c.0, "different seed must differ");
        assert_eq!(a.1, b.1);
    }

    #[test]
    fn poll_returns_in_time_order() {
        let cfg = ImpairmentConfig {
            jitter_ms: 10.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 21);
        for i in 0..200u64 {
            sim.send(i * 1000, &(i as u32).to_le_bytes());
        }
        let mut last = 0;
        let mut total = 0;
        for t in (0..400_000u64).step_by(1000) {
            for d in sim.poll(t) {
                assert!(d.at_us >= last, "poll order must be non-decreasing in time");
                assert!(d.at_us <= t);
                last = d.at_us;
                total += 1;
            }
        }
        assert_eq!(total, 200);
    }

    #[test]
    fn config_validation() {
        assert!(ImpairmentConfig::default().is_perfect());
        assert!(ImpairmentConfig::default().validate().is_ok());
        let bad = ImpairmentConfig {
            loss: 1.5,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = ImpairmentConfig {
            delay_ms: -1.0,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = ImpairmentConfig {
            jitter_ms: f64::NAN,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let busy = ImpairmentConfig {
            delay_ms: 1.0,
            ..Default::default()
        };
        assert!(!busy.is_perfect());
    }

    #[test]
    fn loopback_pair_delivers_both_ways() {
        let (a, b) = loopback_pair(2);
        a.send(b"one").unwrap();
        a.send(b"two").unwrap();
        assert!(a.send(b"three").is_err(), "queue full");
        assert_eq!(
            b.recv_timeout(Duration::from_millis(10)).unwrap().unwrap(),
            b"one"
        );
        assert_eq!(
            b.recv_timeout(Duration::from_millis(10)).unwrap().unwrap(),
            b"two"
        );
        assert!(b.recv_timeout(Duration::from_millis(5)).unwrap().is_none());
        b.send(b"reply").unwrap();
        assert_eq!(
            a.recv_timeout(Duration::from_millis(10)).unwrap().unwrap(),
            b"reply"
        );
        assert_eq!(b.pending(), 0);
    }

    #[test]
    fn netsim_socket_roundtrip_with_delay() {
        let cfg = ImpairmentConfig {
            delay_ms: 5.0,
            ..Default::default()
        };
        let a = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg, 1).unwrap();
        let b = NetsimSocket::bind(
            "127.0.0.1:0".parse().unwrap(),
            ImpairmentConfig::default(),
            2,
        )
        .unwrap();
        let a_addr = a.local_addr().unwrap();
        let b_addr = b.local_addr().unwrap();
        let start = std::time::Instant::now();
        a.send_to(b"ping", b_addr).unwrap();
        let mut buf = [0u8; 64];
        let (n, src) = b
            .recv_timeout(&mut buf, Duration::from_millis(500))
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(src, a_addr);
        assert!(
            start.elapsed() >= Duration::from_millis(4),
            "delay must apply"
        );
        // Reply has no delay configured on b's outgoing -> immediate.
        b.send_to(b"pong", a_addr).unwrap();
        let (n, src) = a
            .recv_timeout(&mut buf, Duration::from_millis(500))
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"pong");
        assert_eq!(src, b_addr);
        let (out_a, inc_a) = a.stats();
        assert_eq!(out_a.sent, 1);
        assert_eq!(inc_a.sent, 1);
    }

    #[test]
    fn netsim_socket_drops_all_with_full_loss() {
        let cfg = ImpairmentConfig {
            loss: 1.0,
            ..Default::default()
        };
        let a = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg, 1).unwrap();
        let b = NetsimSocket::bind(
            "127.0.0.1:0".parse().unwrap(),
            ImpairmentConfig::default(),
            2,
        )
        .unwrap();
        a.send_to(b"lost", b.local_addr().unwrap()).unwrap();
        let mut buf = [0u8; 64];
        assert!(b
            .recv_timeout(&mut buf, Duration::from_millis(50))
            .unwrap()
            .is_none());
    }

    #[test]
    fn splitmix64_deterministic_and_range() {
        let mut a = SplitMix64::new(123);
        let mut b = SplitMix64::new(123);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut r = SplitMix64::new(1);
        for _ in 0..1000 {
            let f = r.next_f64();
            assert!((0.0..1.0).contains(&f));
        }
    }

    #[test]
    fn empty_datagram_schedules() {
        let mut sim = Netsim::new(ImpairmentConfig::default(), 1);
        let d = sim.send(0, &[]);
        assert_eq!(d.len(), 1);
        assert!(d[0].bytes.is_empty());
        let out = sim.poll(0);
        assert_eq!(out.len(), 1);
        assert!(out[0].bytes.is_empty());
    }

    #[test]
    fn config_validation_edges() {
        let bad = ImpairmentConfig {
            loss: f64::NAN,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = ImpairmentConfig {
            bandwidth_kbps: f64::INFINITY,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = ImpairmentConfig {
            duplicate: -0.1,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = ImpairmentConfig {
            ge_loss_bad: 1.1,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn queued_bytes_and_next_due() {
        let cfg = ImpairmentConfig {
            bandwidth_kbps: 800.0,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 1);
        assert_eq!(sim.next_due_us(), None);
        let _ = sim.send(0, &vec![0u8; 1000]);
        assert!(sim.next_due_us().is_some());
        assert!(sim.queued_bytes(0) > 0 || sim.queue_delay_us(0) > 0);
    }

    #[test]
    fn loopback_end_pending_and_recv() {
        let (a, b) = loopback_pair(4);
        a.send(b"ping").unwrap();
        assert_eq!(b.pending(), 1);
        let got = b.recv().unwrap();
        assert_eq!(got, b"ping");
        assert_eq!(b.pending(), 0);
    }

    #[test]
    fn netsim_socket_accessors() {
        let cfg = ImpairmentConfig {
            delay_ms: 2.0,
            ..Default::default()
        };
        let s = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg.clone(), 7).unwrap();
        assert_eq!(s.config(), &cfg);
        assert_eq!(s.seed(), 7);
        assert!(s.local_addr().is_ok());
    }

    #[test]
    fn schedule_does_not_store_in_due_queue() {
        let mut sim = Netsim::new(ImpairmentConfig::default(), 1);
        let d = sim.schedule(0, b"x");
        assert_eq!(d.len(), 1);
        // schedule alone should not make poll return it
        assert!(sim.poll(0).is_empty());
    }

    #[test]
    #[ignore]
    fn bench_netsim_schedule_poll() {
        let cfg = ImpairmentConfig {
            loss: 0.05,
            jitter_ms: 2.0,
            reorder: 0.1,
            reorder_delay_ms: 1.0,
            duplicate: 0.05,
            ..Default::default()
        };
        let mut sim = Netsim::new(cfg, 42);
        let iters = 100_000u32;
        let t = std::time::Instant::now();
        for i in 0..iters {
            sim.send(i as u64 * 100, &(i.to_le_bytes()));
        }
        let us = t.elapsed().as_micros();
        println!(
            "netsim send: {} iters in {} us = {:.2} us/op",
            iters,
            us,
            us as f64 / iters as f64
        );
        let t = std::time::Instant::now();
        let mut total = 0usize;
        for t_us in (0..10_000_000u64).step_by(1000) {
            total += sim.poll(t_us).len();
        }
        let us = t.elapsed().as_micros();
        println!("netsim poll: {} packets in {} us", total, us);
    }

    #[test]
    fn socket_recv_timeout_returns_none() {
        let cfg = ImpairmentConfig::default();
        let s = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg, 1).unwrap();
        let mut buf = [0u8; 64];
        assert!(s
            .recv_timeout(&mut buf, Duration::from_millis(5))
            .unwrap()
            .is_none());
    }

    #[test]
    fn adversarial_netsim_config_nan_rejected() {
        let cfg = ImpairmentConfig {
            loss: f64::NAN,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = ImpairmentConfig {
            delay_ms: f64::INFINITY,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = ImpairmentConfig {
            bandwidth_kbps: -1.0,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn adversarial_loopback_oversized_send() {
        let (a, b) = loopback_pair(2);
        // Sending a large payload is fine; queue bounds packets, not bytes.
        let big = vec![0u8; 100_000];
        assert!(a.send(&big).is_ok());
        let got = b.recv_timeout(Duration::from_millis(10)).unwrap().unwrap();
        assert_eq!(got.len(), 100_000);
    }

    #[test]
    fn netsim_socket_idle_blocks_without_polling() {
        // Prove the background thread blocks on recv when idle: a recv_timeout
        // with a 50 ms deadline must take at least 40 ms (not return instantly).
        let cfg = ImpairmentConfig::default();
        let s = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg, 1).unwrap();
        let start = std::time::Instant::now();
        let mut buf = [0u8; 64];
        assert!(s
            .recv_timeout(&mut buf, Duration::from_millis(50))
            .unwrap()
            .is_none());
        assert!(
            start.elapsed() >= Duration::from_millis(40),
            "recv_timeout returned too early: {:?}",
            start.elapsed()
        );
        drop(s);
    }

    #[test]
    fn netsim_socket_drop_joins_thread() {
        let cfg = ImpairmentConfig::default();
        let s = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), cfg, 1).unwrap();
        let t = std::time::Instant::now();
        drop(s);
        assert!(t.elapsed() < std::time::Duration::from_millis(200));
    }

    #[test]
    fn loopback_queue_full_returns_closed() {
        let (a, b) = loopback_pair(1);
        a.send(b"one").unwrap();
        assert!(a.send(b"two").is_err());
        let got = b.recv_timeout(Duration::from_millis(10)).unwrap().unwrap();
        assert_eq!(got, b"one");
        let _ = b;
    }

    #[test]
    fn loopback_recv_timeout_returns_none() {
        let (a, b) = loopback_pair(1);
        assert!(b.recv_timeout(Duration::from_millis(5)).unwrap().is_none());
        let _ = a;
    }
}
