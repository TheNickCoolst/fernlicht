//! Per-stage stats: lock-free counters, fixed latency rings and the `--stats`
//! line format.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Capacity of the latency sample rings.
pub const LATENCY_RING: usize = 256;

/// Fixed-size ring of microsecond latency samples (no allocation on push).
#[derive(Debug)]
pub struct LatencyRing {
    samples: [u32; LATENCY_RING],
    len: usize,
    next: usize,
}

impl Default for LatencyRing {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyRing {
    /// Create an empty ring.
    pub const fn new() -> Self {
        LatencyRing {
            samples: [0; LATENCY_RING],
            len: 0,
            next: 0,
        }
    }

    /// Record a sample in microseconds.
    pub fn push(&mut self, us: u32) {
        self.samples[self.next] = us;
        self.next = (self.next + 1) % LATENCY_RING;
        if self.len < LATENCY_RING {
            self.len += 1;
        }
    }

    /// Number of samples recorded (at most the ring size).
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when no samples were recorded.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Mean of the samples (integer division).
    pub fn avg(&self) -> u32 {
        if self.len == 0 {
            0
        } else {
            let sum: u64 = self.samples[..self.len].iter().map(|&v| v as u64).sum();
            (sum / self.len as u64) as u32
        }
    }

    /// 99th percentile (nearest rank) without heap allocation.
    pub fn p99(&self) -> u32 {
        if self.len == 0 {
            return 0;
        }
        let mut tmp = [0u32; LATENCY_RING];
        tmp[..self.len].copy_from_slice(&self.samples[..self.len]);
        tmp[..self.len].sort_unstable();
        let rank = ((self.len as f64) * 0.99).ceil() as usize;
        let idx = rank.saturating_sub(1).min(self.len - 1);
        tmp[idx]
    }

    /// Maximum sample.
    pub fn max(&self) -> u32 {
        self.samples[..self.len].iter().copied().max().unwrap_or(0)
    }
}

/// Snapshot of a stats window (deltas since the previous snapshot).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSnapshot {
    /// Captured frames per second.
    pub fps_capture: f64,
    /// Encoded frames per second.
    pub fps_encode: f64,
    /// Frames handed to the link per second.
    pub fps_send: f64,
    /// Encoded bitrate in kbit/s.
    pub bitrate_kbps: f64,
    /// Captured frames in the window.
    pub frames_captured: u64,
    /// Encoded frames in the window.
    pub frames_encoded: u64,
    /// Frames handed to the link in the window.
    pub frames_sent: u64,
    /// Keyframes in the window.
    pub keyframes: u64,
    /// Frames dropped due to queue overflow in the window.
    pub frames_dropped: u64,
    /// Encoded bytes in the window.
    pub bytes_encoded: u64,
}

/// Latency summary for the stats line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencySummary {
    /// Average encode time in microseconds.
    pub enc_avg_us: u32,
    /// p99 encode time in microseconds.
    pub enc_p99_us: u32,
    /// Average send time in microseconds.
    pub send_avg_us: u32,
    /// p99 send time in microseconds.
    pub send_p99_us: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct PrevWindow {
    us: u64,
    captured: u64,
    encoded: u64,
    sent: u64,
    keyframes: u64,
    dropped: u64,
    bytes: u64,
}

/// Shared stats for a streaming session. Writers are the pipeline/audio
/// threads; the control thread takes window snapshots.
#[derive(Debug)]
pub struct Stats {
    frames_captured: AtomicU64,
    frames_encoded: AtomicU64,
    frames_sent: AtomicU64,
    keyframes: AtomicU64,
    frames_dropped: AtomicU64,
    bytes_encoded: AtomicU64,
    timeouts: AtomicU64,
    keepalives: AtomicU64,
    bitrate_cmds: AtomicU64,
    fps_cmds: AtomicU64,
    keyframe_reqs: AtomicU64,
    resolution_changes: AtomicU64,
    audio_packets: AtomicU64,
    audio_bytes: AtomicU64,
    encode_ring: Mutex<LatencyRing>,
    send_ring: Mutex<LatencyRing>,
    prev: Mutex<PrevWindow>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}

impl Stats {
    /// Create zeroed stats. The first snapshot starts the window at t=0.
    pub fn new() -> Self {
        Stats {
            frames_captured: AtomicU64::new(0),
            frames_encoded: AtomicU64::new(0),
            frames_sent: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
            bytes_encoded: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            keepalives: AtomicU64::new(0),
            bitrate_cmds: AtomicU64::new(0),
            fps_cmds: AtomicU64::new(0),
            keyframe_reqs: AtomicU64::new(0),
            resolution_changes: AtomicU64::new(0),
            audio_packets: AtomicU64::new(0),
            audio_bytes: AtomicU64::new(0),
            encode_ring: Mutex::new(LatencyRing::new()),
            send_ring: Mutex::new(LatencyRing::new()),
            prev: Mutex::new(PrevWindow::default()),
        }
    }

    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// Record one captured frame.
    pub fn record_captured(&self) {
        Self::add(&self.frames_captured, 1);
    }

    /// Record one encoded frame: payload bytes and encode latency.
    pub fn record_encoded(&self, bytes: u32, enc_us: u32) {
        Self::add(&self.frames_encoded, 1);
        Self::add(&self.bytes_encoded, bytes as u64);
        lock(&self.encode_ring).push(enc_us);
    }

    /// Record one keyframe (also counted in `frames_encoded`).
    pub fn record_keyframe(&self) {
        Self::add(&self.keyframes, 1);
    }

    /// Record one frame handed to the link with its send latency.
    pub fn record_sent(&self, send_us: u32) {
        Self::add(&self.frames_sent, 1);
        lock(&self.send_ring).push(send_us);
    }

    /// Record dropped frames (queue overflow).
    pub fn record_dropped(&self, n: u64) {
        Self::add(&self.frames_dropped, n);
    }

    /// Record a capture timeout (static screen, no damage).
    pub fn record_timeout(&self) {
        Self::add(&self.timeouts, 1);
    }

    /// Record one control keepalive sent.
    pub fn record_keepalive(&self) {
        Self::add(&self.keepalives, 1);
    }

    /// Record a bitrate command delivered to the encoder.
    pub fn record_bitrate_cmd(&self) {
        Self::add(&self.bitrate_cmds, 1);
    }

    /// Record an fps command delivered to the encoder.
    pub fn record_fps_cmd(&self) {
        Self::add(&self.fps_cmds, 1);
    }

    /// Record a keyframe request (forced keyframe consumed).
    pub fn record_keyframe_req(&self) {
        Self::add(&self.keyframe_reqs, 1);
    }

    /// Record a successful adaptive resolution change.
    pub fn record_resolution_change(&self) {
        Self::add(&self.resolution_changes, 1);
    }

    /// Number of adaptive resolution changes applied by the pipeline.
    pub fn resolution_changes(&self) -> u64 {
        self.resolution_changes.load(Ordering::Relaxed)
    }

    /// Record one encoded audio packet sent.
    pub fn record_audio_packet(&self, bytes: u32) {
        Self::add(&self.audio_packets, 1);
        Self::add(&self.audio_bytes, bytes as u64);
    }

    /// (audio packets, audio bytes) sent so far.
    pub fn audio_counts(&self) -> (u64, u64) {
        (
            self.audio_packets.load(Ordering::Relaxed),
            self.audio_bytes.load(Ordering::Relaxed),
        )
    }

    /// Raw counters: (captured, encoded, sent, dropped, timeouts, keepalives).
    pub fn raw(&self) -> (u64, u64, u64, u64, u64, u64) {
        (
            self.frames_captured.load(Ordering::Relaxed),
            self.frames_encoded.load(Ordering::Relaxed),
            self.frames_sent.load(Ordering::Relaxed),
            self.frames_dropped.load(Ordering::Relaxed),
            self.timeouts.load(Ordering::Relaxed),
            self.keepalives.load(Ordering::Relaxed),
        )
    }

    /// Raw command counters: (bitrate, fps, keyframe).
    pub fn command_counts(&self) -> (u64, u64, u64) {
        (
            self.bitrate_cmds.load(Ordering::Relaxed),
            self.fps_cmds.load(Ordering::Relaxed),
            self.keyframe_reqs.load(Ordering::Relaxed),
        )
    }

    /// Latency summary (avg/p99 encode and send).
    pub fn latency(&self) -> LatencySummary {
        let enc = lock(&self.encode_ring);
        let send = lock(&self.send_ring);
        LatencySummary {
            enc_avg_us: enc.avg(),
            enc_p99_us: enc.p99(),
            send_avg_us: send.avg(),
            send_p99_us: send.p99(),
        }
    }

    /// Compute rates since the previous snapshot and reset the window.
    pub fn snapshot(&self, now_us: u64) -> WindowSnapshot {
        let captured = self.frames_captured.load(Ordering::Relaxed);
        let encoded = self.frames_encoded.load(Ordering::Relaxed);
        let sent = self.frames_sent.load(Ordering::Relaxed);
        let keyframes = self.keyframes.load(Ordering::Relaxed);
        let dropped = self.frames_dropped.load(Ordering::Relaxed);
        let bytes = self.bytes_encoded.load(Ordering::Relaxed);
        let mut prev = lock(&self.prev);
        let dt = now_us.saturating_sub(prev.us).max(1);
        let dc = captured.saturating_sub(prev.captured);
        let de = encoded.saturating_sub(prev.encoded);
        let ds = sent.saturating_sub(prev.sent);
        let dk = keyframes.saturating_sub(prev.keyframes);
        let dd = dropped.saturating_sub(prev.dropped);
        let db = bytes.saturating_sub(prev.bytes);
        let secs = dt as f64 / 1_000_000.0;
        let snap = WindowSnapshot {
            fps_capture: dc as f64 / secs,
            fps_encode: de as f64 / secs,
            fps_send: ds as f64 / secs,
            bitrate_kbps: db as f64 * 8.0 / 1000.0 / secs,
            frames_captured: dc,
            frames_encoded: de,
            frames_sent: ds,
            keyframes: dk,
            frames_dropped: dd,
            bytes_encoded: db,
        };
        *prev = PrevWindow {
            us: now_us,
            captured,
            encoded,
            sent,
            keyframes,
            dropped,
            bytes,
        };
        snap
    }
}

/// Format one `--stats` line.
pub fn format_stats(
    state: &str,
    snap: &WindowSnapshot,
    lat: &LatencySummary,
    cpu_pct: f64,
    rss_mb: f64,
    loss_permille: u32,
) -> String {
    format!(
        "state={} fps_capture={:.1} fps_encode={:.1} fps_send={:.1} bitrate_kbps={:.0} loss={:.1}% enc_avg_us={} enc_p99_us={} send_avg_us={} send_p99_us={} cpu={:.1}% rss_mb={:.1} frames_dropped={}",
        state,
        snap.fps_capture,
        snap.fps_encode,
        snap.fps_send,
        snap.bitrate_kbps,
        loss_permille as f64 / 10.0,
        lat.enc_avg_us,
        lat.enc_p99_us,
        lat.send_avg_us,
        lat.send_p99_us,
        cpu_pct,
        rss_mb,
        snap.frames_dropped
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_ring_avg_p99_max() {
        let mut r = LatencyRing::new();
        assert_eq!(r.avg(), 0);
        assert_eq!(r.p99(), 0);
        assert!(r.is_empty());
        for i in 1..=100u32 {
            r.push(i * 10);
        }
        assert_eq!(r.len(), 100);
        assert_eq!(r.avg(), 505);
        assert_eq!(r.p99(), 990);
        assert_eq!(r.max(), 1000);
    }

    #[test]
    fn latency_ring_wraps_and_keeps_recent() {
        let mut r = LatencyRing::new();
        for i in 0..LATENCY_RING as u32 {
            r.push(i);
        }
        for i in 0..50u32 {
            r.push(1000 + i);
        }
        assert_eq!(r.len(), LATENCY_RING);
        assert_eq!(r.max(), 1049);
        // 50 samples of ~1024 remain out of 256; p99 is near the max.
        assert!(r.p99() >= 1040);
    }

    #[test]
    fn snapshot_rates_and_reset() {
        let s = Stats::new();
        for _ in 0..30 {
            s.record_captured();
            s.record_encoded(1000, 500);
            s.record_sent(20);
        }
        let snap = s.snapshot(1_000_000); // 1 s window
        assert!((snap.fps_capture - 30.0).abs() < 1e-9);
        assert!((snap.fps_encode - 30.0).abs() < 1e-9);
        assert!((snap.fps_send - 30.0).abs() < 1e-9);
        assert!((snap.bitrate_kbps - 240.0).abs() < 1e-9); // 30000 bytes * 8 / 1000
        assert_eq!(snap.frames_captured, 30);
        // Second snapshot with no new frames is zero.
        let snap2 = s.snapshot(2_000_000);
        assert_eq!(snap2.fps_capture, 0.0);
        assert_eq!(snap2.bitrate_kbps, 0.0);
    }

    #[test]
    fn snapshot_half_second_window() {
        let s = Stats::new();
        for _ in 0..10 {
            s.record_captured();
            s.record_encoded(500, 100);
            s.record_sent(10);
        }
        let snap = s.snapshot(500_000);
        assert!((snap.fps_capture - 20.0).abs() < 1e-9);
        assert!((snap.bitrate_kbps - 80.0).abs() < 1e-9);
    }

    #[test]
    fn counters_and_latency() {
        let s = Stats::new();
        s.record_captured();
        s.record_encoded(123, 100);
        s.record_keyframe();
        s.record_sent(10);
        s.record_sent(30);
        s.record_dropped(2);
        s.record_timeout();
        s.record_keepalive();
        s.record_bitrate_cmd();
        s.record_fps_cmd();
        s.record_keyframe_req();
        let (c, e, sent, drop, to, ka) = s.raw();
        assert_eq!((c, e, sent, drop, to, ka), (1, 1, 2, 2, 1, 1));
        assert_eq!(s.command_counts(), (1, 1, 1));
        let lat = s.latency();
        assert_eq!(lat.enc_avg_us, 100);
        assert_eq!(lat.send_avg_us, 20);
        assert_eq!(lat.send_p99_us, 30);
    }

    #[test]
    fn stats_line_format() {
        let snap = WindowSnapshot {
            fps_capture: 59.9,
            fps_encode: 59.9,
            fps_send: 59.9,
            bitrate_kbps: 8120.0,
            frames_captured: 120,
            frames_encoded: 120,
            frames_sent: 120,
            keyframes: 1,
            frames_dropped: 0,
            bytes_encoded: 1_218_000,
        };
        let lat = LatencySummary {
            enc_avg_us: 1830,
            enc_p99_us: 3900,
            send_avg_us: 40,
            send_p99_us: 90,
        };
        let line = format_stats("streaming", &snap, &lat, 1.2, 24.3, 5);
        assert!(line.starts_with("state=streaming fps_capture=59.9 fps_encode=59.9 fps_send=59.9"));
        assert!(line.contains("bitrate_kbps=8120"));
        assert!(line.contains("loss=0.5%"));
        assert!(line.contains("enc_avg_us=1830 enc_p99_us=3900"));
        assert!(line.contains("cpu=1.2% rss_mb=24.3 frames_dropped=0"));
    }
}
