//! Session orchestration: daemon idle loop and `--test-pattern` loopback.

use std::cell::Cell;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sr_audio::{OpusEncoder, ToneCapturer};
use sr_core::{
    AudioConfig, CaptureConfig, CursorMode, EncoderConfig, Error, InputInjector, Level,
    PixelFormat, Result, DEFAULT_KEYFRAME_INTERVAL_MS,
};
use sr_crypto::SessionKeys;
use sr_proto::control::{
    ControlMessage, Network, StreamConfig, Thrift, POINTER_APART, STOP_PLAIN, STOP_TAKEN_OVER,
};
use sr_transport::config::session_timeout;
use sr_transport::{parity_share, Lane, MovingPeer};

use crate::adaptive::{AdaptiveConfig, AdaptiveQuality, FeedbackSample, QualityCommand};
use crate::audio::{spawn_audio, AudioHandle};
use crate::config::Config;
use crate::door::{Door, Knock};
use crate::ffmpeg::{DataRate, FfmpegStream};
use crate::level::{allowance, Chooser, Shape};
use crate::metrics::{self, CpuMeter};
use crate::pattern::{PatternCapturer, PatternEncoder};
use crate::pipeline::{spawn_pipeline, EncControl, NullLink, PipelineConfig, PipelineHandle};
use crate::platform;
use crate::pointer::Follower;
use crate::resolution::{ResolutionPolicy, ResolutionPolicyConfig};
use crate::state::{self, Action, Event, SessionState};
use crate::stats::{format_stats, Stats};
use crate::status::{self, Phase};
use crate::transport::{EventHandler, SharedTransport, TransportLink};
use crate::tuning::{tuned, Congestion, Wish, LONG_GOP_SECONDS};

static STOP: AtomicBool = AtomicBool::new(false);

/// Global stop flag set by the signal handlers (SIGINT / SIGTERM on Unix).
pub fn stop_flag() -> &'static AtomicBool {
    &STOP
}

#[cfg(unix)]
extern "C" fn handle_signal(_sig: i32) {
    // AtomicBool::store is lock-free and async-signal-safe.
    STOP.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

/// Install SIGINT/SIGTERM handlers that set [`stop_flag`]. No-op on non-Unix.
pub fn install_stop_handlers() {
    #[cfg(windows)]
    crate::windows::keep_console_running();
    #[cfg(unix)]
    unsafe {
        let h = handle_signal as extern "C" fn(i32) as usize;
        signal(2, h); // SIGINT
        signal(15, h); // SIGTERM
    }
}

fn apply(state: &mut SessionState, event: Event) -> Option<Action> {
    let (next_state, action) = state::next(*state, event)?;
    log::info!(
        "session: {} -> {} ({:?} -> {:?})",
        *state,
        next_state,
        event,
        action
    );
    *state = next_state;
    Some(action)
}

/// Build the pipeline config for `--test-pattern` from the host config.
pub fn pattern_pipeline_config(config: &Config) -> PipelineConfig {
    let fps = config.pattern_fps.min(config.fps).max(1);
    PipelineConfig {
        capture: CaptureConfig {
            display_id: Some(config.display),
            region: None,
            width: config.pattern_width,
            height: config.pattern_height,
            fps,
            cursor: CursorMode::Separate,
            audio: config.audio,
        },
        encoder: EncoderConfig {
            codec: config.codec,
            width: config.pattern_width,
            height: config.pattern_height,
            fps,
            bitrate_kbps: config.bitrate_kbps,
            low_latency: true,
            keyframe_interval_ms: DEFAULT_KEYFRAME_INTERVAL_MS,
            pixel_format: PixelFormat::Bgra8,
            intra_refresh: false,
        },
        keepalive_ms: config.keepalive_ms,
    }
}

/// Build the adaptive-resolution policy for a session from the host config.
/// With `adaptive_resolution = false` the ladder has only the full size, so
/// the policy never changes the resolution.
pub fn resolution_policy_for(config: &Config) -> ResolutionPolicy {
    resolution_policy_for_dims(config, config.pattern_width, config.pattern_height)
}

/// Adaptive-resolution policy for a stream of `base_width` x `base_height`
/// (pattern size or real capture size).
pub fn resolution_policy_for_dims(
    config: &Config,
    base_width: u32,
    base_height: u32,
) -> ResolutionPolicy {
    let mut rcfg = ResolutionPolicyConfig::new(base_width, base_height);
    let base_h = base_height.max(16);
    let min_h = config.min_resolution_height.min(base_h).max(16) & !1;
    let min_w = ((base_width as u64 * min_h as u64 / base_h as u64) as u32).max(16) & !1;
    rcfg.min_height = min_h;
    rcfg.min_width = min_w;
    if !config.adaptive_resolution {
        rcfg.ladder_permille = vec![1000];
    }
    ResolutionPolicy::new(rcfg)
}

/// Apply an adaptive quality command to the pipeline control block and, when
/// the new bitrate/fps no longer fits the current size, request an adaptive
/// resolution change as well.
pub fn apply_quality(
    cmd: &QualityCommand,
    control: &EncControl,
    policy: &mut ResolutionPolicy,
    bitrate_kbps: u32,
    fps: u32,
) {
    if let Some(b) = cmd.bitrate_kbps {
        control.set_bitrate(b);
    }
    if let Some(f) = cmd.fps {
        control.set_fps(f);
    }
    if cmd.keyframe {
        control.request_keyframe();
    }
    if let Some(res) = policy.on_sample(bitrate_kbps, fps) {
        control.set_resolution(res.width, res.height);
    }
}

/// Run one synthetic loopback session with the pattern capturer and test
/// encoder until `stop` is set, the pipeline fails, or (`--stats`) forever.
/// Drives the real state machine: Idle → Pairing → Handshake → Streaming →
/// Teardown → Idle.
pub fn run_loopback(config: &Config, stop: &AtomicBool) -> Result<()> {
    let stats = Arc::new(Stats::new());
    let mut state = SessionState::Idle;
    let (err_tx, err_rx) = sync_channel::<Error>(4);

    // Synthetic pairing + handshake (no client in test-pattern mode).
    apply(&mut state, Event::PairRequest);
    apply(&mut state, Event::PairOk);
    apply(&mut state, Event::HandshakeOk);

    let fps = config.pattern_fps.min(config.fps).max(1);
    let capturer = PatternCapturer::new(
        config.pattern_width,
        config.pattern_height,
        fps,
        config.pattern_static,
    );
    let encoder = PatternEncoder::new();
    let handle = spawn_pipeline(
        Box::new(capturer),
        Box::new(encoder),
        Box::new(NullLink::default()),
        pattern_pipeline_config(config),
        Arc::clone(&stats),
        err_tx,
    )?;

    // Fallback adaptive controller: ceiling equals the CLI bitrate/fps.
    let mut adaptive = AdaptiveQuality::new(
        AdaptiveConfig {
            min_bitrate_kbps: 500.min(config.bitrate_kbps),
            max_bitrate_kbps: config.bitrate_kbps,
            min_fps: 1,
            max_fps: fps,
            ..AdaptiveConfig::default()
        },
        config.bitrate_kbps,
        fps,
    );

    // Adaptive resolution: fit the starting bitrate/fps. If the starting
    // bitrate cannot support the pattern size, the pipeline reconfigures at
    // the selected ladder step before the first encoded frame.
    let mut resolution = resolution_policy_for(config);
    let down_steps = 2u32;
    for _ in 0..down_steps {
        if let Some(res) = resolution.on_sample(config.bitrate_kbps, fps) {
            handle.control().set_resolution(res.width, res.height);
            log::info!("adaptive resolution: {}x{}", res.width, res.height);
            break;
        }
    }

    let start = Instant::now();
    let mut meter = CpuMeter::new();
    let mut last_print = Instant::now();
    let mut fatal: Option<Error> = None;

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        // No receiver feedback exists in loopback; feed a clean sample so the
        // adaptive path (bitrate/fps and resolution policy) stays wired.
        if let Some(cmd) = adaptive.on_feedback(&FeedbackSample::default()) {
            let (b, f) = adaptive.current();
            apply_quality(&cmd, handle.control(), &mut resolution, b, f);
        }
        match err_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(e) => {
                fatal = Some(e);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if config.stats && last_print.elapsed() >= Duration::from_secs(2) {
            last_print = Instant::now();
            let now_us = start.elapsed().as_micros() as u64;
            let snap = stats.snapshot(now_us);
            let lat = stats.latency();
            let cpu = meter.percent();
            let rss = metrics::rss_mb();
            log::info!(
                "{}",
                format_stats(
                    state.as_str(),
                    &snap,
                    &lat,
                    cpu,
                    rss,
                    adaptive.loss_permille()
                )
            );
        }
    }

    if let Some(ref e) = fatal {
        log::error!("pipeline error: {e}");
        apply(&mut state, Event::FatalError);
    } else {
        apply(&mut state, Event::Shutdown);
    }
    handle.shutdown();
    apply(&mut state, Event::TeardownDone);

    if let Some(e) = fatal {
        Err(e)
    } else {
        Ok(())
    }
}

/// A client sends a keepalive every second. Release the session before the
/// viewer gives up on it, including on paths with a longer silence allowance.
const CLIENT_SILENCE_TIMEOUT: Duration = Duration::from_secs(6);

/// A client that nothing has come from for this long is asked for a sign of life, this
/// often, and after that time it is out of reach for now, see [`SharedTransport::hold`].
const DOUBTFUL: Duration = Duration::from_millis(600);
const ASK_EVERY: Duration = Duration::from_millis(100);
const OUT_OF_REACH: Duration = Duration::from_millis(1_000);
/// Back in reach, it gets no more than this in kbit/s until it has said what the line
/// carries now, or for this long.
const CAREFUL_KBPS: u32 = 1_500;
const CAREFUL: Duration = Duration::from_millis(500);

/// One session's running video source.
struct Video {
    /// Keyframe and quality requests. With ffmpeg the session passes on those
    /// for keyframes.
    control: Arc<EncControl>,
    /// Stopped by being dropped.
    ffmpeg: Option<FfmpegStream>,
    pipeline: Option<PipelineHandle>,
    width: u32,
    height: u32,
    fps: u32,
}

impl Video {
    fn shutdown(self) {
        drop(self.ffmpeg);
        if let Some(pipeline) = self.pipeline {
            pipeline.shutdown();
        }
    }
}

/// Start ffmpeg where it provides the video, else our capture + encode pipeline.
/// `limit` in kbit/s is for the first pictures; 0 for none.
fn start_video(
    config: &Config,
    limit: u32,
    link: TransportLink,
    stats: &Arc<Stats>,
    err_tx: SyncSender<Error>,
) -> Result<Video> {
    if let Some(ffmpeg) = platform::ffmpeg_video(config)? {
        let (width, height) = platform::capture_size(config);
        return Ok(Video {
            control: Arc::new(EncControl::new(config.bitrate_kbps, config.fps)),
            ffmpeg: Some(FfmpegStream::spawn(
                &ffmpeg,
                limit,
                config.level.unwrap_or_default(),
                link,
                err_tx,
            )?),
            pipeline: None,
            width,
            height,
            fps: config.fps.max(1),
        });
    }
    let source = platform::video_source(config)?;
    let (width, height) = (source.width, source.height);
    let fps = if source.test_pattern {
        config.pattern_fps.min(config.fps).max(1)
    } else {
        config.fps.max(1)
    };
    let pcfg = PipelineConfig {
        capture: CaptureConfig {
            display_id: Some(config.display),
            region: None,
            width,
            height,
            fps,
            cursor: CursorMode::Separate,
            audio: config.audio,
        },
        encoder: EncoderConfig {
            codec: config.codec,
            width,
            height,
            fps,
            bitrate_kbps: if limit > 0 {
                limit
            } else {
                config.bitrate_kbps
            },
            low_latency: true,
            keyframe_interval_ms: if !source.test_pattern && source.encoder.caps().forced_keyframes
            {
                LONG_GOP_SECONDS * 1000
            } else {
                DEFAULT_KEYFRAME_INTERVAL_MS
            },
            pixel_format: if source.test_pattern {
                PixelFormat::Bgra8
            } else {
                PixelFormat::Nv12
            },
            intra_refresh: false,
        },
        keepalive_ms: config.keepalive_ms,
    };
    let pipeline = spawn_pipeline(
        source.capturer,
        source.encoder,
        Box::new(link),
        pcfg,
        Arc::clone(stats),
        err_tx,
    )?;
    Ok(Video {
        control: Arc::clone(pipeline.control()),
        ffmpeg: None,
        pipeline: Some(pipeline),
        width,
        height,
        fps,
    })
}

/// What the video keeps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    /// What the network carries of its data rate, in kbit/s.
    kbps: u32,
    /// How much of that it makes use of.
    level: Level,
    /// What that level allows at the moment, see [`Chooser::most`].
    most: u32,
}

/// The video of a session and what keeps its bitrate within the network's
/// limits.
struct Stream {
    /// The host's settings, adapted to the client's wish.
    config: Config,
    video: Video,
    errors: Receiver<Error>,
    resolution: ResolutionPolicy,
    congestion: Congestion,
    started: Instant,
    /// What it keeps to at the moment.
    bounds: Bounds,
    /// Since when the client should know what it gets, if it has not been told a
    /// second time.
    announced: Cell<Option<Instant>>,
}

/// By then no older message is on its way any more.
const REMIND_AFTER: Duration = Duration::from_secs(1);

/// How long a stream stays as it is before it is interrupted to have it better.
const STAY_TIME: Duration = Duration::from_secs(20);

/// Whether a stream that has run for some time with one bitrate should be
/// interrupted to go on with the next one.
fn worth_a_restart(kbps: u32, next: u32, most: u32, running: Duration) -> bool {
    if next < kbps {
        return next < kbps / 10 * 8;
    }
    // Stock FFmpeg cannot lift a temporary queue-draining rate in place.
    // Recover sooner only for a large increase within the cautious budget.
    if next <= CAREFUL_KBPS && next >= kbps.saturating_mul(2) {
        return running >= SETTLE_TIME;
    }
    running >= STAY_TIME && (next >= kbps / 2 * 3 || next == most)
}

impl Stream {
    /// Start with at most `limit` kbit/s; 0 for no limit but that of `config`.
    fn start(
        mut config: Config,
        limit: u32,
        shared: &SharedTransport,
        stats: &Arc<Stats>,
    ) -> Result<Stream> {
        let (err_tx, errors) = sync_channel::<Error>(4);
        let usual = config.bitrate_kbps;
        let limit = if limit < usual { limit } else { 0 };
        // Stock FFmpeg cannot follow a live limit. On a narrow path give it
        // the smaller budget before it encodes the first, largest picture.
        if (1..=CAREFUL_KBPS).contains(&limit)
            && config.ffmpeg_args.is_none()
            && config
                .ffmpeg_setup
                .as_ref()
                .is_some_and(|s| !s.takes_limits(config.codec))
        {
            config.bitrate_kbps = limit;
        }
        let link = TransportLink::new(shared.clone());
        let video = start_video(&config, limit, link, stats, err_tx)?;
        let starting = if limit > 0 && video.ffmpeg.as_ref().is_none_or(FfmpegStream::takes_limits)
        {
            limit
        } else {
            config.bitrate_kbps
        };
        config.bitrate_kbps = usual;
        log::info!(
            "video: {}x{} at {} fps, {} kbit/s",
            video.width,
            video.height,
            video.fps,
            starting
        );
        let now = Instant::now();
        let mut stream = Stream {
            resolution: resolution_policy_for_dims(&config, video.width, video.height),
            congestion: Congestion::new(config.bitrate_kbps, now),
            started: now,
            bounds: Bounds {
                kbps: starting,
                level: config.level.unwrap_or_default(),
                most: 0,
            },
            config,
            video,
            errors,
            announced: Cell::new(None),
        };
        if stream.video.ffmpeg.is_none() {
            stream.bounds.level = Level::Balanced;
        }
        stream.fit_resolution(stream.bounds.kbps);
        Ok(stream)
    }

    /// Make the picture as large as `bitrate_kbps` allows. ffmpeg streams at
    /// one size only.
    fn fit_resolution(&mut self, bitrate_kbps: u32) {
        if self.video.ffmpeg.is_some() {
            return;
        }
        // More than the policy waits for in either direction.
        for _ in 0..8 {
            if let Some(res) = self.resolution.on_sample(bitrate_kbps, self.video.fps) {
                self.video.control.set_resolution(res.width, res.height);
                return;
            }
        }
    }

    fn size(&self) -> sr_core::Resolution {
        if self.video.ffmpeg.is_some() {
            sr_core::Resolution::new(self.video.width, self.video.height)
        } else {
            self.resolution.current()
        }
    }

    /// For the host's own window.
    fn show(&self, size: sr_core::Resolution) {
        let (fps, kbps) = if self.is_leveled() {
            let (shape, level) = (self.shape(), self.bounds.level);
            let most = Some(shape.most(level)).filter(|&most| most > 0);
            (shape.paced(level), most.unwrap_or(u32::MAX))
        } else {
            (self.video.fps, u32::MAX)
        };
        let kbps = kbps.min(self.bounds.kbps);
        status::update(|s| s.video = Some((size.width, size.height, fps, kbps)));
    }

    /// What its pictures are made of.
    fn shape(&self) -> Shape {
        Shape {
            width: self.video.width,
            height: self.video.height,
            fps: self.video.fps,
            codec: self.config.codec,
        }
    }

    /// Whether the level means anything. A chosen data rate says it all.
    fn is_leveled(&self) -> bool {
        !self.config.bitrate_chosen && self.config.ffmpeg_args.is_none()
    }

    fn level(&self) -> Option<Level> {
        self.is_leveled().then_some(self.bounds.level)
    }

    /// How many pictures a second there may be.
    fn fps(&self) -> u32 {
        match self.level() {
            Some(level) if self.takes_levels() => self.shape().paced(level),
            _ => self.video.fps,
        }
    }

    /// Whether another level takes no interruption, so that it is worth trying one.
    fn takes_levels(&self) -> bool {
        let ffmpeg = self.video.ffmpeg.as_ref();
        self.is_leveled() && ffmpeg.is_some_and(FfmpegStream::takes_levels)
    }

    /// Tell the client what it gets.
    fn announce(&self, shared: &SharedTransport) {
        self.tell(shared);
        self.announced.set(Some(Instant::now()));
    }

    /// Tell it once more after a while, because messages can overtake each other,
    /// and when it may have `missed` something.
    fn remind(&self, shared: &SharedTransport, missed: bool) {
        if missed
            || self
                .announced
                .get()
                .is_some_and(|at| at.elapsed() >= REMIND_AFTER)
        {
            self.announced.set(None);
            self.tell(shared);
        }
    }

    fn tell(&self, shared: &SharedTransport) {
        let size = self.size();
        self.show(size);
        let short = |v: u32| v.min(u32::from(u16::MAX)) as u16;
        shared.send_control(&ControlMessage::StreamStart(StreamConfig {
            codec: self.config.codec as u8,
            width: short(size.width),
            height: short(size.height),
            fps: self.video.fps.min(255) as u8,
            bitrate_kbps: self.congestion.current(),
            cursor_mode: if self.config.pointer_apart {
                POINTER_APART
            } else {
                0
            },
            audio: self.config.audio,
            display_id: self.config.display.min(255) as u8,
        }));
    }

    /// Whether the pictures of `config` would be different ones.
    fn differs_from(&self, config: &Config) -> bool {
        let key = |c: &Config| {
            let size = (c.size, c.native, c.adaptive_resolution);
            (
                c.codec,
                size,
                c.fps,
                c.bitrate_kbps,
                c.bitrate_chosen,
                c.pointer_apart,
            )
        };
        key(&self.config) != key(config)
    }

    /// What it may take when the network carries `limit`, in kbit/s. Zero stands
    /// for no limit.
    fn within(&self, limit: u32) -> u32 {
        let most = self.config.bitrate_kbps;
        if limit == 0 {
            most
        } else {
            limit.min(most)
        }
    }

    /// Whether it can go on with less without an interruption.
    fn takes_limits(&self) -> bool {
        self.video
            .ffmpeg
            .as_ref()
            .is_none_or(FfmpegStream::takes_limits)
    }

    /// Go on within `to`, without an interruption if possible.
    fn keep_to(mut self, to: Bounds, shared: &SharedTransport, stats: &Arc<Stats>) -> Result<Self> {
        let (usual, size, before) = (self.config.bitrate_kbps, self.size(), self.bounds);
        let same_level = to.level == before.level;
        match &self.video.ffmpeg {
            None => {
                let rate = DataRate {
                    kbps: usual,
                    spend: !self.is_leveled(),
                    level: to.level,
                };
                let control = &self.video.control;
                control.set_bitrate(to.kbps.min(rate.at_level(self.video.fps).kbps));
                control.set_fps(rate.paced(self.video.fps));
                self.fit_resolution(to.kbps);
                self.bounds = to;
            }
            Some(ffmpeg) if ffmpeg.takes_levels() || (ffmpeg.takes_limits() && same_level) => {
                let limits = [Some(to.kbps).filter(|&kbps| kbps < usual), Some(to.most)];
                let limit = limits.into_iter().flatten().filter(|&kbps| kbps > 0).min();
                ffmpeg.steer(limit.unwrap_or(0), to.level);
                self.bounds = to;
            }
            // Arguments the user wrote stay as they are.
            Some(_) if self.config.ffmpeg_args.is_some() => return Ok(self),
            Some(ffmpeg) => {
                let running = self.started.elapsed();
                if same_level && !worth_a_restart(before.kbps, to.kbps, usual, running) {
                    return Ok(self);
                }
                let mut settings = self.config.clone();
                settings.level = Some(to.level);
                if !ffmpeg.takes_limits() {
                    // A tighter ceiling must not turn automatic CQ/CRF into a
                    // request for higher quality when restarting a stock encoder.
                    settings.bitrate_kbps = to.kbps;
                }
                let congestion = self.congestion.clone();
                self = self.restart(settings, shared, stats)?;
                // The bitrate to return to is still the one before.
                self.config.bitrate_kbps = usual;
                self.congestion = congestion;
            }
        }
        if self.bounds.kbps != before.kbps {
            log::info!("network: video now at {} kbit/s at most", self.bounds.kbps);
        }
        if self.size() == size {
            self.show(size);
        } else {
            self.announce(shared);
        }
        Ok(self)
    }

    /// Go on with `config`, or as before if that does not work.
    fn restart(self, config: Config, shared: &SharedTransport, stats: &Arc<Stats>) -> Result<Self> {
        let limit = if self.takes_limits() && self.bounds.kbps < self.config.bitrate_kbps {
            self.bounds.kbps
        } else {
            0
        };
        let before = self.config;
        self.video.shutdown();
        Stream::start(config, limit, shared, stats).or_else(|e| {
            log::warn!("new video settings do not work: {e}");
            Stream::start(before, limit, shared, stats)
        })
    }
}

/// Protect the stream as `network` demands.
fn obey(network: &Network, shared: &SharedTransport) {
    shared.guard_against(network.loss_permille);
    shared.limit_sound(network.limit_kbps);
}

/// What `network` leaves for `fps` pictures a second at `level`, in kbit/s: the parity
/// has to fit in as well. 0 without a limit.
fn left_for_video(network: &Network, fps: u32, level: Option<Level>) -> u32 {
    let (limit, loss) = (network.limit_kbps, network.loss_permille);
    let sparing = level.is_some_and(|l| allowance(l).sparing);
    (f64::from(limit) * (1.0 - parity_share(limit, fps, loss, sparing))) as u32
}

/// Reduce sound and packet headers as soon as the path is narrow, even while
/// the video level is still settling. Older clients need 10 ms packets.
fn sound_budget(level: Level, long_packets: bool, limit_kbps: u32) -> (u32, u8) {
    if long_packets && (1..=64).contains(&limit_kbps) {
        return (12, 60);
    }
    let level = if (1..=2_000).contains(&limit_kbps) {
        level.max(Level::Ultra)
    } else {
        level
    };
    let a = allowance(level);
    (a.sound_kbps, if long_packets { a.sound_ms } else { 10 })
}

fn keep_rest_to(
    level: Option<Level>,
    long_packets: bool,
    network: Option<Network>,
    shared: &SharedTransport,
) {
    let level = level.unwrap_or(Level::Quality);
    let (kbps, ms) = sound_budget(level, long_packets, network.map_or(0, |n| n.limit_kbps));
    shared.bound_sound(kbps, ms);
    shared.be_sparing(allowance(level).sparing);
}

/// Keeps the client informed about the level.
#[derive(Debug, Default)]
struct LevelNews {
    number: u16,
    /// What it was told last.
    said: Option<(Level, bool)>,
    /// When that was, if it has not been told a second time.
    at: Option<Instant>,
}

impl LevelNews {
    /// Tell the client the `level` and whether it was found out, if it does not know
    /// that yet or may have `missed` it.
    fn tell(&mut self, level: Option<(Level, bool)>, missed: bool, shared: &SharedTransport) {
        let new = level != self.said;
        // Messages can overtake each other.
        let again = self.at.is_some_and(|at| at.elapsed() >= REMIND_AFTER);
        if !(new || missed || again) {
            return;
        }
        self.said = level;
        self.at = new.then(Instant::now);
        if let Some((level, automatic)) = level {
            self.number = self.number.wrapping_add(1);
            shared.send_control(&ControlMessage::Thrift(Thrift {
                number: self.number,
                level,
                automatic,
            }));
        }
    }
}

/// How long a session waits for the client to say what it would like. Clients
/// that never do get the host's own settings.
const WISH_TIMEOUT: Duration = Duration::from_millis(250);
/// The client asks for keyframes while a stream starts; that is no loss.
const SETTLE_TIME: Duration = Duration::from_secs(3);

/// Run one streaming session over a real `sr-transport` connection.
///
/// The video goes out through a [`TransportLink`]; this loop drains transport
/// events, injects client input through `injector`, applies the client's
/// wishes and keyframe requests, lowers the bitrate while frames keep getting
/// lost, and ends on client stop/goodbye/peer close, a fatal video error or
/// `stop`.
pub fn run_transport_session(
    transport: sr_transport::Transport,
    injector: Box<dyn InputInjector>,
    config: &Config,
    stop: &AtomicBool,
) -> Result<()> {
    let over = || stop.load(Ordering::Acquire).then_some(STOP_PLAIN);
    run_session(transport, injector, config, &over)
}

/// The same, until `over` gives a reason for the client why this is the end.
fn run_session(
    transport: sr_transport::Transport,
    injector: Box<dyn InputInjector>,
    config: &Config,
    over: &dyn Fn() -> Option<u8>,
) -> Result<()> {
    let stats = Arc::new(Stats::new());
    let mut state = SessionState::Idle;
    // The daemon only hands over clients that know the key.
    apply(&mut state, Event::TrustedConnect);
    apply(&mut state, Event::HandshakeOk);

    let shared = SharedTransport::new(transport);
    let mut handler = EventHandler::new();
    let mut injector = injector;
    let start = Instant::now();
    let idle = EncControl::new(config.bitrate_kbps, config.fps);
    let mut wish = None;
    while wish.is_none() && start.elapsed() < WISH_TIMEOUT && over().is_none() {
        for event in shared.poll_events() {
            handler.handle(event, &mut *injector, &idle);
        }
        if handler.signals().stop.is_some() {
            break;
        }
        wish = handler.take_wish();
        if wish.is_none() {
            shared.wait(Duration::from_millis(20));
        }
    }

    let mut settings = tuned(config, &wish.unwrap_or_default());
    let shape = Shape {
        width: platform::capture_size(&settings).0,
        height: platform::capture_size(&settings).1,
        fps: settings.fps,
        codec: settings.codec,
    };
    let asked = handler.take_thrift();
    let mut chooser = Chooser::new(config.level, asked, true, shape, Instant::now());
    settings.level = Some(chooser.level());
    let mut level_news = LevelNews::default();
    // What the client says about the network. Older ones say nothing: with them,
    // lost frames are the only sign that it is too much for it.
    let mut network = handler.take_network();
    let limit = network.map_or(0, |n| {
        obey(&n, &shared);
        left_for_video(&n, shape.paced(chooser.level()), Some(chooser.level()))
    });
    let mut stream = match Stream::start(settings, limit, &shared, &stats) {
        Ok(stream) => stream,
        Err(e) => {
            // Otherwise the client waits for a picture that never comes.
            shared.farewell(STOP_PLAIN);
            shared.shutdown();
            return Err(e);
        }
    };
    stream.announce(&shared);
    let mut pointer = Follower::new(handler.hand());
    pointer.adapt(&stream.config, &shared);
    keep_rest_to(stream.level(), chooser.is_asked(), network, &shared);
    let audio = if config.audio {
        start_session_audio(&shared, config, &stats)
    } else {
        None
    };

    let mut meter = CpuMeter::new();
    let mut last_print = Instant::now();
    let mut fatal: Option<Error> = None;
    // When the client was asked for a sign of life last, and whether it is out of reach.
    let (mut asked_at, mut held) = (Instant::now(), false);
    // When it came back, until it says what the line carries.
    let mut resumed: Option<Instant> = None;
    let mut requests_seen = handler.signals().keyframe_requests;
    let (mut looked, mut sent) = (Instant::now(), shared.video_sent());
    let mut used_kbps = u32::MAX;
    // What the level allows, looked at once a second.
    let mut most = 0;
    // The level in the host's own window.
    let mut shown = None;
    let mut given_up = shared.given_up();
    // Whether the client is still there, and why the session ends all the same.
    let mut there = true;
    let mut reason = STOP_PLAIN;

    loop {
        if let Some(why) = over() {
            reason = why;
            break;
        }
        match stream.errors.try_recv() {
            Ok(e) => {
                let mut own = tuned(config, &Wish::default());
                own.level = Some(chooser.level());
                if !stream.differs_from(&own) {
                    fatal = Some(e);
                    break;
                }
                // Too much for this encoder, perhaps.
                log::warn!("{e}: going on without the client's wishes");
                stream = match stream.restart(own, &shared, &stats) {
                    Ok(stream) => stream,
                    Err(e) => return give_up(e, &shared, audio),
                };
                stream.announce(&shared);
                pointer.adapt(&stream.config, &shared);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        for event in shared.poll_events() {
            handler.handle(event, &mut *injector, &stream.video.control);
            if handler.signals().stop.is_some() {
                break;
            }
        }
        if handler.signals().stop.is_some() {
            there = false;
            break;
        }

        // Pongs and acknowledgements are handled on the receive thread and
        // never turn into input or control events.
        let silence = shared.silence();
        if silence >= CLIENT_SILENCE_TIMEOUT
            && silence >= session_timeout(CLIENT_SILENCE_TIMEOUT, shared.rtt_us())
        {
            log::info!("client went silent: ending session");
            there = false;
            break;
        }
        if silence >= DOUBTFUL && asked_at.elapsed() >= ASK_EVERY {
            asked_at = Instant::now();
            shared.ask();
        }
        let mut back = false;
        if (silence >= OUT_OF_REACH) != held {
            held = !held;
            shared.hold(held);
            if held {
                log::info!("client out of reach: nothing is sent until it is back");
            } else {
                back = true;
                stream.video.control.request_keyframe();
                chooser.resume();
                resumed = Some(Instant::now());
            }
        }

        let mut next = None;
        if let Some(wish) = handler.take_wish() {
            let mut settings = tuned(config, &wish);
            settings.level = Some(chooser.level());
            if stream.differs_from(&settings) {
                next = Some(settings);
            } else {
                stream.announce(&shared);
            }
        }
        // It asks again and again until it gets the keyframe, which may well be
        // on its way.
        if handler
            .take_lost()
            .is_some_and(|frame| !shared.keyframe_in_flight(frame))
        {
            stream.video.control.request_keyframe();
        }
        if let Some(ffmpeg) = &stream.video.ffmpeg {
            // It begins with one, and until that is there, the client asks again and
            // again. Each of them is by far larger than any other picture.
            let needless = !ffmpeg.has_begun() || shared.keyframe_is_news();
            if stream.video.control.take_keyframe() && (back || !needless) {
                ffmpeg.request_keyframe();
            }
        }
        // The client asks for a keyframe when a frame is lost for good.
        let requests = handler.signals().keyframe_requests;
        if requests != requests_seen {
            requests_seen = requests;
            if network.is_none() && stream.started.elapsed() >= SETTLE_TIME {
                stream.congestion.on_loss(Instant::now());
            }
        }
        let look = looked.elapsed() >= Duration::from_secs(1);
        let (mut used, mut missed) = (None, false);
        if look {
            looked = Instant::now();
            let now = shared.video_sent();
            let (pictures, bytes) = (now.0.wrapping_sub(sent.0), now.1 - sent.1);
            sent = now;
            if pictures > 0 {
                // As if there were as many pictures as there may be: that is
                // what a limit applies to.
                let each = bytes / 125 / u64::from(pictures);
                used_kbps = (each * u64::from(stream.fps())) as u32;
                used = Some(used_kbps);
            }
            let before = std::mem::replace(&mut given_up, shared.given_up());
            missed = given_up != before;
            stream.remind(&shared, missed);
        }
        if let Some(settings) = next {
            stream = match stream.restart(settings, &shared, &stats) {
                Ok(stream) => stream,
                Err(e) => return give_up(e, &shared, audio),
            };
            stream.announce(&shared);
            pointer.adapt(&stream.config, &shared);
        }
        if let Some(news) = handler.take_network() {
            obey(&news, &shared);
            network = Some(news);
            resumed = None;
        }
        let _ = stream.congestion.poll(Instant::now(), used_kbps);
        let kbps = stream.within(match network {
            None => stream.congestion.current(),
            // Avoid restarting a stock encoder for the usual startup probe.
            Some(n) if n.number == 0 && n.limit_kbps > CAREFUL_KBPS && !stream.takes_limits() => 0,
            Some(n) => left_for_video(&n, stream.fps(), stream.level()),
        });
        // It may be another line by now, and the first picture is a large one.
        let kbps = match resumed.filter(|at| at.elapsed() < CAREFUL) {
            Some(_) if stream.takes_limits() => kbps.min(CAREFUL_KBPS),
            _ => kbps,
        };
        let now = Instant::now();
        chooser.adapt(stream.takes_levels(), stream.shape(), now);
        if let Some(asked) = handler.take_thrift() {
            chooser.ask(asked, now);
            level_news.said = None; // it waits for an answer
        }
        if look {
            let limited = kbps < stream.config.bitrate_kbps;
            chooser.look(if limited { kbps } else { 0 }, used, now);
        }
        let mut to = Bounds {
            kbps,
            ..stream.bounds
        };
        if stream.is_leveled() {
            if look || chooser.level() != to.level {
                most = chooser.most(now);
            }
            (to.level, to.most) = (chooser.level(), most);
        }
        if to != stream.bounds {
            stream = match stream.keep_to(to, &shared, &stats) {
                Ok(stream) => stream,
                Err(e) => return give_up(e, &shared, audio),
            };
        }
        let level = stream.is_leveled().then(|| chooser.told());
        keep_rest_to(level.map(|l| l.0), chooser.is_asked(), network, &shared);
        if level != shown {
            shown = level;
            status::update(|s| s.level = level);
        }
        level_news.tell(level.filter(|_| chooser.is_asked()), missed, &shared);

        // While the picture stands still, nobody else repeats what got lost.
        shared.poll();
        // Received-packet records are drained so the queue never fills.
        let _ = shared.take_feedback();

        if config.stats && last_print.elapsed() >= Duration::from_secs(2) {
            last_print = Instant::now();
            let now_us = start.elapsed().as_micros() as u64;
            let snap = stats.snapshot(now_us);
            let lat = stats.latency();
            log::info!(
                "{}",
                format_stats(
                    state.as_str(),
                    &snap,
                    &lat,
                    meter.percent(),
                    metrics::rss_mb(),
                    0
                )
            );
        }
        // Input goes on at once; the rest above can wait that long.
        shared.wait(Duration::from_millis(20));
    }

    if let Some(ref e) = fatal {
        log::error!("pipeline error: {e}");
        apply(&mut state, Event::FatalError);
    } else {
        if let Some(reason) = handler.signals().stop {
            log::info!("transport session ended: {reason:?}");
        }
        apply(&mut state, Event::StreamStop);
    }
    log::info!(
        "input events applied: {}",
        handler.signals().inputs_injected
    );
    if there {
        // Before all that takes its time: another client may be waiting.
        shared.farewell(reason);
    }
    drop(pointer);
    stream.video.shutdown();
    if let Some(audio) = audio {
        audio.stop();
    }
    if !there {
        shared.send_stop(STOP_PLAIN);
    }
    shared.shutdown();
    apply(&mut state, Event::TeardownDone);

    match fatal {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// End a session whose video cannot go on.
fn give_up(e: Error, shared: &SharedTransport, audio: Option<AudioHandle>) -> Result<()> {
    if let Some(audio) = audio {
        audio.stop();
    }
    shared.farewell(STOP_PLAIN);
    shared.shutdown();
    Err(e)
}

/// Start system audio capture + Opus encode for a session. Returns `None`
/// (with a warning) when audio is unavailable; video keeps streaming.
fn start_session_audio(
    shared: &SharedTransport,
    config: &Config,
    stats: &Arc<Stats>,
) -> Option<AudioHandle> {
    let acfg = AudioConfig::default();
    let encoder = match OpusEncoder::new(&acfg, config.audio_bitrate_kbps as i32 * 1000) {
        Ok(e) => e,
        Err(e) => {
            log::warn!("audio disabled: {e}");
            return None;
        }
    };
    let capturer = match platform::default_audio_capturer() {
        _ if config.audio_tone => Box::new(ToneCapturer::default()),
        Ok(c) => c,
        Err(e) => {
            log::warn!("audio disabled: {e}");
            return None;
        }
    };
    match spawn_audio(capturer, encoder, shared.clone(), acfg, Arc::clone(stats)) {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("audio disabled: {e}");
            None
        }
    }
}

/// Like [`run_transport_session`] but uses the platform input injector.
pub fn run_default_transport_session(
    transport: sr_transport::Transport,
    config: &Config,
    stop: &AtomicBool,
) -> Result<()> {
    let injector = platform::default_injector()?;
    run_transport_session(transport, injector, config, stop)
}

/// The socket of a session without encryption, handed to `sr-transport` after the
/// daemon accepted a client. It is connected to the peer, so `send` reaches only
/// that peer and `recv` ignores datagrams from other addresses.
struct AcceptedUdp {
    sock: UdpSocket,
    local: std::net::SocketAddr,
}

impl sr_transport::DatagramSocket for AcceptedUdp {
    fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
        self.sock.send(buf)
    }

    fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.sock.recv(buf)
    }

    fn local_addr(&self) -> Option<std::net::SocketAddr> {
        Some(self.local)
    }
}

/// Run the daemon: advertise mDNS while idle, wait for the first datagram of a
/// client, then run one transport session for that peer. After the session ends
/// the daemon returns to idle and waits for the next client. Stop is checked on
/// a 500 ms socket timeout while idle and inside the session loop.
///
/// With a key, a peer must complete the `sr-crypto` handshake and the session
/// is encrypted. Without one (loopback only) the first datagram is accepted.
///
/// Another client that knows the key may take over from the one who is connected:
/// that session ends, and the next one begins at once.
pub fn run_daemon(config: &Config, stop: &AtomicBool) -> Result<()> {
    run_daemon_with(config, stop, || platform::injector(config))
}

/// Where the generated key is kept, so a client only has to learn it once.
fn key_file() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("APPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library/Application Support")
    } else {
        var("HOME")?.join(".config")
    };
    Some(dir.join("Fernlicht").join("host-key.txt"))
}

/// The stored key, or a new random one that is stored for next time.
fn stored_key(path: &std::path::Path) -> Result<String> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let key = text.trim();
        if sr_crypto::check_key(key).is_ok() {
            return Ok(key.to_string());
        }
    }
    let key = sr_crypto::generate_key()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, key.as_bytes())?;
    Ok(key)
}

/// This machine's address in the local network, if it has one.
pub fn lan_ip() -> Option<std::net::IpAddr> {
    // Connecting a UDP socket only picks the route; nothing is sent.
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:9").ok()?;
    sock.local_addr().ok().map(|a| a.ip())
}

/// The key clients must present: the configured one, none on loopback, else a
/// stored random one so that a network-facing host is never open to anybody.
fn session_key(config: &Config) -> Result<Option<String>> {
    if let Some(key) = &config.key {
        sr_crypto::check_key(key)?;
        return Ok(Some(key.clone()));
    }
    let loopback = config
        .listen
        .to_socket_addrs()
        .is_ok_and(|mut a| a.all(|a| a.ip().is_loopback()));
    if loopback {
        return Ok(None);
    }
    let key = match key_file() {
        Some(path) => stored_key(&path)?,
        None => sr_crypto::generate_key()?,
    };
    let address = lan_ip().map_or_else(|| "?".to_string(), |ip| ip.to_string());
    if crate::logger::is_file() {
        log::info!("address: {address}");
    } else {
        log::info!("connect the client to: {address}   key: {key}");
    }
    Ok(Some(key))
}

/// Block until a client may start a session (`None` when `stop` is set or
/// [`status::recheck`] was called).
fn accept_client(
    sock: &UdpSocket,
    door: &Door,
    stop: &AtomicBool,
) -> Result<Option<(SocketAddr, Option<SessionKeys>)>> {
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Acquire) && !status::take_recheck() {
        let (n, peer) = match sock.recv_from(&mut buf) {
            Ok(received) => received,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                // No data: an idle wait tick, not a poll loop.
                continue;
            }
            Err(e) => {
                // Windows reports a client that left (ConnectionReset) or an
                // oversized datagram here. Neither may end the host.
                log::debug!("accept: {e}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        log::debug!("accept: datagram of {n} bytes from {peer}");
        match door.knock(&buf[..n], peer, false) {
            Knock::Answer(reply) => {
                let _ = sock.send_to(&reply, peer);
            }
            Knock::Enter(keys) => return Ok(Some((peer, keys))),
            Knock::Nothing => {}
        }
    }
    Ok(None)
}

/// Without it, a download on another device may hold up the stream, but it runs.
fn fast_lane(sock: &UdpSocket, peer: SocketAddr, config: &Config) -> Option<Lane> {
    let tos = crate::transport::host_transport_config(config).tos;
    match Lane::open(sock, peer, tos) {
        Ok(lane) => {
            log::info!("network: the stream is marked as video");
            Some(lane)
        }
        Err(e) => {
            log::warn!("network: the stream is not marked as video: {e}");
            None
        }
    }
}

/// Like [`run_daemon`] but with an injector factory (tests pass a fake).
pub fn run_daemon_with<F>(config: &Config, stop: &AtomicBool, mut make_injector: F) -> Result<()>
where
    F: FnMut() -> Result<Box<dyn InputInjector>>,
{
    let key = session_key(config)?;
    let door = Door::new(key.clone(), &config.host_name);
    let mut bound_logged = false;
    let mut prepared = config.clone();
    if config.wifi_first {
        Lane::prepare();
    }
    #[cfg(windows)]
    let mut busy = None;
    while !stop.load(Ordering::Acquire) {
        // Trying out encoders takes seconds: do it before a client waits.
        if prepared.ffmpeg_setup.is_none() {
            status::update(|s| s.phase = Phase::Preparing);
            let mut problem = String::new();
            match platform::ffmpeg_setup(&prepared) {
                Ok(setup) => prepared.ffmpeg_setup = setup,
                Err(e) => {
                    log::error!("no video for now: {e}");
                    problem = e.to_string();
                }
            }
            status::update(|s| {
                s.encoder = prepared.ffmpeg_setup.as_ref().map(|setup| setup.encoder());
                s.problem = problem;
            });
        }
        let next = door.next();
        // Advertise while idle; dropped (goodbye sent, thread joined) before a
        // session starts and on return.
        let advertiser = next
            .is_none()
            .then(|| crate::discovery::start_advertiser(config));
        let sock = UdpSocket::bind(&config.listen)?;
        let local = sock.local_addr()?;
        if !bound_logged {
            bound_logged = true;
            log::info!("srhost listening on {local} (udp)");
            log::info!("state=idle: waiting for a client");
        }
        let (peer, keys) = if let Some((peer, keys)) = next {
            (peer, Some(keys))
        } else {
            sock.set_read_timeout(Some(Duration::from_millis(500)))?;
            status::update(|s| {
                s.phase = Phase::Waiting;
                s.key = key.clone().unwrap_or_default();
                s.client.clear();
                (s.video, s.level) = (None, None);
            });
            let Some(client) = accept_client(&sock, &door, stop)? else {
                // Told to stop, or to look for encoders again.
                continue;
            };
            client
        };
        drop(advertiser);
        sock.set_read_timeout(Some(Duration::from_millis(
            crate::transport::host_transport_config(config).recv_timeout_ms,
        )))?;
        let socket: Arc<dyn sr_transport::DatagramSocket> = if keys.is_some() {
            let moved = |to: SocketAddr| {
                log::info!("client goes on from {to}");
                status::update(|s| s.client = to.ip().to_string());
            };
            let lane = config
                .wifi_first
                .then(|| fast_lane(&sock, peer, config))
                .flatten();
            let mut socket = MovingPeer::new(sock, peer, Box::new(moved)).door(door.while_busy());
            if let Some(lane) = lane {
                socket = socket.lane(lane);
            }
            Arc::new(socket)
        } else {
            // Nothing but its address says that a packet is from the client.
            sock.connect(peer)?;
            Arc::new(AcceptedUdp { sock, local })
        };
        let mut stages = crate::transport::host_stages(config);
        if let Some(keys) = &keys {
            keys.install(&mut stages);
        }
        let transport = sr_transport::Transport::from_socket(
            socket,
            crate::transport::host_transport_config(config),
            stages,
            None,
        )?;
        let injector = match make_injector() {
            Ok(i) => i,
            Err(e) => {
                log::warn!("session from {peer} rejected: no input injector: {e}");
                continue;
            }
        };
        log::info!("client {peer} connected: starting session");
        status::update(|s| {
            s.phase = Phase::Streaming;
            s.client = peer.ip().to_string();
        });
        #[cfg(windows)]
        busy.get_or_insert_with(crate::windows::Streaming::new);
        let over = || match door.taken() {
            true => Some(STOP_TAKEN_OVER),
            false => stop.load(Ordering::Acquire).then_some(STOP_PLAIN),
        };
        if let Err(e) = run_session(transport, injector, &prepared, &over) {
            log::warn!("session from {peer} ended with error: {e}");
            // Another encoder may work now, for example after a driver update.
            prepared.ffmpeg_setup = None;
        } else if door.taken() {
            log::info!("session from {peer} ended: another client takes over");
            // The display stays as it is meanwhile.
            continue;
        } else {
            log::info!("session from {peer} ended");
        }
        #[cfg(windows)]
        drop(busy.take());
    }
    log::info!("shutdown complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_key_is_kept() {
        let dir = std::env::temp_dir().join(format!("sr-key-test-{}", std::process::id()));
        let path = dir.join("host-key.txt");
        let first = stored_key(&path).expect("create");
        assert_eq!(stored_key(&path).expect("reload"), first);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_stream_is_interrupted_only_for_a_big_difference() {
        let (new, old) = (Duration::from_secs(2), Duration::from_secs(60));
        // Down at once, but not for a little.
        assert!(worth_a_restart(15_000, 6_000, 15_000, new));
        assert!(!worth_a_restart(15_000, 13_000, 15_000, old));
        // Up again after a while, and then all the way.
        assert!(!worth_a_restart(6_000, 15_000, 15_000, new));
        assert!(worth_a_restart(6_000, 9_000, 15_000, old));
        assert!(!worth_a_restart(6_000, 7_000, 15_000, old));
        assert!(worth_a_restart(13_000, 15_000, 15_000, old));
        assert!(!worth_a_restart(280, 1_300, 3_000, new));
        assert!(worth_a_restart(280, 1_300, 3_000, SETTLE_TIME));
        assert!(!worth_a_restart(900, 1_300, 3_000, SETTLE_TIME));
        assert!(!worth_a_restart(280, 3_000, 3_000, SETTLE_TIME));
    }

    #[test]
    fn pattern_pipeline_config_clamps_fps() {
        let cfg = Config {
            pattern_fps: 120,
            fps: 30,
            ..Config::default()
        };
        let p = pattern_pipeline_config(&cfg);
        assert_eq!(p.capture.fps, 30);
        assert_eq!(p.encoder.fps, 30);
        assert_eq!(p.capture.width, cfg.pattern_width);
        assert_eq!(p.encoder.pixel_format, PixelFormat::Bgra8);
        assert_eq!(p.encoder.codec, cfg.codec);
        assert_eq!(p.encoder.bitrate_kbps, cfg.bitrate_kbps);
    }

    #[test]
    fn resolution_policy_respects_config() {
        let mut cfg = Config {
            pattern_width: 1280,
            pattern_height: 720,
            min_resolution_height: 360,
            ..Config::default()
        };
        let p = resolution_policy_for(&cfg);
        assert_eq!(p.current(), sr_core::Resolution::new(1280, 720));
        assert!(p.ladder().len() > 1);
        // Every ladder step keeps the 16:9 aspect within rounding and is even.
        for r in p.ladder() {
            assert!(r.width.is_multiple_of(2));
            assert!(r.height.is_multiple_of(2));
            assert!(r.height >= 360);
        }
        // Disabling adaptive resolution leaves only the full size.
        cfg.adaptive_resolution = false;
        let p = resolution_policy_for(&cfg);
        assert_eq!(p.ladder().len(), 1);
        assert_eq!(p.current(), sr_core::Resolution::new(1280, 720));
        // The minimum height clamps to a larger value when configured.
        cfg.adaptive_resolution = true;
        cfg.min_resolution_height = 540;
        let p = resolution_policy_for(&cfg);
        assert!(p.ladder().iter().all(|r| r.height >= 540));
    }

    #[test]
    fn narrow_links_cut_audio_before_the_video_level_changes() {
        assert_eq!(sound_budget(Level::Balanced, true, 1_500), (64, 20));
        assert_eq!(sound_budget(Level::Quality, false, 2_000), (64, 10));
        assert_eq!(sound_budget(Level::Extreme, true, 800), (32, 40));
        assert_eq!(sound_budget(Level::Balanced, true, 32), (12, 60));
        assert_eq!(sound_budget(Level::Balanced, false, 32), (64, 10));
        assert_eq!(sound_budget(Level::Balanced, true, 0), (512, 10));
        assert_eq!(sound_budget(Level::Saving, true, 4_000), (96, 20));
    }

    #[test]
    fn apply_quality_forwards_commands_and_scales_resolution() {
        let cfg = Config {
            pattern_width: 1280,
            pattern_height: 720,
            ..Config::default()
        };
        let mut policy = resolution_policy_for(&cfg);
        // Force the policy's down-hysteresis threshold.
        let _ = policy.on_sample(400, 60);
        assert_eq!(policy.current(), sr_core::Resolution::new(1280, 720));
        let control = EncControl::new(12_000, 60);
        let cmd = QualityCommand {
            bitrate_kbps: Some(400),
            fps: Some(60),
            keyframe: true,
        };
        apply_quality(&cmd, &control, &mut policy, 400, 60);
        assert_eq!(control.bitrate(), 400);
        assert_eq!(control.fps(), 60);
        assert!(control.take_keyframe());
        let res = control
            .take_resolution()
            .expect("resolution request queued");
        assert_eq!(res, policy.current());
        assert!(res.width < 1280);
        // High bitrate raises the resolution again after up_steps (6) samples.
        let cmd = QualityCommand {
            bitrate_kbps: Some(12_000),
            fps: None,
            keyframe: false,
        };
        for _ in 0..5 {
            apply_quality(&cmd, &control, &mut policy, 12_000, 60);
        }
        assert!(control.take_resolution().is_none());
        apply_quality(&cmd, &control, &mut policy, 12_000, 60);
        let res = control.take_resolution().expect("scales back up");
        assert_eq!(res, sr_core::Resolution::new(1280, 720));
    }

    #[test]
    fn loopback_runs_and_stops_cleanly() {
        let cfg = Config {
            pattern_width: 160,
            pattern_height: 120,
            pattern_fps: 120,
            fps: 120,
            test_pattern: true,
            ..Config::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let t = std::thread::spawn(move || run_loopback(&cfg, &stop2));
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, Ordering::SeqCst);
        assert!(t.join().expect("thread must not panic").is_ok());
    }
}
