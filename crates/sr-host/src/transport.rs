//! Transport integration: `sr-transport` as the pipeline's video link
//! and `sr-proto` to decode client input and control messages.
//!
//! `Transport` owns a background receive thread that queues events and
//! feedback. The pipeline thread sends encoded frames through
//! [`TransportLink`]; the session control loop drains events with
//! [`SharedTransport::poll_events`] and feeds input events to the
//! [`InputInjector`] and control messages to [`EncControl`].
//!
//! The stages from [`host_stages`] do not encrypt. For a client that has shown
//! it knows the key, `session` puts the `sr-crypto` ciphers into them. FEC is
//! enabled when `config.fec` is true.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Error, InputEvent, InputInjector, Result};
use sr_proto::control::{ControlMessage, Network, Thrift, MAX_POINTER_PART};
use sr_proto::input::InputPacket;
use sr_transport::{
    FeedbackRecord, SrFecDecoder, SrFecEncoder, Stages, Transport, TransportConfig, TransportEvent,
    Waker,
};

use crate::config::Config;
use crate::pipeline::{EncControl, VideoLink};
use crate::pointer::Hand;
use crate::tuning::Wish;

/// Transport settings for the host derived from the host [`Config`].
pub fn host_transport_config(config: &Config) -> TransportConfig {
    TransportConfig {
        mtu: config.max_mtu as usize,
        max_bitrate_kbps: config.bitrate_kbps,
        ..TransportConfig::default()
    }
}

/// Transport stages for the host: constant rate at the configured bitrate,
/// optional FEC, no packet cipher until the crypto handshake is wired.
pub fn host_stages(config: &Config) -> Stages {
    let mut stages = Stages::with_bitrate(config.bitrate_kbps);
    if config.fec {
        // Conservative LAN estimates until `sr-congestion` feeds loss/RTT into the FEC
        // policy: slight loss, single-packet bursts, low RTT.
        stages.fec_encoder = Box::new(SrFecEncoder::new(0.02, 1.0, 10.0));
        stages.fec_decoder = Box::new(SrFecDecoder);
    }
    stages
}

/// Below this, music suffers.
const LEAST_SOUND_KBPS: u32 = 48;
/// How much sound a packet holds unless something else is asked for, in ms.
const SOUND_MS: u8 = 10;

/// Video and sound go out, or not at all, or not before the next keyframe.
const OPEN: u8 = 0;
const HELD: u8 = 1;
const UNTIL_KEYFRAME: u8 = 2;

/// How much later than the round trip says a packet of the client may come.
const JITTER: Duration = Duration::from_millis(50);

/// So long a client gets to confirm that it has heard of the end of its session.
const FAREWELL: Duration = Duration::from_millis(150);

/// Shared, thread-safe handle to a [`Transport`]. The pipeline thread sends
/// video frames through it while the control loop drains events and feedback.
#[derive(Clone)]
pub struct SharedTransport {
    inner: Arc<Mutex<Option<Transport>>>,
    waker: Waker,
    /// Number of the next video frame on the wire. Counted here because the
    /// client takes a gap for a loss, and an encoder that is set up again
    /// starts over at zero.
    next_frame: Arc<AtomicU32>,
    /// Only accessed on keyframes and loss reports, never on a delta frame.
    last_keyframe: Arc<Mutex<Option<(u32, Instant)>>>,
    video_bytes: Arc<AtomicU64>,
    /// See [`SharedTransport::limit_sound`].
    video_limit: Arc<AtomicU32>,
    /// See [`SharedTransport::bound_sound`].
    sound_most: Arc<AtomicU32>,
    sound_ms: Arc<AtomicU8>,
    /// See [`SharedTransport::be_sparing`].
    sparing: Arc<AtomicBool>,
    /// See [`SharedTransport::hold`].
    held: Arc<AtomicU8>,
}

/// So many messages may be on their way at once if they can wait. That is half of
/// what the transport allows.
const PATIENT: usize = 32;

impl SharedTransport {
    /// Wrap a transport.
    pub fn new(transport: Transport) -> Self {
        SharedTransport {
            waker: transport.waker(),
            inner: Arc::new(Mutex::new(Some(transport))),
            next_frame: Arc::new(AtomicU32::new(0)),
            last_keyframe: Arc::default(),
            video_bytes: Arc::new(AtomicU64::new(0)),
            video_limit: Arc::new(AtomicU32::new(0)),
            sound_most: Arc::new(AtomicU32::new(u32::MAX)),
            sound_ms: Arc::new(AtomicU8::new(SOUND_MS)),
            sparing: Arc::default(),
            held: Arc::new(AtomicU8::new(OPEN)),
        }
    }

    /// Pictures sent so far, and how many bytes they took.
    pub fn video_sent(&self) -> (u32, u64) {
        let frames = self.next_frame.load(Ordering::Relaxed);
        (frames, self.video_bytes.load(Ordering::Relaxed))
    }

    fn last_keyframe(&self) -> Option<(u32, Instant)> {
        *self.last_keyframe.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a keyframe went out after this video frame.
    pub fn keyframe_since(&self, frame: u32) -> bool {
        self.last_keyframe()
            .is_some_and(|(id, _)| id.wrapping_sub(frame) as i32 > 0)
    }

    /// Older viewers keep reporting the same loss if the replacement was lost too.
    pub(crate) fn keyframe_in_flight(&self, frame: u32) -> bool {
        self.last_keyframe()
            .is_some_and(|(id, sent)| keyframe_covers(frame, id, sent.elapsed(), self.rtt_us()))
    }

    /// Whether a keyframe went out so recently that what the client says now was
    /// said before it could notice.
    pub(crate) fn keyframe_is_news(&self) -> bool {
        self.last_keyframe()
            .is_some_and(|(_, sent)| is_news(sent.elapsed(), self.rtt_us()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Transport>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Until something came in, for `timeout` at most.
    pub fn wait(&self, timeout: Duration) {
        self.waker.wait(timeout);
    }

    /// Drain queued receive events.
    pub fn poll_events(&self) -> Vec<TransportEvent> {
        match self.lock().as_ref() {
            Some(t) => t.poll_events(),
            None => Vec::new(),
        }
    }

    /// Drain received-packet feedback records for congestion control.
    pub fn take_feedback(&self) -> Vec<FeedbackRecord> {
        match self.lock().as_ref() {
            Some(t) => t.take_feedback(),
            None => Vec::new(),
        }
    }

    /// Current smoothed round-trip time in microseconds.
    pub fn rtt_us(&self) -> u64 {
        match self.lock().as_ref() {
            Some(t) => t.rtt_us(),
            None => 0,
        }
    }

    /// How long nothing at all has come from the client.
    pub fn silence(&self) -> Duration {
        self.lock()
            .as_ref()
            .map_or(Duration::ZERO, Transport::silence)
    }

    /// Ask the client for a sign of life. It answers at once.
    pub fn ask(&self) {
        if let Some(t) = self.lock().as_mut() {
            let now = t.now_us();
            t.sender().ask(now);
        }
    }

    /// While the client is out of reach, send neither video nor sound. All of it would
    /// wait somewhere on the way, in front of the pictures that count when the client is
    /// back, and count as mobile data all the same. Then it goes on with the next
    /// keyframe.
    pub fn hold(&self, hold: bool) {
        let state = if hold { HELD } else { UNTIL_KEYFRAME };
        self.held.store(state, Ordering::Relaxed);
    }

    /// Send so much parity that the client can do without `loss_permille` of a
    /// thousand packets.
    pub fn guard_against(&self, loss_permille: u16) {
        if let Some(t) = self.lock().as_mut() {
            t.sender().guard_against(loss_permille);
        }
    }

    /// Whether data is scarce, so that few losses are no reason to send more.
    pub fn be_sparing(&self, on: bool) {
        if self.sparing.swap(on, Ordering::Relaxed) != on {
            if let Some(t) = self.lock().as_mut() {
                t.sender().be_sparing(on);
            }
        }
    }

    /// The network carries only this much video, in kbit/s: the sound should make
    /// do with less, too. 0 without a limit.
    pub fn limit_sound(&self, video_kbps: u32) {
        self.video_limit.store(video_kbps, Ordering::Relaxed);
    }

    /// The sound should never take more than `kbps`, whatever the network carries,
    /// and come in packets of `ms`: 10, or 20, 40 or 60 to save their headers.
    pub fn bound_sound(&self, kbps: u32, ms: u8) {
        self.sound_most.store(kbps, Ordering::Relaxed);
        if self.sound_ms.swap(ms, Ordering::Relaxed) != ms {
            if let Some(t) = self.lock().as_mut() {
                t.sender()
                    .repeat_sound_after(if ms > SOUND_MS { 1 } else { 2 });
            }
        }
    }

    /// How much sound goes into the next packet, in ms.
    pub fn sound_ms(&self) -> u8 {
        self.sound_ms.load(Ordering::Relaxed)
    }

    /// How much sound there may be of `most` kbit/s.
    pub fn sound_kbps(&self, most: u32) -> u32 {
        let most = most.min(self.sound_most.load(Ordering::Relaxed));
        match self.video_limit.load(Ordering::Relaxed) {
            0 => most,
            video => most.min((video / 12).max(LEAST_SOUND_KBPS)),
        }
    }

    fn send_frame(&self, frame: &sr_core::EncodedFrame) -> Result<()> {
        match self.held.load(Ordering::Relaxed) {
            HELD => return Ok(()),
            UNTIL_KEYFRAME if !frame.keyframe => return Ok(()),
            UNTIL_KEYFRAME => {
                // Unless it has become silent again right now.
                let (from, to) = (UNTIL_KEYFRAME, OPEN);
                let _ = self
                    .held
                    .compare_exchange(from, to, Ordering::Relaxed, Ordering::Relaxed);
            }
            _ => {}
        }
        let mut guard = self.lock();
        let transport = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_state("transport is shut down"))?;
        let now = transport.now_us();
        self.video_bytes
            .fetch_add(frame.data.len() as u64, Ordering::Relaxed);
        let number = self.next_frame.fetch_add(1, Ordering::Relaxed);
        transport.sender().send_video_frame(
            now,
            number,
            frame.pts_us,
            frame.keyframe,
            &frame.data,
        )?;
        if frame.keyframe {
            *self.last_keyframe.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((number, Instant::now()));
        }
        transport.sender().poll(now)?;
        Ok(())
    }

    /// Do what is due: repeat what got lost, ask how long the way takes.
    pub(crate) fn poll(&self) {
        if let Some(t) = self.lock().as_mut() {
            // Ping timestamps and receive times must share the same origin,
            // including when a new viewer connects to a long-running host.
            let now = t.now_us();
            let _ = t.sender().poll(now);
        }
    }

    /// Send one encoded audio packet. Returns false when the transport is gone.
    pub fn send_audio(&self, seq: u32, pts_us: u64, data: &[u8]) -> Result<()> {
        if self.held.load(Ordering::Relaxed) == HELD {
            return Ok(());
        }
        let mut guard = self.lock();
        let transport = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_state("transport is shut down"))?;
        let now = transport.now_us();
        transport.sender().send_audio(now, seq, pts_us, data)
    }

    /// Tell the client that the session is over, and why, see
    /// [`STOP_PLAIN`](sr_proto::control::STOP_PLAIN).
    pub fn send_stop(&self, reason: u8) {
        self.send_control(&ControlMessage::StreamStop { reason });
    }

    /// The same for one who does not expect it. It gets a moment to say that it has
    /// heard, because nobody can repeat it later.
    pub fn farewell(&self, reason: u8) {
        self.send_stop(reason);
        let start = Instant::now();
        let mut again = true;
        while start.elapsed() < FAREWELL {
            let on_its_way = |t: &mut Transport| t.sender().control_in_flight() > 0;
            if !self.lock().as_mut().is_some_and(on_its_way) {
                break;
            }
            // On a long way there is no time to wait and see whether it was lost.
            if again && start.elapsed() >= FAREWELL / 2 {
                again = false;
                self.send_stop(reason);
            }
            self.poll();
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Send a short control message; it is repeated until it arrives. Returns
    /// whether it could be sent: not if too many others are still on their way.
    pub fn send_control(&self, message: &ControlMessage) -> bool {
        let mut buf = [0u8; MAX_POINTER_PART + 32];
        let sent = message
            .encode(&mut buf)
            .map(|n| match self.lock().as_mut() {
                Some(t) => {
                    let now = t.now_us();
                    t.sender().send_control(now, &buf[..n]).is_ok()
                }
                None => false,
            });
        sent.unwrap_or(false)
    }

    /// The same for a message that can wait: some room always stays free for others.
    pub fn send_patient(&self, message: &ControlMessage) -> bool {
        let busy = match self.lock().as_mut() {
            Some(t) => t.sender().control_in_flight() >= PATIENT,
            None => true,
        };
        !busy && self.send_control(message)
    }

    /// Grows when a control message did not arrive in spite of all repeats. The
    /// client may have missed others, too.
    pub fn given_up(&self) -> u64 {
        self.lock().as_ref().map_or(0, Transport::given_up)
    }

    /// Stop the transport receive thread. Idempotent.
    pub fn shutdown(&self) {
        let transport = self.lock().take();
        if let Some(t) = transport {
            t.shutdown();
        }
    }
}

/// [`VideoLink`] that hands encoded frames to `sr-transport`.
pub struct TransportLink {
    shared: SharedTransport,
}

impl TransportLink {
    /// Create a link over a shared transport.
    pub fn new(shared: SharedTransport) -> Self {
        TransportLink { shared }
    }
}

impl VideoLink for TransportLink {
    fn send_frame(&mut self, frame: &sr_core::EncodedFrame) -> Result<()> {
        self.shared.send_frame(frame)
    }

    fn poll(&mut self, _now_us: u64) {
        self.shared.poll();
    }
}

/// Why a transport session ended, when the client caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The transport reported the peer closed the connection.
    PeerClosed,
    /// The client sent `ControlMessage::StreamStop`.
    ClientStop,
    /// The client sent `ControlMessage::Goodbye`.
    Goodbye,
}

/// Counters and stop state produced by [`EventHandler`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSignals {
    /// Input events successfully injected into the OS.
    pub inputs_injected: u32,
    /// Input events that the injector rejected.
    pub input_errors: u32,
    /// Keyframes requested because of client control or lost keyframes.
    pub keyframe_requests: u32,
    /// Lost-frame notifications received from the transport.
    pub frames_lost: u32,
    /// Malformed input/control payloads that were ignored.
    pub decode_errors: u32,
    /// Display id the client asked for (latest `StreamStart` or `SelectDisplay`).
    pub requested_display: Option<u8>,
    /// Set when the client ended the session.
    pub stop: Option<StopReason>,
}

/// Applies transport events to the input injector and encoder control block.
/// Keeps the last applied input batch sequence so redundant input repeats are
/// injected only once.
#[derive(Debug, Default)]
pub struct EventHandler {
    last_input_seq: Option<u32>,
    wish: Option<Wish>,
    lost: Option<u32>,
    network: Option<Network>,
    /// Number of the latest [`Network`] message.
    network_number: Option<u16>,
    thrift: Option<Thrift>,
    /// And of the latest [`Thrift`] message.
    thrift_number: Option<u16>,
    hand: Arc<Hand>,
    signals: SessionSignals,
}

impl EventHandler {
    /// Create a handler for a new session.
    pub fn new() -> Self {
        EventHandler::default()
    }

    /// Current counters and stop state.
    pub fn signals(&self) -> &SessionSignals {
        &self.signals
    }

    /// Where the client leaves the mouse.
    pub fn hand(&self) -> Arc<Hand> {
        Arc::clone(&self.hand)
    }

    /// What the client asked for (`StreamStart`) since the last call.
    pub fn take_wish(&mut self) -> Option<Wish> {
        self.wish.take()
    }

    /// The last frame the client says it lost, since the last call. It can go
    /// on with a keyframe made after that one.
    pub fn take_lost(&mut self) -> Option<u32> {
        self.lost.take()
    }

    /// News from the client about the network since the last call.
    pub fn take_network(&mut self) -> Option<Network> {
        self.network.take()
    }

    /// How much data the client says that the video may take, since the last call.
    pub fn take_thrift(&mut self) -> Option<Thrift> {
        self.thrift.take()
    }

    /// Handle one transport event.
    pub fn handle(
        &mut self,
        event: TransportEvent,
        injector: &mut dyn InputInjector,
        control: &EncControl,
    ) {
        match event {
            TransportEvent::Input { data, .. } => self.handle_input(&data, injector),
            TransportEvent::Control(data) => self.handle_control(&data, control),
            TransportEvent::FrameLost(lost) => {
                self.signals.frames_lost = self.signals.frames_lost.saturating_add(1);
                if lost.keyframe {
                    control.request_keyframe();
                    self.signals.keyframe_requests =
                        self.signals.keyframe_requests.saturating_add(1);
                }
            }
            TransportEvent::PeerClosed => {
                self.signals.stop.get_or_insert(StopReason::PeerClosed);
            }
            // The host does not consume client-bound media or audio.
            TransportEvent::VideoFrame(_) | TransportEvent::Audio { .. } => {}
        }
    }

    /// Decode and apply one client input packet payload. Redundant batch
    /// repeats (same or older sequence) are skipped; malformed payloads count
    /// as `decode_errors`.
    pub fn handle_input(&mut self, data: &[u8], injector: &mut dyn InputInjector) {
        let packet = match InputPacket::decode(data) {
            Ok(p) => p,
            Err(e) => {
                log::debug!("transport: bad input packet: {e}");
                self.signals.decode_errors = self.signals.decode_errors.saturating_add(1);
                return;
            }
        };
        for batch in packet.batches {
            if let Some(last) = self.last_input_seq {
                if batch.seq <= last {
                    continue; // redundant repeat of an already-applied batch
                }
            }
            for event in &batch.events {
                match injector.inject(event) {
                    Ok(()) => {
                        match event {
                            InputEvent::MouseMoveAbs { x, y } => self.hand.put(*x, *y),
                            InputEvent::MouseMoveRel { dx, dy } => self.hand.moved(*dx, *dy),
                            _ => {}
                        }
                        self.signals.inputs_injected =
                            self.signals.inputs_injected.saturating_add(1);
                    }
                    Err(e) => {
                        use InputEvent::{MouseMoveAbs, MouseMoveRel};
                        if matches!(event, MouseMoveAbs { .. } | MouseMoveRel { .. }) {
                            self.hand.failed();
                        }
                        self.signals.input_errors = self.signals.input_errors.saturating_add(1);
                        // Every mouse move fails while a protected window is in
                        // front: do not log each one.
                        if self.signals.input_errors.is_power_of_two() {
                            log::warn!(
                                "input not injected ({} so far): {e}",
                                self.signals.input_errors
                            );
                        }
                    }
                }
            }
            self.last_input_seq = Some(batch.seq);
        }
    }

    /// Decode and apply one client control message payload. Malformed
    /// payloads count as `decode_errors`.
    pub fn handle_control(&mut self, data: &[u8], control: &EncControl) {
        let msg = match ControlMessage::decode(data) {
            Ok(m) => m,
            Err(e) => {
                log::debug!("transport: bad control message: {e}");
                self.signals.decode_errors = self.signals.decode_errors.saturating_add(1);
                return;
            }
        };
        match msg {
            ControlMessage::KeyframeRequest { .. } => {
                control.request_keyframe();
                self.signals.keyframe_requests = self.signals.keyframe_requests.saturating_add(1);
            }
            ControlMessage::FrameLost { last_frame, .. } => self.lost = Some(last_frame),
            ControlMessage::Network(network) => {
                let newer = |n: u16| (network.number.wrapping_sub(n) as i16) > 0;
                if self.network_number.is_none_or(newer) {
                    self.network_number = Some(network.number);
                    self.network = Some(network);
                }
            }
            ControlMessage::Thrift(thrift) => {
                let newer = |n: u16| (thrift.number.wrapping_sub(n) as i16) > 0;
                if self.thrift_number.is_none_or(newer) {
                    self.thrift_number = Some(thrift.number);
                    self.thrift = Some(thrift);
                }
            }
            ControlMessage::StreamStop { .. } => {
                self.signals.stop.get_or_insert(StopReason::ClientStop);
            }
            ControlMessage::Goodbye { .. } => {
                self.signals.stop.get_or_insert(StopReason::Goodbye);
            }
            ControlMessage::StreamStart(cfg) => {
                self.wish = Some(Wish::from(&cfg));
                self.signals.requested_display = Some(cfg.display_id);
            }
            ControlMessage::SelectDisplay { display_id } => {
                self.signals.requested_display = Some(display_id);
            }
            // Handshake/capability and clipboard messages belong to the
            // pairing/handshake and UI work that is not wired yet.
            _ => {}
        }
    }
}

fn keyframe_covers(lost: u32, sent: u32, age: Duration, rtt_us: u64) -> bool {
    let grace = Duration::from_micros(rtt_us.saturating_mul(2).clamp(250_000, 1_000_000));
    sent.wrapping_sub(lost) as i32 > 0 && age < grace
}

fn is_news(age: Duration, rtt_us: u64) -> bool {
    age < Duration::from_micros(rtt_us.min(1_000_000)) + JITTER
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::MouseButton;
    use sr_proto::input::{InputBatch, InputPacket};

    struct CountingInjector {
        events: Vec<InputEvent>,
        fail: bool,
    }

    impl InputInjector for CountingInjector {
        fn inject(&mut self, event: &InputEvent) -> Result<()> {
            if self.fail {
                return Err(Error::Other("injector unavailable".into()));
            }
            self.events.push(event.clone());
            Ok(())
        }
    }

    #[test]
    fn a_lost_replacement_only_suppresses_requests_in_flight() {
        let ms = Duration::from_millis;
        assert!(keyframe_covers(u32::MAX, 0, ms(100), 0));
        assert!(!keyframe_covers(9, 9, ms(1), 0));
        assert!(!keyframe_covers(10, 9, ms(1), 0));
        assert!(!keyframe_covers(9, 10, ms(250), 1_000));
        assert!(keyframe_covers(9, 10, ms(300), 200_000));
        assert!(!keyframe_covers(9, 10, ms(1_000), u64::MAX));
    }

    #[test]
    fn who_cannot_know_of_a_keyframe_yet_asks_in_vain() {
        let ms = Duration::from_millis;
        assert!(is_news(ms(30), 0));
        assert!(is_news(ms(180), 150_000));
        // It asks again after 200 ms, or one and a half round trips.
        assert!(!is_news(ms(200), 25_000));
        assert!(!is_news(ms(450), 300_000));
        assert!(!is_news(ms(1_100), u64::MAX));
    }

    #[test]
    fn control_keyframe_request_sets_flag() {
        let control = EncControl::new(5000, 60);
        let mut h = EventHandler::new();
        let msg = ControlMessage::KeyframeRequest { stream_id: 0 };
        let mut buf = [0u8; 64];
        let n = msg.encode(&mut buf).unwrap();
        h.handle_control(&buf[..n], &control);
        assert!(control.take_keyframe());
        assert_eq!(h.signals().keyframe_requests, 1);
        assert!(h.signals().stop.is_none());
    }

    #[test]
    fn control_stop_and_goodbye_end_session() {
        let control = EncControl::new(5000, 60);
        let mut buf = [0u8; 64];
        for (msg, reason) in [
            (
                ControlMessage::StreamStop { reason: 1 },
                StopReason::ClientStop,
            ),
            (ControlMessage::Goodbye { reason: 2 }, StopReason::Goodbye),
        ] {
            let mut h = EventHandler::new();
            let n = msg.encode(&mut buf).unwrap();
            h.handle_control(&buf[..n], &control);
            assert_eq!(h.signals().stop, Some(reason));
        }
        // First stop reason wins.
        let mut h = EventHandler::new();
        let n = ControlMessage::StreamStop { reason: 0 }
            .encode(&mut buf)
            .unwrap();
        h.handle_control(&buf[..n], &control);
        let n = ControlMessage::Goodbye { reason: 0 }
            .encode(&mut buf)
            .unwrap();
        h.handle_control(&buf[..n], &control);
        assert_eq!(h.signals().stop, Some(StopReason::ClientStop));
    }

    #[test]
    fn malformed_control_and_input_are_counted_not_fatal() {
        let control = EncControl::new(5000, 60);
        let mut h = EventHandler::new();
        let mut inj = CountingInjector {
            events: Vec::new(),
            fail: false,
        };
        h.handle_control(&[0xff, 0xff], &control);
        h.handle_input(&[0x01, 0x02], &mut inj);
        assert_eq!(h.signals().decode_errors, 2);
        assert!(h.signals().stop.is_none());
        assert!(inj.events.is_empty());
    }

    #[test]
    fn input_batches_are_deduplicated_by_sequence() {
        let mut h = EventHandler::new();
        let mut inj = CountingInjector {
            events: Vec::new(),
            fail: false,
        };
        let mk = |seq: u32, down: bool| {
            let batch = InputBatch {
                seq,
                events: vec![InputEvent::MouseButton {
                    btn: MouseButton::Left,
                    down,
                }],
            };
            let packet = InputPacket {
                batches: vec![batch],
            };
            let mut buf = vec![0u8; packet.encoded_len()];
            let n = packet.encode(&mut buf).unwrap();
            buf.truncate(n);
            buf
        };
        h.handle_input(&mk(1, true), &mut inj);
        h.handle_input(&mk(1, true), &mut inj); // redundant repeat
        h.handle_input(&mk(2, false), &mut inj);
        assert_eq!(inj.events.len(), 2);
        assert_eq!(h.signals().inputs_injected, 2);
        assert!(matches!(
            inj.events[0],
            InputEvent::MouseButton { down: true, .. }
        ));
        assert!(matches!(
            inj.events[1],
            InputEvent::MouseButton { down: false, .. }
        ));
    }

    #[test]
    fn redundant_batches_in_one_packet_apply_only_new_ones() {
        let mut h = EventHandler::new();
        let mut inj = CountingInjector {
            events: Vec::new(),
            fail: false,
        };
        let mk = |batches: Vec<InputBatch>| {
            let packet = InputPacket { batches };
            let mut buf = vec![0u8; packet.encoded_len()];
            let n = packet.encode(&mut buf).unwrap();
            buf.truncate(n);
            buf
        };
        let b = |seq: u32| InputBatch {
            seq,
            events: vec![InputEvent::Key {
                hid_usage: seq as u16,
                down: true,
            }],
        };
        // Packet carrying new batch 2 after repeated batch 1.
        h.handle_input(&mk(vec![b(1), b(2)]), &mut inj);
        assert_eq!(inj.events.len(), 2);
        // Another packet repeating 1 and 2 injects nothing new.
        h.handle_input(&mk(vec![b(1), b(2)]), &mut inj);
        assert_eq!(inj.events.len(), 2);
        assert_eq!(h.signals().inputs_injected, 2);
    }

    #[test]
    fn injector_errors_are_counted_and_do_not_advance_state_wrongly() {
        let mut h = EventHandler::new();
        let mut inj = CountingInjector {
            events: Vec::new(),
            fail: true,
        };
        let batch = InputBatch {
            seq: 7,
            events: vec![InputEvent::MouseMoveAbs { x: 1, y: 2 }],
        };
        let packet = InputPacket {
            batches: vec![batch],
        };
        let mut buf = vec![0u8; packet.encoded_len()];
        let n = packet.encode(&mut buf).unwrap();
        h.handle_input(&buf[..n], &mut inj);
        assert_eq!(h.signals().input_errors, 1);
        assert_eq!(h.signals().inputs_injected, 0);
    }

    #[test]
    fn stream_start_is_the_clients_wish() {
        let control = EncControl::new(12_000, 60);
        let mut h = EventHandler::new();
        assert_eq!(h.take_wish(), None);
        let msg = ControlMessage::StreamStart(sr_proto::control::StreamConfig {
            codec: 2,
            width: 1280,
            height: 720,
            fps: 120,
            bitrate_kbps: 5000,
            cursor_mode: 1,
            audio: true,
            display_id: 2,
        });
        let mut buf = [0u8; 64];
        let n = msg.encode(&mut buf).unwrap();
        h.handle_control(&buf[..n], &control);
        let wish = Wish {
            width: 1280,
            height: 720,
            fps: 120,
            bitrate_kbps: 5000,
            codec: sr_core::Codec::Av1,
            pointer_apart: true,
        };
        assert_eq!(h.take_wish(), Some(wish));
        assert_eq!(h.take_wish(), None, "only once");
        assert_eq!(h.signals().requested_display, Some(2));
        // The session decides what comes of it.
        assert_eq!((control.bitrate(), control.fps()), (12_000, 60));
    }

    #[test]
    fn news_about_the_network_may_arrive_in_any_order() {
        let control = EncControl::new(5000, 60);
        let mut h = EventHandler::new();
        let mut tell = |number, limit_kbps| {
            let network = Network {
                number,
                limit_kbps,
                loss_permille: 0,
            };
            let mut buf = [0u8; 32];
            let n = ControlMessage::Network(network).encode(&mut buf).unwrap();
            h.handle_control(&buf[..n], &control);
            h.take_network().map(|n| n.limit_kbps)
        };
        assert_eq!(tell(u16::MAX, 5000), Some(5000));
        assert_eq!(tell(1, 3000), Some(3000));
        assert_eq!(tell(0, 4000), None, "overtaken");
        assert_eq!(tell(1, 3000), None, "sent twice");
        assert_eq!(tell(2, 0), Some(0));
    }

    #[test]
    fn select_display_records_latest_request() {
        let control = EncControl::new(12_000, 60);
        let mut h = EventHandler::new();
        let mut buf = [0u8; 32];
        for id in [3u8, 1u8] {
            let msg = ControlMessage::SelectDisplay { display_id: id };
            let n = msg.encode(&mut buf).unwrap();
            h.handle_control(&buf[..n], &control);
            assert_eq!(h.signals().requested_display, Some(id));
        }
    }

    #[test]
    fn peer_closed_sets_stop_reason() {
        let control = EncControl::new(5000, 60);
        let mut h = EventHandler::new();
        let mut inj = CountingInjector {
            events: Vec::new(),
            fail: false,
        };
        h.handle(TransportEvent::PeerClosed, &mut inj, &control);
        assert_eq!(h.signals().stop, Some(StopReason::PeerClosed));
    }
}
