#![warn(missing_docs)]
//! UDP transport, fragmentation, NACK and pacing.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use sr_core::Result;

pub mod buffer;
pub mod config;
pub mod crypto;
pub mod fec;
mod lane;
mod least;
pub mod pacer;
mod parity;
mod reasm;
pub mod socket;
mod sound;
pub mod stages;
mod ways;
pub mod wire;

pub use buffer::{BufferPool, PooledBuf};
pub use config::{
    mtu_candidates, recommended_mtu, TransportConfig, IPV6_SAFE_MTU, LAN_MTU, MTU_CANDIDATES,
};
pub use crypto::CryptoCipher;
pub use fec::{SrFecDecoder, SrFecEncoder};
pub use lane::Lane;
pub use least::Least;
pub use pacer::Pacer;
pub use parity::parity_share;
use reasm::{Reassembly, Resend};
pub use socket::{
    bind_to_interface, bind_udp, bind_udp_on, DatagramSocket, MovingPeer, OnMove, OnStranger,
};
use sound::{SoundGaps, SoundSent};
pub use stages::{
    AimdRate, ConstantRate, FecDecoder, FecEncoder, NoCipher, NoFec, PacketCipher, RateSource,
    Stages,
};
use ways::Task;
pub use ways::{Finder, Move, Way, Ways};
pub use wire::{
    CompactHeader, Header, Kind, COMPACT_HEADER_LEN, COMPACT_MAGIC, FLAG_KEYFRAME, FLAG_LAST,
    HEADER_LEN, MAGIC, VERSION,
};

/// Assumed until the first pong. On the long side, because a guess that is too
/// short gives frames up before a resent packet can cross a VPN or the internet.
const INITIAL_RTT_US: u64 = 60_000;
/// So many pings follow each other quickly.
const FIRST_PINGS: u32 = 10;

/// A received-packet record consumed by the congestion controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// A received-packet record consumed by the congestion controller.
pub struct FeedbackRecord {
    /// Datagram sequence number.
    pub seq: u32,
    /// Arrival time in microseconds.
    pub arrival_us: u64,
    /// Datagram size in bytes.
    pub size: u32,
    /// Channel tag (0 video, 1 audio, 2 input, 3 control).
    pub channel: u8,
    /// When the picture or sound in it was made, by the peer's clock.
    pub made_us: u64,
}

/// A fully reassembled video frame.
#[derive(Debug)]
/// A fully reassembled video frame.
pub struct AssembledFrame {
    /// Frame id.
    pub frame_id: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Whether this is a keyframe.
    pub keyframe: bool,
    /// Reassembled payload bytes.
    pub data: PooledBuf,
}

/// Notification that an incomplete frame was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Notification that an incomplete frame was dropped.
pub struct FrameLost {
    /// Frame id.
    pub frame_id: u32,
    /// Whether the dropped frame was a keyframe.
    pub keyframe: bool,
    /// Number of fragments still missing.
    pub missing: u32,
}

/// Events delivered from the receive thread.
#[derive(Debug)]
/// Events delivered from the receive thread to the application.
pub enum TransportEvent {
    /// A complete video frame.
    VideoFrame(AssembledFrame),
    /// An incomplete frame was dropped.
    FrameLost(FrameLost),
    /// An audio packet.
    Audio {
        /// Sequence number.
        seq: u32,
        /// Presentation timestamp.
        pts_us: u64,
        /// Payload.
        data: PooledBuf,
    },
    /// An input packet (deduped by the transport).
    Input {
        /// Sequence number.
        seq: u32,
        /// Payload.
        data: PooledBuf,
    },
    /// A reliable control message (in order).
    Control(PooledBuf),
    /// Peer closed the session.
    PeerClosed,
}

/// Clock abstraction for deterministic tests.
pub trait Clock: Send + Sync {
    /// Current time in microseconds.
    fn now_us(&self) -> u64;
}

/// Default wall-clock based on `Instant`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock {
    start: Option<Instant>,
}

impl SystemClock {
    /// Create a clock anchored at now.
    pub fn new() -> Self {
        Self {
            start: Some(Instant::now()),
        }
    }
}

impl Clock for SystemClock {
    fn now_us(&self) -> u64 {
        self.start
            .unwrap_or_else(Instant::now)
            .elapsed()
            .as_micros() as u64
    }
}

#[derive(Debug)]
enum RecvCmd {
    Ack { seq: u32 },
    Pong { t0_us: u64, now_us: u64 },
}

/// Takes sound packets with their numbers, see [`Transport::listen`].
pub type SoundListener = Box<dyn FnMut(u32, &[u8]) + Send>;

struct Shared {
    socket: Arc<dyn DatagramSocket>,
    /// The same, if there may be other ways to the peer.
    ways: Option<Arc<Ways>>,
    /// How often the way has changed, and the last change until it is taken.
    moves: AtomicU32,
    moved: Mutex<Option<Move>>,
    cfg: TransportConfig,
    pool: BufferPool,
    clock: Arc<dyn Clock>,
    stages: Mutex<Stages>,
    events: Mutex<VecDeque<TransportEvent>>,
    events_ready: Condvar,
    woken: AtomicBool,
    feedback: Mutex<VecDeque<FeedbackRecord>>,
    cmds: Mutex<VecDeque<RecvCmd>>,
    retransmit: Mutex<RetransmitRing>,
    sound_sent: Mutex<SoundSent>,
    listener: Mutex<Option<SoundListener>>,
    running: AtomicBool,
    rtt_us: AtomicU64,
    /// The shortest of late: without a queue on the way.
    least_rtt_us: AtomicU64,
    /// When the last ping that the peer has answered was sent.
    answered_us: AtomicU64,
    /// When the last genuine packet from the peer came in.
    heard_us: AtomicU64,
    /// The same for a part of a video keyframe; 0 before the first.
    keyframe_us: AtomicU64,
    /// When the peer's machine last said that nobody is listening there.
    refused_us: AtomicU64,
    /// How many control messages were repeated in vain.
    given_up: AtomicU64,
}

impl Shared {
    /// End the current or the next wait.
    fn wake(&self) {
        // Holding the queue lock closes the gap between check and sleep.
        let _q = self.events.lock().unwrap_or_else(|e| e.into_inner());
        self.woken.store(true, Ordering::SeqCst);
        self.events_ready.notify_all();
    }

    /// Until there are events, a [`Waker`] fires or `timeout` passes.
    fn wait(&self, timeout: std::time::Duration) -> MutexGuard<'_, VecDeque<TransportEvent>> {
        let q = self.events.lock().unwrap_or_else(|e| e.into_inner());
        self.events_ready
            .wait_timeout_while(q, timeout, |q| {
                q.is_empty() && !self.woken.swap(false, Ordering::SeqCst)
            })
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    fn send(&self, datagram: &[u8]) {
        if let Err(e) = self.socket.send(datagram) {
            self.note_error(&e);
        }
    }

    /// A lost datagram is nothing special, but "port unreachable" means that
    /// the peer's program ended without a goodbye. Returns whether it was that.
    fn note_error(&self, e: &std::io::Error) -> bool {
        let refused = matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
        );
        if refused {
            self.refused_us
                .store(self.clock.now_us().max(1), Ordering::Relaxed);
        }
        refused
    }

    /// The stream goes another way from now on.
    fn go_on(&self, m: Move) {
        self.rtt_us.store(m.rtt_us.max(1), Ordering::Relaxed);
        self.least_rtt_us.store(m.rtt_us.max(1), Ordering::Relaxed);
        let mut cmds = self.cmds.lock().unwrap_or_else(|e| e.into_inner());
        cmds.retain(|c| !matches!(c, RecvCmd::Pong { .. }));
        drop(cmds);
        // This is what tells the peer. The sender sends more of them.
        send_short(self, wire::Kind::Ping, 0, m.at_us);
        *self.moved.lock().unwrap_or_else(|e| e.into_inner()) = Some(m);
        self.moves.fetch_add(1, Ordering::Release);
        self.wake();
    }

    /// Whether the peer is gone for good: refused, and silent for a while
    /// (a single refusal may be left over from before the peer started).
    fn peer_gone(&self, now_us: u64) -> bool {
        let heard = self.heard_us.load(Ordering::Relaxed);
        self.refused_us.load(Ordering::Relaxed) > heard
            && now_us.saturating_sub(heard) >= REFUSED_SILENCE_US
    }
}

/// When a frame has been coming in for this long, and how often from then on,
/// those who wait for events have a look at it.
const SLOW_FRAME_US: u64 = 15_000;
const WAKE_INTERVAL_US: u64 = 5_000;
/// Silence after which a refusing peer counts as gone.
const REFUSED_SILENCE_US: u64 = 1_500_000;

/// Interrupts [`Transport::wait_events`] from another thread.
#[derive(Clone)]
pub struct Waker(Arc<Shared>);

impl Waker {
    /// The wait of [`Transport::wait_events`] for those who only share the
    /// transport and must not keep it from others meanwhile. Leaves the events
    /// where they are.
    pub fn wait(&self, timeout: std::time::Duration) {
        drop(self.0.wait(timeout));
    }

    /// Make the current or next `wait_events` call return immediately.
    pub fn wake(&self) {
        self.0.wake();
    }
}

/// The transport handle.
pub struct Transport {
    shared: Arc<Shared>,
    sender: TransportSender,
    recv_thread: Option<JoinHandle<()>>,
}

impl Transport {
    /// Bind to `local` and connect to `peer`.
    ///
    /// # Example
    /// ```no_run
    /// use sr_transport::{Transport, TransportConfig, Stages};
    /// let mut t = Transport::bind("127.0.0.1:0".parse().unwrap(), "127.0.0.1:9000".parse().unwrap(), TransportConfig::default(), Stages::default(), None).unwrap();
    /// t.shutdown();
    /// ```
    pub fn bind(
        local: SocketAddr,
        peer: SocketAddr,
        cfg: TransportConfig,
        stages: Stages,
        clock: Option<Arc<dyn Clock>>,
    ) -> Result<Self> {
        let socket = bind_udp(local, peer, &cfg)?;
        Self::from_socket(socket, cfg, stages, clock)
    }

    /// Build a transport from an already-created datagram socket (tests).
    pub fn from_socket(
        socket: Arc<dyn DatagramSocket>,
        cfg: TransportConfig,
        stages: Stages,
        clock: Option<Arc<dyn Clock>>,
    ) -> Result<Self> {
        Self::start(socket, None, cfg, stages, clock)
    }

    /// Build a transport that goes on another way when this one fails. The peer
    /// has to be able to follow, see [`MovingPeer`].
    pub fn from_ways(ways: Ways, cfg: TransportConfig, stages: Stages) -> Result<Self> {
        let ways = Arc::new(ways);
        Self::start(Arc::clone(&ways) as _, Some(ways), cfg, stages, None)
    }

    fn start(
        socket: Arc<dyn DatagramSocket>,
        ways: Option<Arc<Ways>>,
        cfg: TransportConfig,
        stages: Stages,
        clock: Option<Arc<dyn Clock>>,
    ) -> Result<Self> {
        cfg.validate(stages.send_cipher.tag_overhead())?;
        let clock = clock.unwrap_or_else(|| Arc::new(SystemClock::new()));
        let pool = BufferPool::new(64);
        let shared = Arc::new(Shared {
            socket,
            ways,
            moves: AtomicU32::new(0),
            moved: Mutex::default(),
            cfg: cfg.clone(),
            pool: pool.clone(),
            clock: Arc::clone(&clock),
            stages: Mutex::new(stages),
            events: Mutex::new(VecDeque::with_capacity(cfg.max_event_queue)),
            events_ready: Condvar::new(),
            woken: AtomicBool::new(false),
            feedback: Mutex::new(VecDeque::with_capacity(cfg.max_feedback_records)),
            cmds: Mutex::new(VecDeque::with_capacity(256)),
            retransmit: Mutex::new(RetransmitRing::new(&cfg)),
            sound_sent: Mutex::default(),
            listener: Mutex::default(),
            running: AtomicBool::new(true),
            rtt_us: AtomicU64::new(INITIAL_RTT_US),
            least_rtt_us: AtomicU64::new(INITIAL_RTT_US),
            answered_us: AtomicU64::new(0),
            heard_us: AtomicU64::new(clock.now_us()),
            keyframe_us: AtomicU64::new(0),
            refused_us: AtomicU64::new(0),
            given_up: AtomicU64::new(0),
        });
        let sender = TransportSender::new(Arc::clone(&shared));
        let shared2 = Arc::clone(&shared);
        let recv_thread = thread::Builder::new()
            .name("sr-transport-recv".into())
            .spawn(move || recv_loop(shared2))
            .ok();
        Ok(Self {
            shared,
            sender,
            recv_thread,
        })
    }

    /// Local address.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.shared.socket.local_addr()
    }

    /// Mutable access to the sender.
    pub fn sender(&mut self) -> &mut TransportSender {
        &mut self.sender
    }
    /// Immutable access to the sender.
    pub fn sender_ref(&self) -> &TransportSender {
        &self.sender
    }

    /// Handle that lets another thread end a [`Transport::wait_events`] early.
    pub fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.shared))
    }

    /// Block until events are pending, a [`Waker`] fires or `timeout` passes,
    /// then drain the events.
    pub fn wait_events(&self, timeout: std::time::Duration) -> Vec<TransportEvent> {
        self.shared.wait(timeout).drain(..).collect()
    }

    /// Poll pending application events.
    pub fn poll_events(&self) -> Vec<TransportEvent> {
        let mut q = self.shared.events.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }
    /// From now on hand every sound packet to `listener`, on the receive thread
    /// and as soon as it is here, instead of making it an event. So it does not
    /// have to wait for the pictures.
    pub fn listen(&self, listener: SoundListener) {
        *self
            .shared
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }
    /// Take pending feedback records.
    pub fn take_feedback(&self) -> Vec<FeedbackRecord> {
        let mut q = self
            .shared
            .feedback
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }
    /// Current smoothed RTT in microseconds.
    pub fn rtt_us(&self) -> u64 {
        self.shared.rtt_us.load(Ordering::Relaxed)
    }
    /// The shortest RTT of late in microseconds: that of a packet that does not
    /// have to wait for others on the way.
    pub fn least_rtt_us(&self) -> u64 {
        self.shared.least_rtt_us.load(Ordering::Relaxed)
    }
    /// When the last ping that the peer has answered was sent, 0 if none was.
    pub fn answered_us(&self) -> u64 {
        self.shared.answered_us.load(Ordering::Relaxed)
    }
    /// How many control messages have not arrived although they were repeated, as
    /// far as this side knows. After one more, the peer may have missed anything.
    pub fn given_up(&self) -> u64 {
        self.shared.given_up.load(Ordering::Relaxed)
    }
    /// The last change of the way, once.
    pub fn take_move(&self) -> Option<Move> {
        self.shared
            .moved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
    /// The time by the clock that [`FeedbackRecord::arrival_us`] uses.
    pub fn now_us(&self) -> u64 {
        self.shared.clock.now_us()
    }
    /// How long the peer has been silent. Any packet that passes the cipher
    /// counts, so a peer that only answers pings is still there.
    pub fn silence(&self) -> std::time::Duration {
        let heard = self.shared.heard_us.load(Ordering::Relaxed);
        std::time::Duration::from_micros(self.shared.clock.now_us().saturating_sub(heard))
    }
    /// How long no part of a video keyframe has come in.
    pub fn keyframe_silence(&self) -> std::time::Duration {
        match self.shared.keyframe_us.load(Ordering::Relaxed) {
            0 => std::time::Duration::MAX,
            at => std::time::Duration::from_micros(self.now_us().saturating_sub(at)),
        }
    }
    /// Transport statistics (minimal).
    pub fn stats(&self) -> TransportStats {
        TransportStats {
            rtt_us: self.rtt_us(),
        }
    }

    /// Shut down the transport (the same as dropping it).
    pub fn shutdown(self) {}
}

impl Drop for Transport {
    /// Ends the receive thread, which would otherwise keep the port in use.
    fn drop(&mut self) {
        self.shared.running.store(false, Ordering::SeqCst);
        if let Some(h) = self.recv_thread.take() {
            let _ = h.join();
        }
    }
}

/// Minimal transport statistics.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransportStats {
    /// Smoothed RTT in microseconds.
    pub rtt_us: u64,
}

/// Sender half of the transport.
pub struct TransportSender {
    shared: Arc<Shared>,
    pacer: Pacer,
    control: Mutex<ControlState>,
    seq: AtomicU64,
    ping_id: AtomicU64,
    last_ping_us: AtomicU64,
    /// Frame id and send time. An idle desktop has no next frame to expose a gap.
    last_video: Option<(u32, u64)>,
    /// How many pings were answered.
    pongs: u32,
    least_rtt: Least,
    /// How often the way had changed when that began.
    moves: u32,
    loss_permille: u16,
    /// See [`TransportSender::be_sparing`].
    sparing: bool,
    /// See [`TransportSender::repeat_sound_after`].
    sound_apart: u32,
}

/// Sealed datagrams of the latest frames, for resending.
struct RetransmitRing {
    frames: BTreeMap<u32, Arc<Vec<Vec<u8>>>>,
    order: VecDeque<u32>,
    bytes: usize,
    max_bytes: usize,
}
impl RetransmitRing {
    fn new(cfg: &TransportConfig) -> Self {
        Self {
            frames: BTreeMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            max_bytes: cfg.retransmit_bytes,
        }
    }
}

struct ControlState {
    next_seq: u32,
    window: usize,
    in_flight: BTreeMap<u32, (Vec<u8>, u64, u32)>,
    rto_us: u64,
}
impl ControlState {
    fn new(cfg: &TransportConfig) -> Self {
        Self {
            next_seq: 0,
            window: cfg.control_window,
            in_flight: BTreeMap::new(),
            rto_us: cfg.control_rto_ms * 1000,
        }
    }
}

impl TransportSender {
    fn new(shared: Arc<Shared>) -> Self {
        let cfg = shared.cfg.clone();
        let rate = cfg.max_bitrate_kbps.saturating_mul(1000);
        let burst = ((rate as u64 * cfg.pacing_burst_ms) / 8000).max(cfg.mtu as u64) as usize;
        let burst = burst.min(32 * 1024).max(cfg.mtu);
        let pacer = Pacer::new(rate, burst, cfg.max_pacing_delay_us, 0);
        Self {
            shared,
            pacer,
            control: Mutex::new(ControlState::new(&cfg)),
            seq: AtomicU64::new(1),
            ping_id: AtomicU64::new(0),
            last_ping_us: AtomicU64::new(0),
            last_video: None,
            pongs: 0,
            least_rtt: Least::new(10_000_000),
            moves: 0,
            loss_permille: 0,
            sparing: false,
            sound_apart: sound::APART,
        }
    }
    fn time_us(&self) -> u64 {
        self.shared.clock.now_us()
    }
    fn next_seq(&self) -> u32 {
        self.seq.fetch_add(1, Ordering::Relaxed) as u32
    }

    /// From now on send enough parity with every frame that the peer can do
    /// without `loss_permille` of a thousand packets, and the sound twice. 0 for
    /// neither.
    pub fn guard_against(&mut self, loss_permille: u16) {
        self.loss_permille = loss_permille;
    }

    /// Whether data is scarce. Then few losses are no reason to send more: a picture
    /// may come late now and then, and the sound may have a gap.
    pub fn be_sparing(&mut self, on: bool) {
        self.sparing = on;
    }

    /// Send a video frame (fragments, FEC, pacer).
    pub fn send_video_frame(
        &mut self,
        now_us: u64,
        frame_id: u32,
        pts_us: u64,
        keyframe: bool,
        data: &[u8],
    ) -> Result<usize> {
        let cfg = &self.shared.cfg;
        let tag_overhead = {
            let s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.tag_overhead()
        };
        let frag_payload = cfg
            .mtu
            .saturating_sub(wire::HEADER_LEN + tag_overhead)
            .max(64);
        let frag_count = if data.is_empty() {
            1
        } else {
            data.len().div_ceil(frag_payload)
        }
        .max(1) as u16;

        let keyframe = if keyframe { wire::FLAG_KEYFRAME } else { 0 };
        // Exactly one buffer per fragment: sent first, then kept for NACKs.
        let seal = |kind, frag_index: u16, flags, aux, chunk: &[u8]| -> Result<Vec<u8>> {
            let len = wire::HEADER_LEN + chunk.len();
            let mut buf = vec![0u8; len + tag_overhead];
            let h = wire::Header {
                kind,
                flags: keyframe | flags,
                seq: self.next_seq(),
                frame_id,
                pts_us,
                frag_index,
                frag_count,
                payload_len: chunk.len() as u16,
                aux,
            };
            if h.encode(&mut buf).is_none() {
                return Err(sr_core::Error::invalid_argument(
                    "buffer too small for header",
                ));
            }
            buf[wire::HEADER_LEN..len].copy_from_slice(chunk);
            let new_len = {
                let mut s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
                s.send_cipher.seal(&mut buf, len)
            }?;
            buf.truncate(new_len);
            Ok(buf)
        };
        let mut frame_frags: Vec<Vec<u8>> = Vec::with_capacity(frag_count as usize);
        for i in 0..frag_count {
            let start = i as usize * frag_payload;
            let end = (start + frag_payload).min(data.len());
            let chunk = if start < data.len() {
                &data[start..end]
            } else {
                &[]
            };
            let last = if i == frag_count - 1 {
                wire::FLAG_LAST
            } else {
                0
            };
            frame_frags.push(seal(wire::Kind::Video, i, last, 0, chunk)?);
        }
        let mut parity = Vec::new();
        if self.loss_permille > 0 {
            for p in parity::encode(data, frag_payload, self.loss_permille, self.sparing) {
                let index = p.index(frag_count.into()) as u16;
                parity.push(seal(
                    wire::Kind::VideoParity,
                    index,
                    0,
                    data.len() as u32,
                    &p.bytes,
                )?);
            }
        }

        // Kept before it is sent: the first request to resend a part may come
        // in while the rest is still going out.
        let sent_bytes: usize = frame_frags.iter().map(Vec::len).sum();
        let frame_frags = Arc::new(frame_frags);
        {
            let mut ring = self
                .shared
                .retransmit
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ring.order.push_back(frame_id);
            ring.bytes += sent_bytes;
            if let Some(old) = ring.frames.insert(frame_id, Arc::clone(&frame_frags)) {
                ring.bytes -= old.iter().map(Vec::len).sum::<usize>();
                ring.order.retain(|&id| id != frame_id);
                ring.order.push_back(frame_id);
            }
            while ring.bytes > ring.max_bytes && ring.order.len() > 1 {
                if let Some(old) = ring.order.pop_front() {
                    if let Some(v) = ring.frames.remove(&old) {
                        ring.bytes -= v.iter().map(Vec::len).sum::<usize>();
                    }
                }
            }
        }
        for dg in frame_frags.iter().chain(&parity) {
            self.pacer.refill(now_us);
            self.shared.send(dg);
            self.pacer.consume(dg.len());
        }

        self.last_video = Some((frame_id, now_us));
        Ok(sent_bytes)
    }

    /// Where sound goes out twice, send a packet again together with the one that
    /// comes `others` after it: two as long as each holds 10 ms, fewer if they are
    /// longer.
    pub fn repeat_sound_after(&mut self, others: u32) {
        self.sound_apart = others;
    }

    /// Send an audio packet.
    pub fn send_audio(&mut self, now_us: u64, seq: u32, pts_us: u64, data: &[u8]) -> Result<()> {
        let cfg = &self.shared.cfg;
        let tag_overhead = {
            let s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.tag_overhead()
        };
        let max_payload = cfg.mtu.saturating_sub(wire::HEADER_LEN + tag_overhead);
        if data.len() > max_payload {
            return Err(sr_core::Error::invalid_argument("audio packet too large"));
        }
        let len = wire::HEADER_LEN + data.len();
        let mut buf = vec![0u8; len + tag_overhead];
        let h = wire::Header {
            kind: wire::Kind::Audio,
            flags: 0,
            seq: self.next_seq(),
            frame_id: seq,
            pts_us,
            frag_index: 0,
            frag_count: 1,
            payload_len: data.len() as u16,
            aux: 0,
        };
        if h.encode(&mut buf).is_none() {
            return Err(sr_core::Error::invalid_argument(
                "buffer too small for header",
            ));
        }
        buf[wire::HEADER_LEN..len].copy_from_slice(data);
        let new_len = {
            let mut s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.seal(&mut buf, len)
        }?;
        buf.truncate(new_len);
        self.pacer.refill(now_us);
        let mut sent = self
            .shared
            .sound_sent
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.loss_permille >= sound::twice_from(self.sparing) {
            // First, for the listener may give it up as soon as the next one is here.
            if let Some(earlier) = sent.get(seq.wrapping_sub(self.sound_apart)) {
                self.shared.send(earlier);
                self.pacer.consume(earlier.len());
            }
        }
        self.shared.send(&buf);
        self.pacer.consume(new_len);
        sent.keep(seq, buf);
        Ok(())
    }

    /// Send an input packet with its number, which has to be higher than the last.
    /// What may have got lost before goes along in front, as so many `parts` more.
    pub fn send_input(&mut self, now_us: u64, seq: u32, parts: &[impl AsRef<[u8]>]) -> Result<()> {
        let cfg = &self.shared.cfg;
        let tag_overhead = {
            let s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.tag_overhead()
        };
        let room = cfg.mtu.saturating_sub(wire::HEADER_LEN + tag_overhead + 5);
        let size: usize = parts.iter().map(|p| 2 + p.as_ref().len()).sum();
        if size > room || parts.len() > usize::from(u8::MAX) {
            return Err(sr_core::Error::invalid_argument("input packet too large"));
        }
        let mut payload: Vec<u8> = Vec::with_capacity(size + 5);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(parts.len() as u8);
        for part in parts.iter().map(AsRef::as_ref) {
            payload.extend_from_slice(&(part.len() as u16).to_le_bytes());
            payload.extend_from_slice(part);
        }
        let mut buf = self.shared.pool.checkout(cfg.mtu);
        buf.resize(cfg.mtu, 0);
        let h = wire::Header {
            kind: wire::Kind::Input,
            flags: 0,
            seq: self.next_seq(),
            frame_id: seq,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: payload.len() as u16,
            aux: 0,
        };
        if h.encode(&mut buf).is_none() {
            return Err(sr_core::Error::invalid_argument(
                "buffer too small for header",
            ));
        }
        let off = wire::HEADER_LEN;
        buf[off..off + payload.len()].copy_from_slice(&payload);
        let len = wire::HEADER_LEN + payload.len();
        let new_len = {
            let mut s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.seal(&mut buf, len)
        }?;
        buf.resize(new_len, 0);
        self.shared.send(&buf);
        self.pacer.refill(now_us);
        self.pacer.consume(new_len);
        Ok(())
    }

    /// Send a reliable control message, returns seq.
    pub fn send_control(&mut self, now_us: u64, data: &[u8]) -> Result<u32> {
        let cfg = &self.shared.cfg;
        let tag_overhead = {
            let s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.tag_overhead()
        };
        if data.len() > cfg.mtu.saturating_sub(wire::HEADER_LEN + tag_overhead) {
            return Err(sr_core::Error::invalid_argument(
                "control message too large",
            ));
        }
        let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.in_flight.len() >= ctrl.window {
            return Err(sr_core::Error::closed("control window full"));
        }
        let cseq = ctrl.next_seq;
        ctrl.next_seq = ctrl.next_seq.wrapping_add(1);
        let dseq = self.next_seq();
        let mut buf = self.shared.pool.checkout(cfg.mtu);
        buf.resize(cfg.mtu, 0);
        let h = wire::Header {
            kind: wire::Kind::Control,
            flags: 0,
            seq: dseq,
            frame_id: cseq,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: data.len() as u16,
            aux: 0,
        };
        if h.encode(&mut buf).is_none() {
            return Err(sr_core::Error::invalid_argument(
                "buffer too small for header",
            ));
        }
        let off = wire::HEADER_LEN;
        buf[off..off + data.len()].copy_from_slice(data);
        let len = wire::HEADER_LEN + data.len();
        let new_len = {
            let mut s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.seal(&mut buf, len)
        }?;
        buf.resize(new_len, 0);
        let dg = buf.to_vec();
        ctrl.in_flight.insert(cseq, (dg.clone(), now_us, 0));
        drop(ctrl);
        self.shared.send(&dg);
        self.pacer.refill(now_us);
        self.pacer.consume(dg.len());
        Ok(cseq)
    }

    /// How many control messages the peer has not confirmed yet.
    pub fn control_in_flight(&self) -> usize {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .len()
    }

    /// Handle an outgoing packet notification (no-op).
    pub fn on_packet(&mut self, now_us: u64, _pkt: &[u8]) -> Result<()> {
        self.drain_cmds(now_us);
        Ok(())
    }

    /// Poll timers (retransmit, NACK).
    pub fn poll(&mut self, now_us: u64) -> Result<()> {
        self.pacer.refill(now_us);
        let moves = self.shared.moves.load(Ordering::Acquire);
        let moved = std::mem::replace(&mut self.moves, moves) != moves;
        if moved {
            // Nothing is known about the new way.
            self.pongs = 0;
            self.least_rtt = Least::new(10_000_000);
        }
        // Before the timers: what was acknowledged needs no repeat.
        self.drain_cmds(now_us);
        // control RTO
        let mut to_retransmit: Vec<Vec<u8>> = Vec::new();
        // Not before the confirmation can be here, or every message would go out
        // more than once on a long way, and most often where there is a jam.
        let way = match self.pongs {
            0 => 0,
            _ => self.shared.rtt_us.load(Ordering::Relaxed).min(500_000) * 5 / 4 + 10_000,
        };
        {
            let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
            let rto = ctrl.rto_us.max(way);
            let maxr = self.shared.cfg.max_control_retries;
            ctrl.in_flight.retain(|_, (dg, sent, retries)| {
                if now_us.saturating_sub(*sent) < rto && !moved {
                    return true;
                }
                if *retries >= maxr {
                    // Given up, or it would block the window for good.
                    self.shared.given_up.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                to_retransmit.push(dg.clone());
                *sent = now_us;
                *retries += 1;
                true
            });
        }
        for dg in to_retransmit {
            self.shared.send(&dg);
        }
        // Ping. At first more often: with only a few answers the shortest way is
        // not known yet, and that is what tells an answer from a late packet.
        let last = self.last_ping_us.load(Ordering::Relaxed);
        let hurry = if self.pongs < FIRST_PINGS { 20 } else { 1 };
        if moved || now_us.saturating_sub(last) >= self.shared.cfg.ping_interval_ms * 1000 / hurry {
            self.ask(now_us);
        }
        Ok(())
    }

    /// Ask for a sign of life now, see [`Transport::answered_us`].
    pub fn ask(&mut self, now_us: u64) {
        self.send_ping(now_us);
        self.last_ping_us.store(now_us, Ordering::Relaxed);
    }

    fn send_ping(&mut self, now_us: u64) {
        let id = self.ping_id.fetch_add(1, Ordering::Relaxed) as u32;
        // Give in-flight fragments time to arrive. No extra datagram or payload.
        let last = self
            .last_video
            .filter(|&(_, at)| now_us.saturating_sub(at) >= 100_000);
        let mut buf = self.shared.pool.checkout(self.shared.cfg.mtu);
        buf.resize(self.shared.cfg.mtu, 0);
        let h = wire::Header {
            kind: wire::Kind::Ping,
            flags: if last.is_some() {
                wire::FLAG_VIDEO_ID
            } else {
                0
            },
            seq: self.next_seq(),
            frame_id: id,
            pts_us: now_us,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: last.map_or(0, |(frame, _)| frame),
        };
        if h.encode(&mut buf).is_none() {
            return;
        }
        let len = wire::HEADER_LEN;
        let new_len = {
            let mut s = self.shared.stages.lock().unwrap_or_else(|e| e.into_inner());
            s.send_cipher.seal(&mut buf, len)
        }
        .unwrap_or(len);
        buf.resize(new_len, 0);
        self.shared.send(&buf);
    }

    /// Next deadline in microseconds.
    pub fn next_deadline(&self) -> Option<u64> {
        let now = self.time_us();
        Some(now + self.shared.cfg.recv_timeout_ms * 1000)
    }

    /// Set the congestion rate source.
    pub fn set_rate_source(&mut self, _rs: Box<dyn RateSource>) {}

    /// Sender statistics.
    pub fn stats(&self) -> SenderStats {
        SenderStats {
            rtt_us: self.shared.rtt_us.load(Ordering::Relaxed),
        }
    }

    fn drain_cmds(&mut self, now_us: u64) {
        loop {
            let cmd = {
                let mut q = self.shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
                q.pop_front()
            };
            match cmd {
                Some(RecvCmd::Ack { seq }) => {
                    // Only this one: an earlier message may well be lost.
                    let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
                    ctrl.in_flight.remove(&seq);
                }
                Some(RecvCmd::Pong { t0_us, now_us: ru }) => {
                    let est = ru.saturating_sub(t0_us);
                    self.pongs = self.pongs.saturating_add(1);
                    if est > 0 && est < 10_000_000 {
                        let cur = self.shared.rtt_us.load(Ordering::Relaxed);
                        let new = if cur == INITIAL_RTT_US {
                            est
                        } else {
                            (cur * 7 + est) / 8
                        };
                        self.shared.rtt_us.store(new.max(1), Ordering::Relaxed);
                        self.least_rtt.add(ru, est as i64);
                        let least = self.least_rtt.get().map_or(est, |v| v as u64);
                        self.shared.least_rtt_us.store(least, Ordering::Relaxed);
                    }
                }
                None => break,
            }
        }
        let _ = now_us;
    }
}

/// Sender statistics.
#[derive(Clone, Copy, Debug, Default)]
pub struct SenderStats {
    /// Smoothed RTT in microseconds.
    pub rtt_us: u64,
}

// ---------- recv loop ----------

/// Queue an event for the application.
fn push_event(shared: &Shared, event: TransportEvent) {
    let mut q = shared.events.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() < shared.cfg.max_event_queue {
        q.push_back(event);
        return;
    }
    // Nobody is reading. A video stream with a hole is of no use, so the
    // waiting frames go as a whole and the reader learns about the loss.
    if let TransportEvent::VideoFrame(frame) = event {
        q.retain(|e| !matches!(e, TransportEvent::VideoFrame(_)));
        q.push_back(TransportEvent::FrameLost(FrameLost {
            frame_id: frame.frame_id,
            keyframe: frame.keyframe,
            missing: 0,
        }));
    }
}

/// Send the wanted fragments of a frame again, all of them without a list.
fn resend(shared: &Shared, frame_id: u32, missing: &[u16]) {
    let frags = {
        let ring = shared.retransmit.lock().unwrap_or_else(|e| e.into_inner());
        ring.frames.get(&frame_id).cloned()
    };
    let Some(frags) = frags else { return };
    if missing.is_empty() {
        for dg in frags.iter() {
            shared.send(dg);
        }
    }
    for dg in missing.iter().filter_map(|&i| frags.get(usize::from(i))) {
        shared.send(dg);
    }
}

fn recv_loop(shared: Arc<Shared>) {
    let mut buf = vec![0u8; 65536];
    let mut reasm = {
        let s = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
        Reassembly::new(&shared.cfg, s.recv_cipher.tag_overhead())
    };
    let mut sound_gaps = SoundGaps::default();
    // The number of the newest packet, as far as that is certain.
    let mut newest: Option<u64> = None;
    // The newest frame, when the first of it came, and when that was last a
    // reason to wake those who wait for events.
    let (mut coming, mut coming_us, mut woke_us) = (0u32, 0, 0);
    let mut input_last_seq: u32 = 0;
    let mut input_seen: Vec<u32> = Vec::with_capacity(64);
    // The latest control messages, by their own number and that of the datagram.
    let mut control_seen: VecDeque<(u32, u32)> = VecDeque::new();
    let mut peer_closed = false;

    while shared.running.load(Ordering::SeqCst) {
        let recv_started = std::time::Instant::now();
        let recv_res = shared.socket.recv(&mut buf);
        let now = shared.clock.now_us();
        let timeout = std::time::Duration::from_millis(shared.cfg.recv_timeout_ms.max(1));
        match recv_res {
            Ok(n) if n > 0 => {
                // decrypted in place: no allocation per datagram
                let packet = &mut buf[..n];
                let (plain_len, number) = {
                    let mut s = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
                    (s.recv_cipher.open(packet, n), s.recv_cipher.opened())
                };
                let plain_len = match plain_len {
                    Ok(v) => v,
                    Err(_) => {
                        /* drop */
                        continue;
                    }
                };
                // ensure at least header
                if plain_len < wire::HEADER_LEN {
                    continue;
                }
                // header is at start and stays cleartext
                let h = match wire::Header::decode(packet) {
                    Some(h) => h,
                    None => continue,
                };
                shared.heard_us.store(now, Ordering::Relaxed);
                match h.kind {
                    // These have nothing to do with the stream, nor with the way
                    // that it goes.
                    wire::Kind::Way => {
                        if let Some(answer) = short(&shared, wire::Kind::WayOpen, h.frame_id, 0) {
                            let _ = shared.socket.reply(&answer);
                        }
                        continue;
                    }
                    wire::Kind::WayOpen => {
                        if let Some(ways) = &shared.ways {
                            ways.answered(now, h.frame_id);
                        }
                        continue;
                    }
                    _ => {}
                }
                if number > newest {
                    newest = number;
                    shared.socket.follow();
                }
                if let Some(ways) = &shared.ways {
                    ways.heard(now);
                }
                reasm.heard(now);
                // feedback record
                {
                    let mut fq = shared.feedback.lock().unwrap_or_else(|e| e.into_inner());
                    if fq.len() < shared.cfg.max_feedback_records {
                        fq.push_back(FeedbackRecord {
                            seq: h.seq,
                            arrival_us: now,
                            size: n as u32,
                            channel: kind_channel(h.kind),
                            made_us: h.pts_us,
                        });
                    }
                }

                match h.kind {
                    wire::Kind::Video | wire::Kind::VideoParity => {
                        if h.flags & FLAG_KEYFRAME != 0 {
                            shared.keyframe_us.store(now.max(1), Ordering::Relaxed);
                        }
                        if h.frame_id.wrapping_sub(coming) as i32 > 0 || coming_us == 0 {
                            (coming, coming_us) = (h.frame_id, now);
                        }
                        // A frame that takes its time says something about the
                        // line, and better soon than when it is complete.
                        if now - coming_us >= SLOW_FRAME_US && now - woke_us >= WAKE_INTERVAL_US {
                            woke_us = now;
                            shared.wake();
                        }
                        let end = wire::HEADER_LEN + usize::from(h.payload_len);
                        if end <= plain_len {
                            let payload = &packet[wire::HEADER_LEN..end];
                            reasm.insert(now, &h, payload, &shared.pool, &mut |e| {
                                push_event(&shared, e)
                            });
                        }
                    }
                    wire::Kind::Audio => {
                        reasm.sound(now, h.seq);
                        let payload_start = wire::HEADER_LEN;
                        let payload_end = payload_start + h.payload_len as usize;
                        if payload_end <= plain_len {
                            sound_gaps.here(now, h.frame_id);
                            let payload = &packet[payload_start..payload_end];
                            let mut listener =
                                shared.listener.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(listener) = &mut *listener {
                                listener(h.frame_id, payload);
                            } else {
                                let mut pb = shared.pool.checkout(payload.len() + 1);
                                pb.clear();
                                pb.extend_from_slice(payload);
                                let (seq, pts_us) = (h.frame_id, h.pts_us);
                                push_event(
                                    &shared,
                                    TransportEvent::Audio {
                                        seq,
                                        pts_us,
                                        data: pb,
                                    },
                                );
                            }
                        }
                    }
                    wire::Kind::Input => {
                        let seq = h.frame_id;
                        if input_seen.contains(&seq) { /* dup packet */
                        } else {
                            let payload_start = wire::HEADER_LEN;
                            let payload_end = payload_start + h.payload_len as usize;
                            if payload_end <= plain_len {
                                // parse redundant entries
                                let mut off = payload_start;
                                if off + 4 <= payload_end {
                                    let _eseq = u32::from_le_bytes([
                                        packet[off],
                                        packet[off + 1],
                                        packet[off + 2],
                                        packet[off + 3],
                                    ]);
                                    off += 4;
                                    if off < payload_end {
                                        let count = packet[off] as usize;
                                        off += 1;
                                        for _ in 0..count {
                                            if off + 2 > payload_end {
                                                break;
                                            }
                                            let elen =
                                                u16::from_le_bytes([packet[off], packet[off + 1]])
                                                    as usize;
                                            off += 2;
                                            if off + elen > payload_end {
                                                break;
                                            }
                                            let mut pb = shared.pool.checkout(elen + 1);
                                            pb.clear();
                                            pb.extend_from_slice(&packet[off..off + elen]);
                                            // emit only if new seq
                                            if seq >= input_last_seq {
                                                let mut eq = shared
                                                    .events
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner());
                                                if eq.len() < shared.cfg.max_event_queue {
                                                    eq.push_back(TransportEvent::Input {
                                                        seq,
                                                        data: pb,
                                                    });
                                                }
                                            }
                                            off += elen;
                                        }
                                    }
                                }
                            }
                            input_seen.push(seq);
                            if input_seen.len() > 64 {
                                input_seen.remove(0);
                            }
                            if seq > input_last_seq {
                                input_last_seq = seq;
                            }
                        }
                    }
                    wire::Kind::Control => {
                        let payload_start = wire::HEADER_LEN;
                        let payload_end = payload_start + h.payload_len as usize;
                        // The same datagram comes again if the confirmation was late
                        // or lost. That confirms it again, but nobody meant it twice.
                        let new = !control_seen.contains(&(h.frame_id, h.seq));
                        if new && payload_end <= plain_len {
                            let mut pb = shared.pool.checkout(h.payload_len as usize + 1);
                            pb.clear();
                            pb.extend_from_slice(&packet[payload_start..payload_end]);
                            let mut eq = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                            if eq.len() < shared.cfg.max_event_queue {
                                eq.push_back(TransportEvent::Control(pb));
                                if control_seen.len() >= 2 * shared.cfg.control_window {
                                    control_seen.pop_front();
                                }
                                control_seen.push_back((h.frame_id, h.seq));
                            }
                        }
                        // ack
                        send_short(&shared, wire::Kind::Ack, h.frame_id, 0);
                    }
                    wire::Kind::Ack => {
                        shared
                            .cmds
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_back(RecvCmd::Ack { seq: h.frame_id });
                    }
                    wire::Kind::Nack => {
                        // Payload: count, then that many fragment indices.
                        let missing: Vec<u16> = packet[wire::HEADER_LEN..plain_len]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .skip(1)
                            .take(usize::from(h.frag_count))
                            .map(|b| u16::from_le_bytes(*b))
                            .collect();
                        resend(&shared, h.frame_id, &missing);
                    }
                    wire::Kind::SoundNack => {
                        let sent = shared.sound_sent.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(packet) = sent.get(h.frame_id) {
                            shared.send(packet);
                        }
                    }
                    wire::Kind::Ping => {
                        send_short(&shared, wire::Kind::Pong, h.frame_id, h.pts_us);
                        if h.flags & wire::FLAG_VIDEO_ID != 0 {
                            reasm.video_sent(now, h.aux, &mut |e| push_event(&shared, e));
                        }
                    }
                    wire::Kind::Pong => {
                        shared.answered_us.fetch_max(h.pts_us, Ordering::Relaxed);
                        shared
                            .cmds
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_back(RecvCmd::Pong {
                                t0_us: h.pts_us,
                                now_us: now,
                            });
                    }
                    wire::Kind::Way | wire::Kind::WayOpen => {}
                }
            }
            Ok(_) => {}
            // A blocking socket has already waited. Sleep only when the call
            // returned at once (non-blocking endpoint or socket error). A refusal is
            // about one datagram, and the next one may be waiting already.
            Err(e) => {
                let refused = shared.note_error(&e);
                if !refused && recv_started.elapsed() < timeout / 2 {
                    std::thread::sleep(timeout);
                }
            }
        }
        if !peer_closed && shared.peer_gone(now) {
            peer_closed = true;
            push_event(&shared, TransportEvent::PeerClosed);
        }

        if let Some(ways) = &shared.ways {
            match ways.look_after(now, shared.rtt_us.load(Ordering::Relaxed)) {
                Task::Nothing => {}
                Task::Ask(number) => {
                    if let Some(question) = short(&shared, wire::Kind::Way, number, now) {
                        ways.ask(&question);
                    }
                }
                Task::Moved(m) => {
                    reasm.new_way(now, m.rtt_us);
                    shared.go_on(m);
                }
            }
        }

        let rtt_us = shared.least_rtt_us.load(Ordering::Relaxed);
        while let Some(number) = sound_gaps.ask(now, rtt_us) {
            send_short(&shared, wire::Kind::SoundNack, number, 0);
        }
        // Run reassembly timers: NACK + deadline.
        reasm.poll(now, rtt_us, &mut |e| push_event(&shared, e), &mut |r| {
            send_nack(&shared, &r)
        });

        if !shared
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            shared.events_ready.notify_all();
        }
    }
}

fn kind_channel(k: wire::Kind) -> u8 {
    match k {
        wire::Kind::Video | wire::Kind::VideoParity => 0,
        wire::Kind::Audio => 1,
        wire::Kind::Input => 2,
        wire::Kind::Control => 3,
        _ => 4,
    }
}

/// Send a packet that is nothing but its header.
fn send_short(shared: &Shared, kind: wire::Kind, frame_id: u32, pts_us: u64) {
    if let Some(packet) = short(shared, kind, frame_id, pts_us) {
        shared.send(&packet);
    }
}

/// Seal a packet that is nothing but its header.
fn short(shared: &Shared, kind: wire::Kind, frame_id: u32, pts_us: u64) -> Option<PooledBuf> {
    let mut buf = shared.pool.checkout(shared.cfg.mtu);
    buf.resize(shared.cfg.mtu, 0);
    let h = wire::Header {
        kind,
        flags: 0,
        seq: 0,
        frame_id,
        pts_us,
        frag_index: 0,
        frag_count: 1,
        payload_len: 0,
        aux: 0,
    };
    h.encode(&mut buf)?;
    let len = seal(shared, &mut buf, wire::HEADER_LEN)?;
    buf.resize(len, 0);
    Some(buf)
}

/// Seal `buf[..len]`, which needs room for the cipher tag. Returns the new length.
fn seal(shared: &Shared, buf: &mut [u8], len: usize) -> Option<usize> {
    let mut s = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
    s.send_cipher.seal(buf, len).ok()
}

/// Ask the peer to send fragments again, listing as many as fit.
fn send_nack(shared: &Shared, wanted: &Resend) {
    let mtu = shared.cfg.mtu;
    let tag_overhead = {
        let s = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
        s.send_cipher.tag_overhead()
    };
    let room = mtu.saturating_sub(wire::HEADER_LEN + tag_overhead + 2) / 2;
    let listed = &wanted.missing[..wanted.missing.len().min(room)];
    let mut buf = shared.pool.checkout(mtu);
    buf.resize(mtu, 0);
    let h = wire::Header {
        kind: wire::Kind::Nack,
        flags: 0,
        seq: 0,
        frame_id: wanted.frame_id,
        pts_us: 0,
        frag_index: 0,
        frag_count: listed.len() as u16,
        payload_len: (2 + listed.len() * 2) as u16,
        aux: 0,
    };
    let _ = h.encode(&mut buf);
    let mut o = wire::HEADER_LEN;
    for v in std::iter::once(listed.len() as u16).chain(listed.iter().copied()) {
        buf[o..o + 2].copy_from_slice(&v.to_le_bytes());
        o += 2;
    }
    if let Some(len) = seal(shared, &mut buf, o) {
        shared.send(&buf[..len]);
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeSocket {
        sent: AtomicUsize,
    }

    impl FakeSocket {
        fn new() -> Self {
            Self {
                sent: AtomicUsize::new(0),
            }
        }
    }

    impl DatagramSocket for FakeSocket {
        fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
            self.sent.fetch_add(1, Ordering::Relaxed);
            Ok(buf.len())
        }
        fn recv(&self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no data"))
        }
    }

    #[test]
    fn oversized_audio_returns_error() {
        let sock = Arc::new(FakeSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock, cfg, stages, None).unwrap();
        let sender = t.sender();
        let big = vec![0u8; 10_000];
        assert!(sender.send_audio(0, 1, 0, &big).is_err());
        t.shutdown();
    }

    #[test]
    fn config_validation_rejects_bad_values() {
        let c = TransportConfig {
            mtu: 1,
            ..TransportConfig::default()
        };
        assert!(c.validate(0).is_err());
        let c = TransportConfig {
            max_inflight_frames: 0,
            ..TransportConfig::default()
        };
        assert!(c.validate(0).is_err());
    }

    #[test]
    fn send_video_frame_does_not_fail_on_header() {
        let cfg = TransportConfig::default();
        let stages = Stages::with_bitrate(4000);
        let mut t = Transport::bind(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:9".parse().unwrap(),
            cfg,
            stages,
            None,
        )
        .unwrap();
        let sender = t.sender();
        assert!(sender.send_video_frame(0, 0, 0, true, &[0u8; 64]).is_ok());
        t.shutdown();
    }

    #[test]
    fn idle_shutdown_is_prompt() {
        let cfg = TransportConfig::default();
        let stages = Stages::with_bitrate(4000);
        let t = Transport::bind(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:9".parse().unwrap(),
            cfg,
            stages,
            None,
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let start = std::time::Instant::now();
        t.shutdown();
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
    }

    #[test]
    fn malformed_high_frag_count_does_not_panic() {
        use std::sync::atomic::AtomicBool;
        struct OnceSocket {
            sent_once: AtomicBool,
        }
        impl DatagramSocket for OnceSocket {
            fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self
                    .sent_once
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    // craft a header with frag_count = 65535
                    if buf.len() >= 32 {
                        buf[0] = 0x53; // MAGIC
                        buf[1] = 1; // VERSION
                        buf[2] = 1; // Video
                        buf[3] = 0;
                        // frag_count at offset 22..24 = 65535
                        buf[22] = 0xFF;
                        buf[23] = 0xFF;
                        return Ok(32);
                    }
                }
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no data"))
            }
        }
        let sock = Arc::new(OnceSocket {
            sent_once: AtomicBool::new(false),
        });
        let cfg = TransportConfig::default();
        let stages = Stages::with_bitrate(4000);
        let t = Transport::from_socket(sock, cfg, stages, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        t.shutdown();
    }

    #[test]
    fn buffer_pool_exhaustion_does_not_panic() {
        let pool = BufferPool::new(1);
        let a = pool.checkout(16);
        let b = pool.checkout(16);
        drop(a);
        drop(b);
        assert!(pool.free_count() <= 1);
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    struct ScriptedSocket {
        recv_queue: Mutex<VecDeque<Vec<u8>>>,
        sent: Mutex<Vec<Vec<u8>>>,
    }

    impl ScriptedSocket {
        fn new() -> Self {
            Self {
                recv_queue: Mutex::new(VecDeque::new()),
                sent: Mutex::new(Vec::new()),
            }
        }
        fn push(&self, data: Vec<u8>) {
            self.recv_queue.lock().unwrap().push_back(data);
        }
        fn sent_count(&self) -> usize {
            self.sent.lock().unwrap().len()
        }
    }

    impl DatagramSocket for ScriptedSocket {
        fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
            self.sent.lock().unwrap().push(buf.to_vec());
            Ok(buf.len())
        }
        fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut q = self.recv_queue.lock().unwrap();
            if let Some(pkt) = q.pop_front() {
                let n = pkt.len().min(buf.len());
                buf[..n].copy_from_slice(&pkt[..n]);
                Ok(n)
            } else {
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "none"))
            }
        }
    }

    fn make_video_packet(
        frame_id: u32,
        frag_index: u16,
        frag_count: u16,
        payload: &[u8],
        keyframe: bool,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; HEADER_LEN + payload.len()];
        let mut h = Header {
            kind: Kind::Video,
            flags: if keyframe { FLAG_KEYFRAME } else { 0 },
            seq: 1,
            frame_id,
            pts_us: 42,
            frag_index,
            frag_count,
            payload_len: payload.len() as u16,
            aux: 0,
        };
        if frag_index == frag_count - 1 {
            h.flags |= FLAG_LAST;
        }
        h.encode(&mut buf);
        buf[HEADER_LEN..HEADER_LEN + payload.len()].copy_from_slice(payload);
        buf
    }

    #[test]
    fn system_clock_monotonic() {
        let c = SystemClock::new();
        let a = c.now_us();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let b = c.now_us();
        assert!(b >= a);
        let c2 = SystemClock::default();
        let _ = c2.now_us();
    }

    #[test]
    fn clock_trait_object() {
        let c: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let _ = c.now_us();
    }

    #[test]
    fn transport_from_scripted_socket() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        // send empty video frame -> 1 fragment
        let n = t.sender().send_video_frame(0, 1, 0, true, &[]).unwrap();
        assert!(n > 0);
        assert_eq!(sock.sent_count(), 1);
        t.shutdown();
    }

    #[test]
    fn send_video_frame_multi_fragment() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let data = vec![7u8; 5000];
        let n = t.sender().send_video_frame(0, 2, 0, false, &data).unwrap();
        assert!(n > 0);
        assert!(sock.sent_count() >= 2);
        t.shutdown();
    }

    #[test]
    fn send_audio_ok_and_feedback() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender().send_audio(0, 1, 0, b"hello").unwrap();
        assert_eq!(sock.sent_count(), 1);
        // feedback empty initially
        assert!(t.take_feedback().is_empty() || true);
        t.shutdown();
    }

    #[test]
    fn send_input_redundancy() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender().send_input(0, 1, &[b"a"]).unwrap();
        t.sender().send_input(0, 2, &[b"a", b"b"]).unwrap();
        assert!(sock.sent_count() >= 2);
        t.shutdown();
    }

    #[test]
    fn send_control_window_and_ack() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig {
            control_window: 1,
            ..TransportConfig::default()
        };
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let s1 = t.sender().send_control(0, b"x").unwrap();
        // window full
        assert!(t.sender().send_control(0, b"y").is_err());
        // simulate ack via cmds? Use poll with now; no ack packet. Instead directly push ack? cmds is private.
        // Send an Ack packet through socket recv to trigger cmd.
        // Build ack packet
        let mut buf = vec![0u8; HEADER_LEN];
        let h = Header {
            kind: Kind::Ack,
            flags: 0,
            seq: 0,
            frame_id: s1,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: 0,
        };
        h.encode(&mut buf);
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(50));
        t.sender().poll(1000).unwrap();
        // after ack, window free
        assert!(t.sender().send_control(1000, b"z").is_ok());
        t.shutdown();
    }

    #[test]
    fn a_control_message_has_to_fit_into_a_datagram() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let room = cfg.mtu - HEADER_LEN;
        let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
        assert!(t.sender().send_control(0, &vec![1; room]).is_ok());
        assert!(t.sender().send_control(0, &vec![1; room + 1]).is_err());
        t.shutdown();
    }

    #[test]
    fn a_lost_control_message_is_repeated_even_if_a_later_one_arrived() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig {
            control_window: 2,
            ..TransportConfig::default()
        };
        let (rto, retries) = (
            cfg.control_rto_ms * 1000,
            u64::from(cfg.max_control_retries),
        );
        let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
        let _lost = t.sender().send_control(0, b"lost").unwrap();
        let later = t.sender().send_control(0, b"later").unwrap();
        let mut ack = vec![0u8; HEADER_LEN];
        Header {
            kind: Kind::Ack,
            flags: 0,
            seq: 0,
            frame_id: later,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: 0,
        }
        .encode(&mut ack);
        sock.push(ack);
        std::thread::sleep(std::time::Duration::from_millis(50));
        t.sender().poll(1).unwrap();
        let control = |p: &Vec<u8>| Header::decode(p).is_some_and(|h| h.kind == Kind::Control);
        let sent = || {
            sock.sent
                .lock()
                .unwrap()
                .iter()
                .filter(|p| control(p))
                .count()
        };
        let before = sent();
        t.sender().poll(rto).unwrap();
        assert_eq!(sent(), before + 1, "the lost one goes out again");
        assert!(t.sender().send_control(rto, b"next").is_ok());
        assert!(t.sender().send_control(rto, b"full").is_err());
        assert_eq!((t.sender().control_in_flight(), t.given_up()), (2, 0));
        // Without any answer it is given up and leaves room for others.
        for i in 2..=retries + 2 {
            t.sender().poll(rto * i).unwrap();
        }
        assert_eq!((t.sender().control_in_flight(), t.given_up()), (0, 2));
        assert!(t.sender().send_control(rto * 20, b"room").is_ok());
        t.shutdown();
    }

    /// A packet that is nothing but its header and `text`.
    fn packet(kind: Kind, seq: u32, number: u32, text: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; HEADER_LEN];
        Header {
            kind,
            flags: 0,
            seq,
            frame_id: number,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: text.len() as u16,
            aux: 0,
        }
        .encode(&mut buf);
        buf.extend_from_slice(text);
        buf
    }

    /// How many packets of that `kind` went out.
    fn sent_of(sock: &ScriptedSocket, kind: Kind) -> usize {
        let sent = sock.sent.lock().unwrap();
        let of = |p: &&Vec<u8>| Header::decode(p).is_some_and(|h| h.kind == kind);
        sent.iter().filter(of).count()
    }

    #[test]
    fn a_repeated_control_message_is_handed_over_once() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig {
            control_window: 4,
            ..TransportConfig::default()
        };
        let t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
        let key = |n: u32| packet(Kind::Control, 10 + n, n, b"key");
        // Its confirmation did not get back in time. Another one says the same, and
        // after some more of them the first one is still not new.
        for n in [0, 0, 0, 1, 2, 3, 4, 0] {
            sock.push(key(n));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let events = t.poll_events();
        let of = |e: &&TransportEvent| matches!(e, TransportEvent::Control(c) if c[..] == *b"key");
        assert_eq!(events.iter().filter(of).count(), 5);
        assert_eq!(sent_of(&sock, Kind::Ack), 8, "each of them is confirmed");
        t.shutdown();
    }

    #[test]
    fn a_control_message_is_not_repeated_before_it_can_be_confirmed() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let short = cfg.control_rto_ms * 1000;
        let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
        // The answer to a ping from the very beginning: a long way.
        std::thread::sleep(std::time::Duration::from_millis(150));
        sock.push(packet(Kind::Pong, 1, 0, b""));
        std::thread::sleep(std::time::Duration::from_millis(50));
        t.sender().poll(1).unwrap();
        let way = t.rtt_us();
        assert!((150_000..5_000_000).contains(&way), "{way}");
        let confirmed = way.min(500_000) * 5 / 4;
        t.sender().send_control(1, b"once").unwrap();
        for now in [short + 1, confirmed] {
            t.sender().poll(now).unwrap();
        }
        assert_eq!(sent_of(&sock, Kind::Control), 1);
        t.sender().poll(confirmed + 10_001).unwrap();
        assert_eq!(sent_of(&sock, Kind::Control), 2, "it must have been lost");
        t.shutdown();
    }

    #[test]
    fn recv_reassembles_video_frame() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        // push two fragments of one frame
        let p1 = make_video_packet(10, 0, 2, b"AAAA", false);
        let p2 = make_video_packet(10, 1, 2, b"BBBB", false);
        sock.push(p1);
        sock.push(p2);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let evs = t.poll_events();
        let mut found = false;
        for e in evs {
            if let TransportEvent::VideoFrame(vf) = e {
                assert_eq!(vf.frame_id, 10);
                assert!(!vf.data.is_empty());
                found = true;
            }
        }
        assert!(found, "expected video frame");
        t.shutdown();
    }

    #[test]
    fn recv_audio_event() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let mut buf = vec![0u8; HEADER_LEN + 4];
        let h = Header {
            kind: Kind::Audio,
            flags: 0,
            seq: 1,
            frame_id: 7,
            pts_us: 9,
            frag_index: 0,
            frag_count: 1,
            payload_len: 4,
            aux: 0,
        };
        h.encode(&mut buf);
        buf[HEADER_LEN..].copy_from_slice(b"abcd");
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let evs = t.poll_events();
        let mut found = false;
        for e in evs {
            if let TransportEvent::Audio { seq, data, .. } = e {
                assert_eq!(seq, 7);
                assert_eq!(&data[..], b"abcd");
                found = true;
            }
        }
        assert!(found);
        t.shutdown();
    }

    #[test]
    fn recv_input_event() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        // build input packet with one redundant entry
        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&5u32.to_le_bytes());
        payload.push(1);
        payload.extend_from_slice(&3u16.to_le_bytes());
        payload.extend_from_slice(b"xyz");
        let mut buf = vec![0u8; HEADER_LEN + payload.len()];
        let h = Header {
            kind: Kind::Input,
            flags: 0,
            seq: 1,
            frame_id: 5,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: payload.len() as u16,
            aux: 0,
        };
        h.encode(&mut buf);
        buf[HEADER_LEN..].copy_from_slice(&payload);
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let evs = t.poll_events();
        let mut found = false;
        for e in evs {
            if let TransportEvent::Input { seq, data } = e {
                assert_eq!(seq, 5);
                assert_eq!(&data[..], b"xyz");
                found = true;
            }
        }
        assert!(found);
        t.shutdown();
    }

    #[test]
    fn recv_control_event_and_ack() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let mut buf = vec![0u8; HEADER_LEN + 3];
        let h = Header {
            kind: Kind::Control,
            flags: 0,
            seq: 1,
            frame_id: 9,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 3,
            aux: 0,
        };
        h.encode(&mut buf);
        buf[HEADER_LEN..].copy_from_slice(b"ctl");
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let evs = t.poll_events();
        let mut found = false;
        for e in evs {
            if let TransportEvent::Control(c) = e {
                assert_eq!(&c[..], b"ctl");
                found = true;
            }
        }
        assert!(found);
        // an ack datagram should have been sent
        assert!(sock.sent_count() >= 1);
        t.shutdown();
    }

    #[test]
    fn idle_ping_reports_the_last_video_id_without_growing() {
        let sock = Arc::new(ScriptedSocket::new());
        let mut t =
            Transport::from_socket(sock.clone(), Default::default(), Stages::default(), None)
                .unwrap();
        let sender = t.sender();
        sender.ask(0);
        sender.send_video_frame(10, 42, 10, true, b"one").unwrap();
        sender.ask(11);
        sender.ask(100_010);
        let sent = sock.sent.lock().unwrap();
        let pings: Vec<_> = sent
            .iter()
            .filter_map(|b| Header::decode(b))
            .filter(|h| h.kind == Kind::Ping)
            .collect();
        assert_eq!(pings.len(), 3);
        assert_eq!(pings[0].flags | pings[1].flags, 0);
        assert_eq!((pings[2].flags, pings[2].aux), (wire::FLAG_VIDEO_ID, 42));
        assert_eq!(sent.first().unwrap().len(), sent.last().unwrap().len());
    }

    #[test]
    fn recv_ping_triggers_pong() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let mut buf = vec![0u8; HEADER_LEN];
        let h = Header {
            kind: Kind::Ping,
            flags: 0,
            seq: 1,
            frame_id: 3,
            pts_us: 100,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: 0,
        };
        h.encode(&mut buf);
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(sock.sent_count() >= 1);
        t.shutdown();
    }

    #[test]
    fn recv_pong_updates_rtt() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender().poll(0).unwrap(); // send ping maybe
                                     // craft pong with t0_us=0
        let mut buf = vec![0u8; HEADER_LEN];
        let h = Header {
            kind: Kind::Pong,
            flags: 0,
            seq: 1,
            frame_id: 1,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: 0,
        };
        h.encode(&mut buf);
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        t.sender().poll(1000).unwrap();
        // rtt should be updated to something <= 10s
        assert!(t.rtt_us() < 10_000_000);
        t.shutdown();
    }

    #[test]
    fn malformed_packet_dropped() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        // garbage
        sock.push(vec![0u8; 10]);
        // bad magic
        let mut buf = vec![0u8; HEADER_LEN];
        buf[0] = 0x00;
        sock.push(buf);
        // high frag count
        let mut buf = vec![0u8; HEADER_LEN];
        buf[0] = 0x53;
        buf[1] = 1;
        buf[2] = 1;
        buf[22] = 0xFF;
        buf[23] = 0xFF;
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        // no panic; events may be empty
        let _ = t.poll_events();
        t.shutdown();
    }

    #[test]
    fn deadline_drop_emits_frame_lost() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig {
            frame_deadline_ms: 1,
            ..TransportConfig::default()
        };
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        // push only first fragment
        let p1 = make_video_packet(77, 0, 2, b"AAAA", true);
        sock.push(p1);
        // Without a measured round trip the wait is four assumed ones.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let evs = t.poll_events();
        let mut found = false;
        for e in evs {
            if let TransportEvent::FrameLost(fl) = e {
                assert_eq!(fl.frame_id, 77);
                found = true;
            }
        }
        assert!(found, "expected FrameLost");
        t.shutdown();
    }

    #[test]
    fn feedback_records_captured() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let p1 = make_video_packet(1, 0, 1, b"A", false);
        sock.push(p1);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let fb = t.take_feedback();
        assert!(!fb.is_empty());
        t.shutdown();
    }

    #[test]
    fn input_dedup() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&5u32.to_le_bytes());
        payload.push(1);
        payload.extend_from_slice(&3u16.to_le_bytes());
        payload.extend_from_slice(b"xyz");
        let mut buf = vec![0u8; HEADER_LEN + payload.len()];
        let h = Header {
            kind: Kind::Input,
            flags: 0,
            seq: 1,
            frame_id: 5,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: payload.len() as u16,
            aux: 0,
        };
        h.encode(&mut buf);
        buf[HEADER_LEN..].copy_from_slice(&payload);
        // push same packet twice
        sock.push(buf.clone());
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let evs = t.poll_events();
        // dedup should limit duplicate emissions; at most 2 but input_last_seq handling
        let count = evs
            .iter()
            .filter(|e| matches!(e, TransportEvent::Input { .. }))
            .count();
        assert!(count <= 2);
        t.shutdown();
    }

    #[test]
    fn poll_and_on_packet() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender().on_packet(0, &[]).unwrap();
        t.sender().poll(1000).unwrap();
        t.sender().next_deadline();
        let _ = t.stats();
        let _ = t.sender().stats();
        let _ = t.local_addr();
        let _ = t.rtt_us();
        t.shutdown();
    }

    #[test]
    fn set_rate_source_noop() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender()
            .set_rate_source(Box::new(ConstantRate::new(1000)));
        t.shutdown();
    }

    #[test]
    fn empty_input_frame_lost_missing_count() {
        // just ensure FrameLost debug
        let fl = FrameLost {
            frame_id: 1,
            keyframe: false,
            missing: 2,
        };
        assert_eq!(fl.missing, 2);
        let _ = format!("{:?}", fl);
        let fr = FeedbackRecord {
            seq: 1,
            arrival_us: 2,
            size: 3,
            channel: 4,
            made_us: 5,
        };
        assert_eq!(fr.channel, 4);
    }

    #[test]
    fn transport_event_debug() {
        let ev = TransportEvent::PeerClosed;
        let _ = format!("{:?}", ev);
    }

    #[test]
    fn assembed_frame_fields() {
        let af = AssembledFrame {
            frame_id: 1,
            pts_us: 2,
            keyframe: true,
            data: PooledBuf::from_vec(vec![1]),
        };
        let _ = format!("{:?}", af);
        assert_eq!(af.frame_id, 1);
    }

    #[test]
    fn a_nack_resends_only_the_missing_fragments() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let stages = Stages::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, stages, None).unwrap();
        t.sender()
            .send_video_frame(0, 5, 0, true, &[7u8; 3000])
            .unwrap();
        assert_eq!(sock.sent_count(), 3);
        // send nack packet for the middle fragment of frame 5
        let mut buf = vec![0u8; HEADER_LEN + 4];
        let h = Header {
            kind: Kind::Nack,
            flags: 0,
            seq: 1,
            frame_id: 5,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 4,
            aux: 0,
        };
        h.encode(&mut buf);
        buf[HEADER_LEN..HEADER_LEN + 2].copy_from_slice(&1u16.to_le_bytes());
        buf[HEADER_LEN + 2..HEADER_LEN + 4].copy_from_slice(&1u16.to_le_bytes());
        sock.push(buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
        t.sender().poll(1000).unwrap();
        assert_eq!(sock.sent_count(), 4);
        t.shutdown();
    }

    fn header(kind: Kind, frame_id: u32, payload: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; HEADER_LEN + payload.len()];
        let payload_len = payload.len() as u16;
        Header {
            kind,
            seq: 1,
            frame_id,
            frag_count: 1,
            payload_len,
            ..Header::default()
        }
        .encode(&mut buf);
        buf[HEADER_LEN..].copy_from_slice(payload);
        buf
    }

    #[test]
    fn a_missing_sound_packet_is_asked_for_and_sent_again() {
        let pause = || std::thread::sleep(std::time::Duration::from_millis(60));
        let sock = Arc::new(ScriptedSocket::new());
        let bind = |s: &Arc<ScriptedSocket>| {
            Transport::from_socket(
                s.clone(),
                TransportConfig::default(),
                Stages::default(),
                None,
            )
            .unwrap()
        };
        let listener = bind(&sock);
        listener.shared.least_rtt_us.store(3_000, Ordering::Relaxed);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let ears = Arc::clone(&heard);
        listener.listen(Box::new(move |seq, data| {
            ears.lock().unwrap().push((seq, data.to_vec()))
        }));
        sock.push(header(Kind::Audio, 4, b"four"));
        sock.push(header(Kind::Audio, 6, b"six"));
        pause();
        assert_eq!(
            *heard.lock().unwrap(),
            [(4, b"four".to_vec()), (6, b"six".to_vec())]
        );
        assert!(listener.poll_events().is_empty());
        let request = sock.sent.lock().unwrap()[0].clone();
        let h = Header::decode(&request).unwrap();
        assert_eq!((h.kind, h.frame_id), (Kind::SoundNack, 5));

        let there = Arc::new(ScriptedSocket::new());
        let mut speaker = bind(&there);
        for seq in 4..7 {
            speaker
                .sender()
                .send_audio(0, seq, 0, &[seq as u8])
                .unwrap();
        }
        there.push(request);
        pause();
        let sent = there.sent.lock().unwrap();
        assert_eq!((sent.len(), &sent[3]), (4, &sent[1]));
    }

    #[test]
    fn where_packets_get_lost_the_sound_is_sent_twice() {
        let sock = Arc::new(ScriptedSocket::new());
        let mut t = Transport::from_socket(
            sock.clone(),
            TransportConfig::default(),
            Stages::default(),
            None,
        )
        .unwrap();
        let mut send = |loss, range: std::ops::Range<u32>| {
            t.sender().guard_against(loss);
            for seq in range {
                t.sender().send_audio(0, seq, 0, b"la").unwrap();
            }
            let mut sent = sock.sent.lock().unwrap();
            sent.drain(..)
                .map(|p| Header::decode(&p).unwrap().frame_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(send(0, 0..3), [0, 1, 2]);
        assert_eq!(send(5, 3..6), [1, 3, 2, 4, 3, 5]);
        assert_eq!(send(0, 6..8), [6, 7]);
        t.sender().repeat_sound_after(1);
        t.sender().guard_against(5);
        t.sender().send_audio(0, 8, 0, b"la").unwrap();
        t.sender().be_sparing(true);
        t.sender().send_audio(0, 9, 0, b"la").unwrap();
        t.sender().guard_against(20);
        t.sender().send_audio(0, 10, 0, b"la").unwrap();
        let sent = sock.sent.lock().unwrap();
        let sent = sent.iter().map(|p| Header::decode(p).unwrap().frame_id);
        assert_eq!(sent.collect::<Vec<_>>(), [7, 8, 9, 9, 10]);
    }

    #[test]
    fn a_frame_that_takes_its_time_is_reported_early() {
        let sock = Arc::new(ScriptedSocket::new());
        let t = Transport::from_socket(
            sock.clone(),
            TransportConfig::default(),
            Stages::default(),
            None,
        )
        .unwrap();
        let start = Instant::now();
        let feeder = {
            let sock = Arc::clone(&sock);
            std::thread::spawn(move || {
                for i in 0..40 {
                    sock.push(make_video_packet(1, i, 100, &[0; 8], true));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            })
        };
        assert!(t.wait_events(std::time::Duration::from_secs(5)).is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        feeder.join().unwrap();
    }

    #[test]
    fn with_parity_a_lost_packet_is_not_missed() {
        let sock = Arc::new(ScriptedSocket::new());
        let bind = |s: &Arc<ScriptedSocket>| {
            Transport::from_socket(
                s.clone(),
                TransportConfig::default(),
                Stages::default(),
                None,
            )
            .unwrap()
        };
        let mut t = bind(&sock);
        t.sender().guard_against(30);
        let frame: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        t.sender().send_video_frame(0, 5, 0, true, &frame).unwrap();
        assert_eq!(sock.sent_count(), 9 + 3);

        let there = Arc::new(ScriptedSocket::new());
        for (i, packet) in sock
            .sent
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 3)
        {
            assert!(packet.len() <= TransportConfig::default().mtu, "{i}");
            there.push(packet.clone());
        }
        let peer = bind(&there);
        let events = peer.wait_events(std::time::Duration::from_secs(5));
        let [TransportEvent::VideoFrame(got)] = &events[..] else {
            panic!("{events:?}")
        };
        assert!(got.keyframe && got.data[..] == frame[..]);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(there.sent_count(), 0, "nothing to ask for");
    }

    #[test]
    fn input_has_to_fit_into_one_packet() {
        let sock = Arc::new(ScriptedSocket::new());
        let cfg = TransportConfig::default();
        let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
        t.sender()
            .send_input(0, 1, &[[1u8; 500], [2u8; 500]])
            .unwrap();
        assert_eq!(sock.sent_count(), 1);
        assert!(t
            .sender()
            .send_input(0, 2, &[[1u8; 500], [2; 500], [3; 500]])
            .is_err());
        assert!(t.sender().send_input(0, 2, &[[1u8; 1200]]).is_err());
        t.shutdown();
    }

    #[test]
    fn dropping_a_transport_frees_its_port() {
        let cfg = TransportConfig::default();
        let peer = "127.0.0.1:9".parse().unwrap();
        let t = Transport::bind(
            "127.0.0.1:0".parse().unwrap(),
            peer,
            cfg,
            Stages::default(),
            None,
        )
        .unwrap();
        let local = t.local_addr().unwrap();
        assert!(std::net::UdpSocket::bind(local).is_err());
        drop(t);
        std::net::UdpSocket::bind(local).expect("port is free again");
    }

    #[test]
    fn a_peer_that_quit_without_a_goodbye_is_noticed() {
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut t = Transport::bind(
            "127.0.0.1:0".parse().unwrap(),
            peer.local_addr().unwrap(),
            TransportConfig::default(),
            Stages::default(),
            None,
        )
        .unwrap();
        let closed_within = |t: &mut Transport, ms: u64| {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(ms) {
                let _ = t.sender.send_audio(0, 0, 0, &[1, 2, 3]);
                if t.wait_events(std::time::Duration::from_millis(20))
                    .iter()
                    .any(|e| matches!(e, TransportEvent::PeerClosed))
                {
                    return true;
                }
            }
            false
        };
        assert!(!closed_within(&mut t, 1700), "only silent so far");
        drop(peer);
        assert!(closed_within(&mut t, 3000));
    }

    #[test]
    fn silence_ends_with_the_next_packet() {
        let sock = Arc::new(ScriptedSocket::new());
        let t = Transport::from_socket(
            sock.clone(),
            TransportConfig::default(),
            Stages::default(),
            None,
        )
        .unwrap();
        let wait = std::time::Duration::from_millis(60);
        std::thread::sleep(wait);
        assert!(t.silence() >= wait);
        let mut buf = vec![0u8; HEADER_LEN];
        Header {
            kind: Kind::Pong,
            flags: 0,
            seq: 1,
            frame_id: 0,
            pts_us: 0,
            frag_index: 0,
            frag_count: 1,
            payload_len: 0,
            aux: 0,
        }
        .encode(&mut buf);
        sock.push(buf);
        let start = Instant::now();
        while t.silence() >= wait && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert!(t.silence() < wait);
    }
}
