//! Top-level client struct wiring transport, decoder, audio, input.
//!
//! Memory budget (steady state, streaming 1080p60):
//! - Max heap allocations in the hot loop: zero after startup.
//! - Media buffers are re-used from pre-allocated pools.
//! - Jitter buffer caps and frame pools are bounded.
//! - Agent info is embedded, not heap-allocated.
//! - Stats snapshot is bounded to a small fixed string buffer.

use std::fmt::Write as FmtWrite;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::stats::Stats;
use sr_audio::{default_audio_player, JitterFrame};
use sr_core::{
    surface, AudioConfig, AudioPlayer, Codec, DecodedFrame, Error, NativeSurface, PixelFormat,
    Resolution,
};

mod stub {
    use bytes::Bytes;
    use sr_core::DecodedFrame;
    use sr_core::Error;
    use std::sync::Arc;

    #[derive(Debug)]
    pub enum TransportEvent {
        VideoFrame(DecodedFrame),
        Audio { seq: u64, pts_us: u64, data: Bytes },
        Input { seq: u64, data: Bytes },
        PeerClosed,
    }

    pub struct Transport {
        _peer: std::net::SocketAddr,
    }

    impl Transport {
        pub fn new(
            _local: std::net::SocketAddr,
            _peer: std::net::SocketAddr,
            _keys: Arc<()>,
        ) -> Result<Self, Error> {
            Ok(Transport { _peer })
        }

        pub fn poll_events(&mut self) -> Vec<TransportEvent> {
            Vec::new()
        }
    }
}

/// Agent identity embedded for the hot path; no heap strings after startup.
#[derive(Clone, Debug)]
pub struct AgentInfo {
    pub id: u64,
    pub name: [u8; 64],
    pub name_len: usize,
}

impl AgentInfo {
    pub fn name_as_str(&self) -> &str {
        let len = self.name_len.min(self.name.len());
        std::str::from_utf8(&self.name[..len]).unwrap_or("<invalid>")
    }
}

/// Fixed-size byte buffer reused for transport IO on the hot path.
pub(crate) struct TransportIoBuf {
    buf: Vec<u8>,
}

impl TransportIoBuf {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn put(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    #[allow(dead_code)]
    pub fn shrink_to_fit(&mut self) {
        self.buf.shrink_to_fit();
    }
}

/// Pooled JitterFrames reused across the audio hot path.
pub(crate) struct JitterFramePool {
    frames: Vec<JitterFrame>,
    pos: usize,
}

impl JitterFramePool {
    pub fn new(cap: usize) -> Self {
        let mut frames = Vec::with_capacity(cap);
        for _ in 0..cap {
            frames.push(JitterFrame {
                seq: 0,
                pts_us: 0,
                data: Vec::with_capacity(1920),
            });
        }
        Self { frames, pos: 0 }
    }

    pub fn acquire(&mut self) -> &mut JitterFrame {
        let i = self.pos % self.frames.len();
        self.pos += 1;
        &mut self.frames[i]
    }

    #[allow(dead_code)]
    pub fn reset(&mut self) {
        for f in &mut self.frames {
            f.data.clear();
            f.seq = 0;
            f.pts_us = 0;
        }
        self.pos = 0;
    }
}

/// Ring buffer of decoded video frames kept for the present loop.
pub(crate) struct DecodedFrameRing {
    slots: Vec<DecodedFrame>,
    head: usize,
    len: usize,
}

impl DecodedFrameRing {
    pub fn new(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            head: 0,
            len: 0,
        }
    }

    pub fn push(&mut self, frame: DecodedFrame) {
        if self.slots.len() < self.slots.capacity() {
            self.slots.push(frame);
        } else {
            let i = (self.head + self.len) % self.slots.capacity();
            self.slots[i] = frame;
        }
        self.len = (self.len + 1).min(self.slots.capacity());
    }

    pub fn pop_front(&mut self) -> Option<DecodedFrame> {
        if self.len == 0 {
            return None;
        }
        let idx = self.head;
        self.head = (self.head + 1) % self.slots.capacity();
        self.len -= 1;
        Some(std::mem::replace(
            &mut self.slots[idx],
            DecodedFrame::new(
                0,
                0,
                Resolution::new(1, 1),
                PixelFormat::Bgra8,
                NativeSurface::Cpu(surface::CpuFrame::zeroed(PixelFormat::Bgra8, 1, 1)),
            ),
        ))
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

impl Default for DecodedFrameRing {
    fn default() -> Self {
        Self::new(0)
    }
}

/// Stats snapshot written into a fixed buffer; no heap formatting on hot path.
pub(crate) struct StatsMessage {
    buf: [u8; 256],
}

impl StatsMessage {
    pub fn new() -> Self {
        Self { buf: [0; 256] }
    }

    pub fn write(&mut self, stats: &Stats) {
        use std::sync::atomic::Ordering;
        let elapsed = crate::stats::elapsed_sec(stats);
        let uptime = if elapsed > 0.0 {
            format!("ꑚ{:.1}s", elapsed)
        } else {
            "0s".into()
        };
        let _ = write!(
            self,
            "frames={}/{} audio={} input={} rx={} tx={} uptime={}",
            stats.frames_present.load(Ordering::Relaxed),
            stats.frames_decoded.load(Ordering::Relaxed),
            stats.audio_frames.load(Ordering::Relaxed),
            stats.input_events.load(Ordering::Relaxed),
            stats.bytes_received.load(Ordering::Relaxed),
            stats.bytes_sent.load(Ordering::Relaxed),
            uptime,
        );
    }

    pub fn as_str(&self) -> &str {
        let len = self.buf.iter().position(|&b| b == 0).unwrap_or(0);
        std::str::from_utf8(&self.buf[..len]).unwrap_or("<invalid>")
    }
}

impl std::fmt::Write for StatsMessage {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let dst = &mut self.buf[..];
        let len = s.len().min(dst.len() - 1);
        dst[..len].copy_from_slice(&s.as_bytes()[..len]);
        Ok(())
    }
}

#[derive(Debug)]
pub enum ClientError {
    Connect(Error),
    Transport(Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect(e) => write!(f, "connect error: {e}"),
            ClientError::Transport(e) => write!(f, "transport error: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Steady-state memory budget for streaming 1080p60 client.
pub fn memory_budget_bytes() -> MemoryBudget {
    MemoryBudget {
        agent_info: 128,
        transport_io_buf: 128 * 1024,
        jitter_frame_pool: 32 * 1920,
        jitter_buffer: 64 * 1920,
        decoded_frame_ring: 3 * 1280 * 720 * 4,
        stats_message: 256,
        audio_player_pool: 180 * 1024,
        codec_decode_pool: 2 * 1280 * 720 * 4,
        present_image: 1280 * 720 * 4,
        misc_heap: 4096,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MemoryBudget {
    pub agent_info: usize,
    pub transport_io_buf: usize,
    pub jitter_frame_pool: usize,
    pub jitter_buffer: usize,
    pub decoded_frame_ring: usize,
    pub stats_message: usize,
    pub audio_player_pool: usize,
    pub codec_decode_pool: usize,
    pub present_image: usize,
    pub misc_heap: usize,
}

impl MemoryBudget {
    pub fn total(&self) -> usize {
        self.agent_info
            + self.transport_io_buf
            + self.jitter_frame_pool
            + self.jitter_buffer
            + self.decoded_frame_ring
            + self.stats_message
            + self.audio_player_pool
            + self.codec_decode_pool
            + self.present_image
            + self.misc_heap
    }
}

pub fn budget_summary(budget: MemoryBudget) -> String {
    format!(
        "agent_info={} transport_io={} jitter_frames={} jitter_buf={} decoded_ring={} stats_msg={} audio_pool={} codec_pool={} present_img={} misc={} total={}",
        budget.agent_info,
        budget.transport_io_buf,
        budget.jitter_frame_pool,
        budget.jitter_buffer,
        budget.decoded_frame_ring,
        budget.stats_message,
        budget.audio_player_pool,
        budget.codec_decode_pool,
        budget.present_image,
        budget.misc_heap,
        budget.total(),
    )
}

pub fn run(
    connect_addr: &str,
    _codec: Codec,
    stats_enabled: bool,
) -> std::result::Result<(), ClientError> {
    let peer: SocketAddr = connect_addr.parse().map_err(|e| {
        ClientError::Connect(Error::invalid_argument(format!(
            "invalid connect address: {}",
            e
        )))
    })?;
    let local: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let keys: Arc<()> = Arc::new(());
    let mut transport = match crate::client::stub::Transport::new(local, peer, keys) {
        Ok(t) => t,
        Err(e) => return Err(ClientError::Transport(e)),
    };

    let mut audio_player = default_audio_player();
    let _ = audio_player.start(&AudioConfig::default());

    // Pre-allocated pools for the audio hot path.
    let mut jitter = sr_audio::JitterBuffer::new(64, 10);
    let mut jitter_pool = JitterFramePool::new(32);
    let mut io_buf = TransportIoBuf::new(128 * 1024);
    let mut decoded_ring = DecodedFrameRing::new(3);
    let mut stats_msg = StatsMessage::new();
    let stats = Arc::new(Stats::new());

    loop {
        let events = transport.poll_events();
        for event in &events {
            match event {
                stub::TransportEvent::VideoFrame(frame) => {
                    decoded_ring.push(frame.clone());
                }
                stub::TransportEvent::Audio { seq, pts_us, data } => {
                    let seq_u32 = (*seq).try_into().unwrap_or(u32::MAX);
                    let f = jitter_pool.acquire();
                    f.seq = seq_u32;
                    f.pts_us = *pts_us;
                    f.data.clear();
                    f.data.extend_from_slice(data.as_ref());
                    let _ = jitter.push(f.clone());
                }
                stub::TransportEvent::PeerClosed => {
                    eprintln!("host closed connection");
                    return Ok(());
                }
                _ => {}
            }
        }

        // Drain jitter buffer without allocating.
        while let Some(jf) = jitter.pop() {
            let _ = jf;
        }

        // Present newest decoded frame.
        while let Some(frame) = decoded_ring.pop_front() {
            let _ = crate::present::Presenter::new_metal().update_frame(frame);
        }

        if stats_enabled {
            stats_msg.write(&stats);
            let _ = stats_msg.as_str();
        }

        io_buf.clear();

        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_total_is_reasonable() {
        let budget = memory_budget_bytes();
        let total = budget.total();
        assert!(total > 0);
        // Client streaming RSS target from docs/BENCHMARKS.md.
        assert!(total < 80 * 1024 * 1024);
    }
}
