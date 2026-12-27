//! The network side of a client: connect to a host, receive, send input.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::fine;
use crate::line::Line;
use crate::outbox::Outbox;
use crate::pointer::{Pointer, Pointers};
use crate::route;
use crate::sound::Sound;
use sr_core::{Codec, Error, InputEvent, Level, Resolution, Result};
use sr_proto::control::{ControlMessage, StreamConfig, Thrift, POINTER_APART, STOP_TAKEN_OVER};
use sr_transport::config::{session_timeout, SLOW_FEEDBACK_US};
use sr_transport::{
    SrFecDecoder, Stages, Transport, TransportConfig, TransportEvent, Waker, Way, Ways,
};

/// Pace movement at 125 Hz until the host reports its level.
const DEFAULT_INPUT_PACE_US: u64 = 8_000;

/// Video including repairs. Leave room for audio, tunnel headers and bursts
/// on a 2 Mbit/s link. The congestion controller can still ask for less.
const NARROW_KBPS: f64 = 1_300.0;
/// The much tighter budget is only for the explicit VPN saver menu item.
const SAVER_KBPS: f64 = 24.0;

/// How long to wait for the host before giving up.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Silence after which a running session counts as lost. The host answers
/// pings even while the picture stands still.
const LOST_TIMEOUT: Duration = Duration::from_secs(8);

/// Where the received stream goes.
pub trait Media {
    /// The stream's format: before the first frame, and again whenever the host
    /// goes on with another one.
    fn start(&mut self, codec: Codec) -> Result<()>;
    /// Decode one frame. Returns the size of the picture that came out; a
    /// decoder may well return it later than the frame. With
    /// [`Error::Unsupported`], this side cannot show the format after all, and the
    /// host is asked for a simpler one.
    fn video(&mut self, data: &[u8], pts_us: u64, keyframe: bool) -> Result<Option<Resolution>>;
    /// What plays the sound.
    fn sound(&mut self) -> Option<&mut Sound> {
        None
    }
    /// How to draw the host's mouse pointer from now on, see
    /// [`Quality::own_pointer`]. `None` while it is in the picture.
    fn pointer(&mut self, _pointer: Option<Pointer>) {}
}

/// The picture the user would like. Zero leaves the choice to the host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quality {
    /// Box the picture has to fit in, in pixels.
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    /// Zero uses a per-frame budget on fast links and host tuning elsewhere.
    pub bitrate_kbps: u32,
    /// How much data to take on any way, as long as there is no `bitrate_kbps`.
    /// Without a level that is found out all the time: as much as the network
    /// carries and [`Remote::set_cost`] allows.
    pub level: Option<Level>,
    /// Explicit VPN saver, independent of automatic link detection.
    pub vpn: bool,
    /// This side draws the mouse pointer, so that it follows the mouse at once. The
    /// host leaves it out of the picture, if it knows how to.
    pub own_pointer: bool,
}

impl Quality {
    /// With as much data as `number` says, which is how the menus of the apps keep
    /// that choice: so many Mbit/s, 0 for what the network carries, or below that one
    /// of the levels.
    pub fn taking(self, number: i32) -> Quality {
        Quality {
            bitrate_kbps: number.clamp(0, 200) as u32 * 1000,
            level: match number {
                0.. => None,
                // It was the only one once, and people have chosen it.
                -1 => Some(Level::Saving),
                -2 => Some(Level::Ultra),
                -3 | -6 => Some(Level::Extreme),
                -4 => Some(Level::Balanced),
                ..=-5 => Some(Level::Quality),
            },
            vpn: number == -6,
            ..self
        }
    }

    fn automatic(self) -> bool {
        !self.vpn && self.bitrate_kbps == 0 && self.level.is_none()
    }

    /// Keep the user's original size and rate intact for the return trip.
    fn on_line(self, narrow: bool) -> (Quality, Option<f64>) {
        let (width, height, fps, ceiling) = if self.vpn {
            (640, 360, 8, SAVER_KBPS)
        } else if narrow && self.automatic() {
            (1280, 720, 24, NARROW_KBPS)
        } else {
            return (self, None);
        };
        let wish = Quality {
            width: if self.width == 0 {
                width
            } else {
                self.width.min(width)
            },
            height: if self.height == 0 {
                height
            } else {
                self.height.min(height)
            },
            fps: if self.fps == 0 {
                fps
            } else {
                self.fps.min(fps)
            },
            ..self
        };
        (wish, Some(ceiling))
    }
}

/// A long round trip alone says nothing about capacity. Use packet spacing
/// within pictures, independent of how little video we have asked for.
#[derive(Default)]
struct NarrowLink {
    active: bool,
    since_us: Option<u64>,
}

impl NarrowLink {
    fn observe(&mut self, now: u64, rtt: u64, speed: Option<f64>) {
        if rtt < SLOW_FEEDBACK_US {
            *self = Self::default();
            return;
        }
        // Avoid restarting capture for a single delayed frame or when the
        // estimate hovers near the threshold. Quiet pictures are no evidence.
        let change = speed.is_some_and(|kbps| {
            if self.active {
                kbps >= 4_000.0
            } else {
                kbps <= 2_500.0
            }
        });
        if !change {
            self.since_us = None;
        } else if now - *self.since_us.get_or_insert(now) >= 500_000 {
            self.active = !self.active;
            self.since_us = None;
        }
    }
}

/// What the data costs that this device takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cost {
    /// Nothing, as far as anybody knows.
    #[default]
    Nothing,
    /// There is only so much of it: mobile data, or the hotspot of a phone.
    Counted,
    /// The user has told the device to save what it can.
    Precious,
}

impl Cost {
    /// The other way round for those who can only say a number: 0, 1 or more.
    pub fn from_number(number: i32) -> Cost {
        match number {
            ..=0 => Cost::Nothing,
            1 => Cost::Counted,
            2.. => Cost::Precious,
        }
    }

    /// The best level that it is worth.
    fn best(self) -> Level {
        match self {
            Cost::Nothing => Level::Quality,
            Cost::Counted => Level::Ultra,
            Cost::Precious => Level::Extreme,
        }
    }
}

/// Minimum time between movement packets. On a long path, batch movement at
/// up to 50 Hz. Keys, clicks and button transitions bypass the wait.
fn input_pace(level: Option<Level>, rtt_us: u64) -> u64 {
    if rtt_us >= SLOW_FEEDBACK_US {
        return match level {
            Some(Level::Extreme) => 50_000,
            Some(Level::Ultra) => 33_000,
            _ => 20_000,
        };
    }
    match level {
        Some(Level::Ultra) => 16_000,
        Some(Level::Extreme) => 33_000,
        Some(Level::Saving) => 4_000,
        _ => 0,
    }
}

/// What a line is trusted with at `level` until it has shown what it carries, in
/// kbit/s.
fn first_kbps(level: Level) -> f64 {
    match level {
        Level::Ultra => 1_500.0,
        Level::Extreme => 800.0,
        _ => f64::INFINITY,
    }
}

/// How a running session is doing, measured over the last second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Health {
    pub fps: u32,
    /// Video as it came in.
    pub kbps: u32,
    pub codec: Option<Codec>,
    /// The format that this side was to show and could not.
    pub refused: Option<Codec>,
    pub rtt_us: u64,
    /// How long nothing at all has come from the host.
    pub silent: Duration,
    /// Frames that never arrived, since the session began.
    pub lost: u64,
    /// What the host says it sends; `None` from hosts that do not say.
    pub sent: Option<Quality>,
    /// The most video the network carries, in kbit/s, while that is less than
    /// the host would send.
    pub limit_kbps: Option<u32>,
    /// The Wi-Fi radio keeps leaving the router's channel, see [`Line::hops`].
    pub hops: bool,
    /// The fast-link budget is active without a network limit.
    pub fine: bool,
    /// How much data the host makes do with, and whether it found that out by
    /// itself. `None` from hosts that know no levels, and with a chosen data rate.
    pub level: Option<(Level, bool)>,
}

#[derive(Default)]
struct Desk {
    wish: Quality,
    cost: Cost,
    /// The best one this side can show.
    codec: Codec,
    /// One of the two was changed and the host does not know it yet.
    changed: bool,
    health: Health,
}

/// Reads the state of a running session and changes its quality from any
/// thread.
#[derive(Clone)]
pub struct Remote {
    desk: Arc<Mutex<Desk>>,
    waker: Waker,
}

fn lock(desk: &Mutex<Desk>) -> MutexGuard<'_, Desk> {
    desk.lock().unwrap_or_else(|e| e.into_inner())
}

impl Remote {
    pub fn set_quality(&self, quality: Quality) {
        {
            let mut desk = lock(&self.desk);
            desk.changed |= desk.wish != quality;
            desk.wish = quality;
        }
        self.waker.wake();
    }

    /// The device goes online in another way now, with data that is worth this much.
    pub fn set_cost(&self, cost: Cost) {
        {
            let mut desk = lock(&self.desk);
            if desk.cost == cost {
                return;
            }
            desk.cost = cost;
            desk.changed = true;
        }
        self.waker.wake();
    }

    /// Have the host send `codec` or, if it cannot, an earlier one.
    pub fn set_codec(&self, codec: Codec) {
        {
            let mut desk = lock(&self.desk);
            desk.changed |= desk.codec != codec;
            desk.codec = codec;
            desk.health.refused = None;
        }
        self.waker.wake();
    }

    pub fn health(&self) -> Health {
        lock(&self.desk).health
    }
}

/// Counters for one receive run.
#[derive(Debug, Default)]
pub struct Summary {
    pub frames: u64,
    pub keyframes: u64,
    pub decoded: u64,
    pub decode_errors: u64,
    /// Frames that could not be shown because one before them was lost.
    pub skipped: u64,
    pub lost: u64,
    pub audio_packets: u64,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub rtt_us: u64,
    /// The host ended the session, not this side.
    pub ended_by_host: bool,
    /// It did so because another client has taken over.
    pub taken_over: bool,
}

/// A connection to one host.
pub struct Session {
    transport: Transport,
    outbox: Outbox,
    desk: Arc<Mutex<Desk>>,
    line: Line,
    narrow: NarrowLink,
    /// A first estimate for the startup limit, before any pings have returned.
    handshake_us: u64,
    /// Whether the host answered as quickly as over a cable.
    quick: bool,
    /// Whether it does so on the way that is in use now. Then the data costs
    /// nothing, even if the device goes online with a phone.
    near: bool,
    /// When the way changed last, until it is clear whether that one is quick.
    moved: Option<Instant>,
    /// It is not the way any more that it began with.
    strayed: bool,
    /// Automatic fast-link rate, if requested.
    fine: Option<u32>,
    /// The number of the last [`Thrift`] message in either direction.
    asked: u16,
    told: Option<u16>,
}

/// While a keyframe is needed, it is asked for this often at least.
const ASK_AGAIN: Duration = Duration::from_millis(200);

/// It takes that long to be sure of a new way.
const SETTLED: Duration = Duration::from_secs(3);

/// How to go to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Knock {
    /// Wait that long for an answer.
    pub timeout: Duration,
    /// If another client is connected, take over from it instead of leaving with
    /// [`Error::Busy`]. Only a host that has said so knows how to.
    pub take: bool,
}

impl Default for Knock {
    fn default() -> Knock {
        Knock {
            timeout: CONNECT_TIMEOUT,
            take: false,
        }
    }
}

impl Session {
    /// Open the socket and, with a key, run the encrypted handshake. The host
    /// sends `codec` or, if it cannot, an earlier one: H.264 above all.
    pub fn connect(
        host: SocketAddr,
        codec: Codec,
        key: Option<&str>,
        knock: Knock,
    ) -> Result<Session> {
        Session::connect_any(host, &[], codec, key, knock)
    }

    /// The same for a host that has other addresses as well. They are for later,
    /// when the first one can no longer be reached.
    pub fn connect_any(
        host: SocketAddr,
        others: &[SocketAddr],
        codec: Codec,
        key: Option<&str>,
        knock: Knock,
    ) -> Result<Session> {
        let config = TransportConfig::default();
        let mut stages = Stages::with_bitrate(20_000);
        stages.fec_decoder = Box::new(SrFecDecoder);
        let open = |way| {
            let ends = [&[host], others].concat();
            let find = move || ends.iter().flat_map(|&end| route::ways(end)).collect();
            Ways::open(way, &config, Box::new(find))
        };
        let mut quick = false;
        let mut handshake_us = 0;
        let ways = if let Some(key) = key {
            let mut shake = |way: Way| {
                let ways = open(way)?;
                let start = Instant::now();
                let keys = sr_crypto::client_handshake(&ways, key, knock.take, knock.timeout)?;
                handshake_us = start.elapsed().as_micros() as u64;
                Ok::<_, Error>((ways, keys))
            };
            let way;
            (way, quick) = route::quickest(host);
            let special = way.interface.is_some();
            let tried = shake(way);
            // Somebody else may have this address there.
            let again = tried.as_ref().is_err_and(|e| !e.is_busy()) && special;
            quick &= !again;
            let (ways, keys) = if again {
                shake(route::usual(host))
            } else {
                tried
            }?;
            keys.install(&mut stages);
            ways
        } else {
            open(route::usual(host))?
        };
        let mut outbox = Outbox::default();
        outbox.set_pace(DEFAULT_INPUT_PACE_US);
        Ok(Session {
            transport: Transport::from_ways(ways, config, stages)?,
            outbox,
            desk: Arc::new(Mutex::new(Desk {
                codec,
                // Even without a wish, to learn what the host sends.
                changed: true,
                ..Desk::default()
            })),
            line: Line::default(),
            narrow: NarrowLink::default(),
            handshake_us,
            quick,
            near: quick,
            moved: None,
            strayed: false,
            fine: None,
            asked: 0,
            told: None,
        })
    }

    /// Access to the session while [`Session::run`] is busy with it.
    pub fn remote(&self) -> Remote {
        Remote {
            desk: Arc::clone(&self.desk),
            waker: self.waker(),
        }
    }

    /// Wakes [`Session::run`] so new input goes out without delay.
    pub fn waker(&self) -> Waker {
        self.transport.waker()
    }

    fn now_us(&self) -> u64 {
        self.transport.now_us()
    }

    fn send_control(&mut self, message: &ControlMessage) {
        let mut buf = [0u8; 64];
        if let Ok(n) = message.encode(&mut buf) {
            let now = self.now_us();
            let _ = self.transport.sender().send_control(now, &buf[..n]);
        }
    }

    /// Tell the host about a new wish, if there is one.
    fn send_wish(&mut self) {
        let (wish, codec, cost) = {
            let mut desk = lock(&self.desk);
            if !std::mem::take(&mut desk.changed) {
                return;
            }
            (
                desk.wish.on_line(self.narrow.active).0,
                desk.codec,
                desk.cost,
            )
        };
        let cost = if self.near { Cost::Nothing } else { cost };
        let fine = self.quick && wish.automatic() && !self.narrow.active && cost == Cost::Nothing;
        self.fine = fine.then(|| fine::kbps(wish.fps));
        let bitrate_kbps = self.fine.unwrap_or(wish.bitrate_kbps);
        log::info!(
            "asking for {codec}, {bitrate_kbps} kbit/s at {} fps, data costs {cost:?}, {wish:?}",
            wish.fps
        );
        if bitrate_kbps > 0 {
            self.set_level(None);
        }
        // Before the rest, for that is what makes the host start.
        self.asked = self.asked.wrapping_add(1);
        self.send_control(&ControlMessage::Thrift(Thrift {
            number: self.asked,
            level: wish.level.unwrap_or(cost.best()),
            automatic: wish.level.is_none(),
        }));
        self.send_control(&ControlMessage::StreamStart(StreamConfig {
            codec: codec as u8,
            width: wish.width,
            height: wish.height,
            fps: wish.fps,
            bitrate_kbps,
            cursor_mode: if wish.own_pointer { POINTER_APART } else { 0 },
            audio: true,
            display_id: 0,
        }));
    }

    /// The host is at this level now.
    fn set_level(&mut self, level: Option<(Level, bool)>) {
        let before = std::mem::replace(&mut lock(&self.desk).health.level, level);
        if before != level {
            log::info!("level: {level:?}");
        }
    }

    /// The host says which level it is at. The latest message counts.
    fn take_level(&mut self, thrift: Thrift) {
        let newer = |last: u16| thrift.number.wrapping_sub(last) as i16 > 0;
        if !self.told.is_none_or(newer) {
            return;
        }
        self.told = Some(thrift.number);
        let chosen = self.fine.is_some() || lock(&self.desk).wish.bitrate_kbps > 0;
        self.set_level((!chosen).then_some((thrift.level, thrift.automatic)));
    }

    /// This side cannot show `codec` after all, so it is to be a `simpler` one.
    fn refuse(&mut self, codec: Codec, simpler: Codec) {
        let mut desk = lock(&self.desk);
        desk.health.refused = Some(codec);
        desk.codec = simpler;
        desk.changed = true;
    }

    /// Look at how the packets came in and tell the host what that means.
    fn watch_line(&mut self) {
        let was_narrow = self.narrow.active;
        let mut since = 0;
        if let Some(m) = self.transport.take_move() {
            let ms = |us: u64| us as f64 / 1000.0;
            log::info!(
                "way to the host: {} instead of {}, round trip {:.1} ms, after {:.0} ms of silence",
                m.to,
                m.from,
                ms(m.rtt_us),
                ms(m.silent_us)
            );
            self.line.new_way(m.rtt_us);
            self.narrow = NarrowLink::default();
            since = m.at_us;
            self.moved = Some(Instant::now());
            self.strayed = true;
        }
        for packet in self
            .transport
            .take_feedback()
            .iter()
            .filter(|p| p.arrival_us >= since)
        {
            self.line.packet(packet);
        }
        let (now, mut rtt) = (self.transport.now_us(), self.transport.least_rtt_us());
        if !self.strayed && self.transport.answered_us() == 0 {
            rtt = rtt.max(self.handshake_us);
        }
        let speed = self.line.speed_kbps(now);
        self.narrow
            .observe(now, rtt, speed.or_else(|| self.line.queued_kbps(now)));
        let (most, wish, cost, cap) = {
            let mut desk = lock(&self.desk);
            desk.changed |= was_narrow != self.narrow.active && desk.wish.automatic();
            let (wish, cap) = desk.wish.on_line(self.narrow.active);
            let level = desk.health.level.map(|l| l.0);
            let waiting = level.is_none() && self.fine.is_none() && desk.wish.bitrate_kbps == 0;
            let pace = if wish.vpn {
                100_000
            } else {
                input_pace(level, rtt)
            };
            self.outbox.set_pace(if waiting {
                pace.max(DEFAULT_INPUT_PACE_US)
            } else {
                pace
            });
            let sent = desk.health.sent;
            (sent.map_or(0, |s| s.bitrate_kbps), wish, desk.cost, cap)
        };
        let best = if self.near { Cost::Nothing } else { cost }.best();
        self.line.begin_with(match wish.bitrate_kbps {
            0 => first_kbps(wish.level.unwrap_or(best)),
            _ => f64::INFINITY,
        });
        // The way that it began with has been tried out. A busy PC may take longer to
        // answer later on, that does not matter there.
        let quick = !self.strayed || rtt <= fine::QUICK_US.into();
        if self.moved.is_some_and(|at| at.elapsed() >= SETTLED) {
            self.moved = None;
            if self.near != quick {
                // Somebody has plugged in a cable, which is worth a short break. Or it
                // is gone, and then the data may cost something.
                self.near = quick;
                self.quick |= quick;
                lock(&self.desk).changed = true;
            }
        }
        let before = self.line.ceiling();
        let ceiling = cap.or_else(|| {
            self.fine
                .and_then(|asked| fine::ceiling(asked, quick, speed, before))
        });
        if ceiling != before {
            log::info!("no more than {ceiling:.0?} kbit/s, pictures come in at {speed:.0?} kbit/s");
            self.line.keep_below(ceiling);
        }
        if let Some(network) = self.line.news(now, rtt, most) {
            log::debug!("line: {network:?}");
            {
                let health = &mut lock(&self.desk).health;
                health.limit_kbps = self.line.limit();
                health.hops = self.line.hops();
            }
            // Twice, because every moment counts and any packet can get lost. The
            // host goes by the number.
            for _ in 0..2 {
                self.send_control(&ControlMessage::Network(network));
            }
        }
    }

    /// Ask for a keyframe. A host that knows which frame was `lost` can tell
    /// whether it has already sent one since.
    fn ask_for_keyframe(&mut self, lost: Option<u32>) {
        log::debug!("asking for a keyframe, lost picture: {lost:?}");
        self.send_control(&match lost {
            Some(frame) => ControlMessage::FrameLost {
                first_frame: frame,
                last_frame: frame,
            },
            None => ControlMessage::KeyframeRequest { stream_id: 0 },
        });
    }

    /// Send the input that the host may not have yet, or a sign of life.
    fn send_input(&mut self) {
        let now = self.now_us();
        let (number, parts) = self.outbox.packet(now);
        if let Err(e) = self.transport.sender().send_input(now, number, &parts) {
            log::warn!("input not sent: {e}");
        }
        if self.outbox.asks(now) {
            self.transport.sender().ask(now);
        }
    }

    /// Receive until `stop` is set, `duration` passes or the host ends the
    /// session. Input arriving on `input` is sent to the host; the stream goes
    /// to `media`.
    pub fn run(
        mut self,
        duration: Option<Duration>,
        stop: &AtomicBool,
        input: Option<&Receiver<InputEvent>>,
        media: &mut dyn Media,
    ) -> Result<Summary> {
        let mut codec = None;
        let mut summary = Summary::default();
        let start = Instant::now();
        let mut need_keyframe = true;
        let mut last_request: Option<Instant> = None;
        // The last frame that never came, if that is what a keyframe is for.
        let mut lost = None;
        let mut pointers = Pointers::default();
        let mut last_send = Instant::now();
        // The sound does not wait for the pictures.
        let heard = Arc::new(AtomicU64::new(0));
        if let Some(mut listener) = media.sound().map(|sound| sound.listener()) {
            let heard = Arc::clone(&heard);
            self.transport.listen(Box::new(move |seq, data| {
                heard.fetch_add(1, Ordering::Relaxed);
                listener(seq, data);
            }));
        }
        // Start of the current second, with the counters as they were then.
        let mut second = (Instant::now(), 0, 0);

        'session: loop {
            // Not before the answer can be here, nor while it is coming in.
            let patience = ASK_AGAIN.max(Duration::from_micros(self.transport.rtt_us() * 3 / 2));
            if need_keyframe
                && last_request.is_none_or(|t| t.elapsed() >= patience)
                && self.transport.keyframe_silence() >= ASK_AGAIN
            {
                // Also what wakes a host that waits for its first packet.
                // Give the host one chance to coalesce a loss report. If the
                // replacement also disappears, even an old host must refresh.
                self.ask_for_keyframe(lost.take());
                last_request = Some(Instant::now());
            }
            // After that request: a host that is still waiting for a client
            // takes the first packet as a knock at the door. The wish comes last,
            // for that is what makes it start.
            self.watch_line();
            self.send_wish();

            let elapsed = second.0.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let per_second = |n: u64| (n as f64 / elapsed.as_secs_f64()).round() as u32;
                let mut desk = lock(&self.desk);
                desk.health.fps = per_second(summary.frames - second.1);
                desk.health.kbps = per_second((summary.bytes - second.2) / 125);
                desk.health.rtt_us = self.transport.rtt_us();
                desk.health.silent = self.transport.silence();
                desk.health.lost = summary.lost;
                let all = self.line.ceiling().is_none() && self.line.limit().is_none();
                desk.health.fine = self.fine.is_some() && all;
                second = (Instant::now(), summary.frames, summary.bytes);
                drop(desk);
                if let Some(sound) = media.sound() {
                    sound.check();
                }
            }

            self.outbox.answered(self.transport.answered_us());
            let now = self.now_us();
            let fresh = self
                .outbox
                .collect(input.map(|rx| rx.try_iter()).into_iter().flatten(), now);
            if !fresh.is_empty() {
                for events in fresh {
                    self.outbox.add(events);
                    self.send_input();
                }
                last_send = Instant::now();
            } else if self.outbox.is_due(now) || last_send.elapsed() >= Duration::from_secs(1) {
                self.send_input();
                last_send = Instant::now();
            }

            if stop.load(Ordering::Acquire) || duration.is_some_and(|d| start.elapsed() >= d) {
                break;
            }
            let now = self.now_us();
            let _ = self.transport.sender().poll(now);

            // Woken by the receive thread or new input; the timeout only paces
            // the keepalive and input that goes out later.
            let rest = self.outbox.rest(now).map(|us| us.max(1_000));
            let wait = rest.unwrap_or(50_000).min(50_000);
            for event in self.transport.wait_events(Duration::from_micros(wait)) {
                match event {
                    TransportEvent::VideoFrame(frame) => {
                        summary.frames += 1;
                        summary.keyframes += u64::from(frame.keyframe);
                        summary.bytes += frame.data.len() as u64;
                        // Without its predecessor a frame only shows garbage.
                        if need_keyframe && !frame.keyframe {
                            summary.skipped += 1;
                            continue;
                        }
                        let before = codec;
                        if frame.keyframe {
                            codec = Some(Codec::of_keyframe(&frame.data).unwrap_or_default());
                        }
                        // It takes the host a moment to go on with another one.
                        if codec.is_some() && codec == lock(&self.desk).health.refused {
                            summary.skipped += 1;
                            continue;
                        }
                        let mut shown = Ok(None);
                        if let Some(now) = codec.filter(|_| codec != before) {
                            log::info!("video: {now}");
                            lock(&self.desk).health.codec = codec;
                            shown = match media.start(now) {
                                Err(e) if now.simpler().is_none() || !e.is_unsupported() => {
                                    return Err(e)
                                }
                                started => started.map(|()| None),
                            };
                        }
                        if shown.is_ok() {
                            shown = media.video(&frame.data, frame.pts_us, frame.keyframe);
                        }
                        if let (Err(e), Some(codec)) = (&shown, codec) {
                            if let Some(simpler) = codec.simpler().filter(|_| e.is_unsupported()) {
                                log::warn!("{codec} does not work here, {simpler} instead: {e}");
                                self.refuse(codec, simpler);
                                need_keyframe = false;
                                lost = None;
                                continue;
                            }
                        }
                        match shown {
                            Ok(picture) => {
                                need_keyframe = false;
                                lost = None;
                                if let Some(size) = picture {
                                    summary.decoded += 1;
                                    summary.width = size.width;
                                    summary.height = size.height;
                                }
                            }
                            Err(e) => {
                                if summary.decode_errors == 0 {
                                    log::warn!("decode: {e}");
                                }
                                summary.decode_errors += 1;
                                need_keyframe = true;
                                lost = None;
                            }
                        }
                    }
                    TransportEvent::FrameLost(frame) => {
                        summary.lost += 1;
                        need_keyframe = true;
                        lost = Some(frame.frame_id);
                    }
                    TransportEvent::Control(data) => {
                        let new_pointer = match ControlMessage::decode(&data) {
                            Ok(
                                ControlMessage::StreamStop { reason }
                                | ControlMessage::Goodbye { reason },
                            ) => {
                                summary.taken_over = reason == STOP_TAKEN_OVER;
                                let why = if summary.taken_over {
                                    ": taken over"
                                } else {
                                    ""
                                };
                                log::info!("host ended the session{why}");
                                summary.ended_by_host = true;
                                break 'session;
                            }
                            Ok(ControlMessage::StreamStart(c)) => {
                                let sent = Quality {
                                    width: c.width,
                                    height: c.height,
                                    fps: c.fps,
                                    bitrate_kbps: c.bitrate_kbps,
                                    own_pointer: c.cursor_mode == POINTER_APART,
                                    ..Quality::default()
                                };
                                let before = lock(&self.desk).health.sent.replace(sent);
                                pointers.set_apart(sent.own_pointer);
                                // The host says it more than once.
                                let new = before != Some(sent);
                                if new {
                                    log::info!("host sends {sent:?}");
                                }
                                new
                            }
                            Ok(ControlMessage::Thrift(thrift)) => {
                                self.take_level(thrift);
                                false
                            }
                            Ok(ControlMessage::Pointer(pointer)) => pointers.changed(pointer),
                            Ok(ControlMessage::PointerShape(part)) => pointers.shape(part),
                            _ => false,
                        };
                        if let Some(look) = pointers.look().filter(|_| new_pointer) {
                            media.pointer(look);
                        }
                    }
                    TransportEvent::PeerClosed => {
                        return Err(Error::closed("the host ended without a goodbye"));
                    }
                    _ => {}
                }
            }
            let silence = self.transport.silence();
            if silence >= CONNECT_TIMEOUT && silence >= start.elapsed() {
                return Err(Error::Timeout);
            }
            if silence >= session_timeout(LOST_TIMEOUT, self.transport.rtt_us()) {
                return Err(Error::closed("no more packets from the host"));
            }
        }

        summary.audio_packets = heard.load(Ordering::Relaxed);
        summary.rtt_us = self.transport.stats().rtt_us;
        self.close();
        Ok(summary)
    }

    /// End the session and tell the host, which would otherwise wait for a
    /// while before it accepts the next client.
    pub fn close(mut self) {
        // Nobody waits for an answer any more, so repeat it in case one is lost.
        for _ in 0..3 {
            self.send_control(&ControlMessage::StreamStop { reason: 0 });
            std::thread::sleep(Duration::from_millis(20));
        }
        self.transport.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menus_keep_a_rate_or_a_level_as_one_number() {
        let taken = |number| {
            let quality = Quality::default().taking(number);
            (quality.bitrate_kbps, quality.level)
        };
        assert_eq!(taken(0), (0, None));
        assert_eq!(taken(20), (20_000, None));
        assert_eq!(taken(-1), (0, Some(Level::Saving)));
        let mut levels: Vec<_> = (-5..0).filter_map(|number| taken(number).1).collect();
        levels.sort();
        assert_eq!(levels, Level::ALL);
        // From a newer version of the app, or nonsense.
        assert_eq!(taken(i32::MIN), (0, Some(Level::Quality)));
        assert_eq!(taken(i32::MAX), (200_000, None));
    }

    #[test]
    fn a_slow_round_trip_needs_capacity_evidence_before_resizing() {
        let mut link = NarrowLink::default();
        let mut observe = |now, speed| {
            link.observe(now, 100_000, speed);
            link.active
        };
        assert!(!observe(0, Some(20_000.0)));
        assert!(!observe(600_000, Some(2_000.0)));
        assert!(!observe(750_000, None));
        assert!(!observe(1_200_000, Some(2_000.0)));
        assert!(observe(1_700_000, Some(2_000.0)));
        assert!(observe(2_400_000, Some(3_000.0)));
        assert!(observe(3_000_000, None));
        assert!(observe(3_500_000, Some(8_000.0)));
        assert!(!observe(4_000_000, Some(8_000.0)));
    }

    #[test]
    fn a_narrow_line_keeps_manual_choices_and_never_enlarges_the_picture() {
        let original = Quality {
            width: 1920,
            height: 1080,
            fps: 60,
            own_pointer: true,
            ..Quality::default()
        };
        let (limited, cap) = original.on_line(true);
        assert_eq!(
            (limited.width, limited.height, limited.fps),
            (1280, 720, 24)
        );
        assert!(limited.automatic() && limited.own_pointer);
        assert_eq!(cap, Some(NARROW_KBPS));
        assert_eq!(original.on_line(false), (original, None));
        let small = Quality {
            width: 800,
            height: 450,
            fps: 15,
            ..original
        };
        assert_eq!(small.on_line(true).0, small);
        for choice in [-5, -4, -3, -2, -1, 5] {
            let manual = original.taking(choice);
            assert_eq!(manual.on_line(true), (manual, None));
        }
        let saver = original.taking(-6);
        let (low, cap) = saver.on_line(false);
        assert_eq!((low.width, low.height, low.fps), (640, 360, 8));
        assert_eq!(cap, Some(SAVER_KBPS));
        assert_eq!(saver.on_line(true), (low, cap));
        assert_eq!(saver.taking(0), original);
    }

    #[test]
    fn a_long_round_trip_limits_movement_even_at_full_quality() {
        assert_eq!(input_pace(Some(Level::Quality), 2_000), 0);
        assert_eq!(input_pace(Some(Level::Quality), 100_000), 20_000);
        assert_eq!(input_pace(None, 100_000), 20_000);
        assert_eq!(input_pace(Some(Level::Ultra), 100_000), 33_000);
        assert_eq!(input_pace(Some(Level::Extreme), 100_000), 50_000);
    }

    #[test]
    fn where_data_is_dear_there_is_less_of_it_at_best() {
        let best = [0, 1, 2].map(|number| Cost::from_number(number).best());
        assert_eq!(best, [Level::Quality, Level::Ultra, Level::Extreme]);
    }
}
