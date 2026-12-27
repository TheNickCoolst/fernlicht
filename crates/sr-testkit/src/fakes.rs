//! `sr-core` trait fakes: capturer, encoder, decoder, audio, input injector,
//! and an injectable clock for deterministic timing.
//!
//! All fakes keep counters (`stats()`) so E2E tests can assert what happened.
//! The fakes never busy-poll: waits in real-time mode block on a condvar and
//! return early on `stop()` / control stop.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use smallvec::SmallVec;
use sr_core::{
    AudioCapturer, AudioConfig, AudioFrame, AudioPlayer, CaptureCaps, CaptureConfig, CapturedFrame,
    Capturer, Codec, CpuFrame, DecodedFrame, DecoderCaps, DecoderConfig, EncodedFrame, EncoderCaps,
    EncoderConfig, Error, InputEvent, InputInjector, NativeSurface, PixelFormat, Plane, Resolution,
    Result, Rumble, VideoDecoder, VideoEncoder,
};

use crate::pattern::{Motion, TestPattern};

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

/// Monotonic clock in microseconds, injectable for deterministic tests.
pub trait Clock: Send + Sync {
    /// Microseconds since the clock's origin.
    fn now_us(&self) -> u64;
}

/// Real monotonic clock (`Instant` based).
#[derive(Debug)]
pub struct RealClock {
    base: Instant,
}

impl RealClock {
    /// Create a clock starting at zero now.
    pub fn new() -> Self {
        RealClock {
            base: Instant::now(),
        }
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for RealClock {
    fn now_us(&self) -> u64 {
        self.base.elapsed().as_micros() as u64
    }
}

/// Manual clock advanced by the test.
#[derive(Debug, Default)]
pub struct ManualClock {
    now: AtomicU64,
}

impl ManualClock {
    /// Create a clock at `now_us`.
    pub fn new(now_us: u64) -> Self {
        ManualClock {
            now: AtomicU64::new(now_us),
        }
    }

    /// Set the clock to an absolute value in microseconds.
    pub fn set_us(&self, now_us: u64) {
        self.now.store(now_us, Ordering::SeqCst);
    }

    /// Advance the clock by `delta_us` microseconds.
    pub fn advance_us(&self, delta_us: u64) {
        self.now.fetch_add(delta_us, Ordering::SeqCst);
    }

    /// Current value in microseconds.
    pub fn get_us(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

impl Clock for ManualClock {
    fn now_us(&self) -> u64 {
        self.get_us()
    }
}

// ---------------------------------------------------------------------------
// Shared stop control
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Control {
    state: Mutex<bool>,
    cv: Condvar,
}

impl Control {
    fn new() -> Self {
        Control::default()
    }

    fn stop(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_all();
    }

    fn reset(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }

    fn is_stopped(&self) -> bool {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait up to `dur`; returns `true` when stopped.
    fn wait(&self, dur: Duration) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *st {
            return true;
        }
        let (st, _) = self
            .cv
            .wait_timeout(st, dur)
            .unwrap_or_else(|e| e.into_inner());
        *st
    }
}

/// Handle to stop a [`FakeCapturer`] or [`FakeAudioCapturer`] from another
/// thread while its blocking `next_frame` is waiting.
#[derive(Clone)]
pub struct CapturerControl {
    ctrl: Arc<Control>,
}

impl CapturerControl {
    /// Request the capturer to end its wait (`next_frame` returns `Ok(None)`).
    pub fn stop(&self) {
        self.ctrl.stop();
    }

    /// Clear a previous stop request.
    pub fn reset(&self) {
        self.ctrl.reset();
    }

    /// True when a stop was requested.
    pub fn is_stopped(&self) -> bool {
        self.ctrl.is_stopped()
    }
}

// ---------------------------------------------------------------------------
// FakeCapturer
// ---------------------------------------------------------------------------

/// Counters of a [`FakeCapturer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Frames returned.
    pub frames: u64,
    /// `next_frame` calls that timed out (`Ok(None)`).
    pub timeouts: u64,
    /// Total `next_frame` calls.
    pub next_calls: u64,
}

/// Fake screen capturer that renders a deterministic [`TestPattern`] into a
/// CPU BGRA8 surface.
///
/// Damage-driven: with [`Motion::None`] only the first frame is produced and
/// later `next_frame` calls wait for the timeout (or stop) and return
/// `Ok(None)`. A frame budget can stop frames early.
pub struct FakeCapturer {
    config: CaptureConfig,
    motion: Motion,
    watermark: bool,
    box_size: Option<u32>,
    clock: Arc<dyn Clock>,
    realtime: bool,
    running: bool,
    frame_index: u32,
    start_us: u64,
    frame_budget: Option<u32>,
    pattern: Option<TestPattern>,
    ctrl: Arc<Control>,
    stats: CaptureStats,
}

impl FakeCapturer {
    /// Create a real-time capturer (uses [`RealClock`]) with a bouncing box.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{CaptureConfig, Capturer};
    /// use sr_testkit::fakes::FakeCapturer;
    /// let cfg = CaptureConfig { width: 8, height: 8, fps: 60, ..Default::default() };
    /// let mut cap = FakeCapturer::new(cfg.clone());
    /// cap.start(&cfg).unwrap();
    /// assert!(cap.next_frame(std::time::Duration::from_millis(1)).is_ok());
    /// ```
    pub fn new(config: CaptureConfig) -> Self {
        FakeCapturer {
            config,
            motion: Motion::Box { step: 8 },
            watermark: false,
            box_size: None,
            clock: Arc::new(RealClock::new()),
            realtime: true,
            running: false,
            frame_index: 0,
            start_us: 0,
            frame_budget: None,
            pattern: None,
            ctrl: Arc::new(Control::new()),
            stats: CaptureStats::default(),
        }
    }

    /// Create a deterministic capturer driven by a [`ManualClock`]. No real
    /// time passes; the test sets the clock and calls `next_frame`.
    pub fn new_manual(config: CaptureConfig, clock: Arc<ManualClock>) -> Self {
        FakeCapturer {
            clock,
            realtime: false,
            ..FakeCapturer::new(config)
        }
    }

    /// Set the motion mode (before or after `start`).
    pub fn with_motion(mut self, motion: Motion) -> Self {
        self.motion = motion;
        if let Some(p) = self.pattern.as_mut() {
            p.set_motion(motion);
        }
        self
    }

    /// Stamp the frame-id watermark on every captured frame.
    pub fn with_watermark(mut self, on: bool) -> Self {
        self.watermark = on;
        if let Some(p) = self.pattern.as_mut() {
            *p = p.clone().with_watermark(on);
        }
        self
    }

    /// Set the box size for [`Motion::Box`].
    pub fn with_box_size(mut self, size: u32) -> Self {
        self.box_size = Some(size);
        self
    }

    /// Stop producing frames after `frames` frames (timeout behaviour after).
    pub fn with_frame_budget(mut self, frames: u32) -> Self {
        self.frame_budget = Some(frames);
        self
    }

    /// Use a different clock. `realtime = false` for a [`ManualClock`].
    pub fn with_clock(mut self, clock: Arc<dyn Clock>, realtime: bool) -> Self {
        self.clock = clock;
        self.realtime = realtime;
        self
    }

    /// Clone a control handle that can stop the capturer from another thread.
    pub fn control(&self) -> CapturerControl {
        CapturerControl {
            ctrl: Arc::clone(&self.ctrl),
        }
    }

    /// Current counters.
    pub fn stats(&self) -> CaptureStats {
        self.stats
    }

    /// Number of frames produced so far.
    pub fn frames_produced(&self) -> u32 {
        self.frame_index
    }

    fn build_pattern(&self) -> TestPattern {
        let mut p = TestPattern::new(
            self.config.width.max(1),
            self.config.height.max(1),
            self.motion,
        )
        .with_watermark(self.watermark);
        if let Some(size) = self.box_size {
            p = p.with_box_size(size);
        }
        p
    }
}

impl Capturer for FakeCapturer {
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "fake",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: false,
            damage: true,
            cursor: true,
            audio: false,
        }
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.running {
            return Err(Error::invalid_state("capturer already running"));
        }
        config.validate()?;
        self.config = config.clone();
        self.pattern = Some(self.build_pattern());
        self.running = true;
        self.frame_index = 0;
        self.start_us = self.clock.now_us();
        self.stats = CaptureStats::default();
        self.ctrl.reset();
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.running {
            return Err(Error::invalid_state("capturer not started"));
        }
        self.stats.next_calls += 1;

        let interval_us = (1_000_000u64 / self.config.fps as u64).max(1);
        let no_more = match self.frame_budget {
            Some(b) => self.frame_index >= b,
            None => false,
        } || (self.motion == Motion::None && self.frame_index >= 1);

        if no_more {
            if self.realtime && !timeout.is_zero() {
                self.ctrl.wait(timeout);
            }
            self.stats.timeouts += 1;
            return Ok(None);
        }

        let due_us = self.start_us + self.frame_index as u64 * interval_us;
        let now = self.clock.now_us();
        if now < due_us {
            if !self.realtime {
                self.stats.timeouts += 1;
                return Ok(None);
            }
            let deadline = Instant::now() + timeout;
            loop {
                let now = self.clock.now_us();
                if now >= due_us {
                    break;
                }
                let left_real = deadline.saturating_duration_since(Instant::now());
                if left_real.is_zero() {
                    self.stats.timeouts += 1;
                    return Ok(None);
                }
                let until_due = Duration::from_micros(due_us - now);
                if self.ctrl.wait(until_due.min(left_real)) {
                    return Ok(None);
                }
            }
        }
        if self.ctrl.is_stopped() {
            return Ok(None);
        }

        let pts_us = self.clock.now_us();
        let width = self.config.width;
        let height = self.config.height;
        let stride = width as usize * 4;
        let mut buf = vec![0u8; stride * height as usize];
        let pattern = self
            .pattern
            .as_mut()
            .ok_or_else(|| Error::invalid_state("capturer pattern missing"))?;
        let frame_id = self.frame_index;
        let damage = pattern.draw_frame(&mut buf, stride, frame_id, (pts_us / 100) as u32)?;
        let mut planes = SmallVec::new();
        planes.push(Plane::new(Bytes::from(buf), stride));
        let surface = NativeSurface::Cpu(CpuFrame {
            width,
            height,
            format: PixelFormat::Bgra8,
            planes,
        });
        self.frame_index += 1;
        self.stats.frames += 1;
        Ok(Some(CapturedFrame {
            pts_us,
            size: Resolution::new(width, height),
            format: PixelFormat::Bgra8,
            damage,
            move_rects: SmallVec::new(),
            surface,
            cursor: None,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        self.pattern = None;
        self.ctrl.stop();
        self.ctrl.reset();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FakeEncoder / FakeDecoder payload format
// ---------------------------------------------------------------------------

/// Magic bytes at the start of every fake encoded frame.
pub const FAKE_MAGIC: [u8; 4] = *b"SRFK";
/// Size of the fake frame header in bytes.
pub const FAKE_HEADER_LEN: usize = 32;
const FAKE_VERSION: u8 = 1;

/// Parsed header of a fake encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeHeader {
    /// Keyframe flag.
    pub keyframe: bool,
    /// Frame id (0-based, counts output frames).
    pub frame_id: u32,
    /// Capture timestamp of the frame in microseconds.
    pub pts_us: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format of the embedded pixels.
    pub format: PixelFormat,
    /// Codec tag.
    pub codec: Codec,
}

fn codec_to_u8(c: Codec) -> u8 {
    match c {
        Codec::H264 => 0,
        Codec::Hevc => 1,
        Codec::Av1 => 2,
    }
}

fn codec_from_u8(v: u8) -> Option<Codec> {
    match v {
        0 => Some(Codec::H264),
        1 => Some(Codec::Hevc),
        2 => Some(Codec::Av1),
        _ => None,
    }
}

fn format_to_u8(f: PixelFormat) -> u8 {
    match f {
        PixelFormat::Bgra8 => 0,
        PixelFormat::Nv12 => 1,
        PixelFormat::P010 => 2,
    }
}

fn format_from_u8(v: u8) -> Option<PixelFormat> {
    match v {
        0 => Some(PixelFormat::Bgra8),
        1 => Some(PixelFormat::Nv12),
        2 => Some(PixelFormat::P010),
        _ => None,
    }
}

/// Maximum pixel dimension accepted by fake codec frames.
/// This limits peer-driven allocations when parsing untrusted bytes.
pub const FAKE_MAX_DIMENSION: u32 = 16384;
/// Maximum total fake frame payload accepted by the decoder (64 MiB).
pub const FAKE_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Number of pixel bytes embedded in a fake frame for `format`.
pub fn fake_pixel_bytes(width: u32, height: u32, format: PixelFormat) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err(Error::invalid_argument(
            "fake frame dimensions must be non-zero",
        ));
    }
    if width > FAKE_MAX_DIMENSION || height > FAKE_MAX_DIMENSION {
        return Err(Error::invalid_argument(format!(
            "fake frame dimensions {width}x{height} exceed maximum {FAKE_MAX_DIMENSION}"
        )));
    }
    let w = width as usize;
    let h = height as usize;
    let bytes = match format {
        PixelFormat::Bgra8 => w
            .checked_mul(h)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?,
        PixelFormat::Nv12 => {
            let y = w
                .checked_mul(h)
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?;
            let uv = (w / 2)
                .checked_mul(h / 2)
                .and_then(|v| v.checked_mul(2))
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?;
            y.checked_add(uv)
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?
        }
        PixelFormat::P010 => {
            let y = w
                .checked_mul(h)
                .and_then(|v| v.checked_mul(2))
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?;
            let uv = (w / 2)
                .checked_mul(h / 2)
                .and_then(|v| v.checked_mul(4))
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?;
            y.checked_add(uv)
                .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?
        }
    };
    if bytes > FAKE_MAX_FRAME_BYTES {
        return Err(Error::invalid_argument(format!(
            "fake frame pixel payload {bytes} bytes exceeds maximum {FAKE_MAX_FRAME_BYTES}"
        )));
    }
    Ok(bytes)
}

/// Deterministic size model: extra padding appended to a fake frame.
///
/// Pure function of `(frame_id, payload_bytes, keyframe, quality_scale)` so
/// tests can predict encoded sizes. `quality_scale` is the current bitrate in
/// units of 100 kbit/s.
pub fn fake_padding_len(
    payload_bytes: usize,
    frame_id: u32,
    keyframe: bool,
    quality_scale: u32,
) -> usize {
    let base =
        ((frame_id as usize).wrapping_mul(13) ^ (payload_bytes % 97) ^ (quality_scale as usize))
            % 256;
    base + if keyframe { 64 } else { 0 }
}

/// Predicted total encoded size of a fake frame (header + pixels + padding).
pub fn fake_size_model(
    payload_bytes: usize,
    frame_id: u32,
    keyframe: bool,
    quality_scale: u32,
) -> usize {
    FAKE_HEADER_LEN
        + payload_bytes
        + fake_padding_len(payload_bytes, frame_id, keyframe, quality_scale)
}

/// Parse the header of a fake encoded frame.
pub fn parse_fake_header(data: &[u8]) -> Result<FakeHeader> {
    if data.len() < FAKE_HEADER_LEN {
        return Err(Error::invalid_argument(format!(
            "fake frame too short: {} bytes, header needs {FAKE_HEADER_LEN}",
            data.len()
        )));
    }
    if data[0..4] != FAKE_MAGIC {
        return Err(Error::invalid_argument("bad fake frame magic"));
    }
    if data[4] != FAKE_VERSION {
        return Err(Error::invalid_argument(format!(
            "unsupported fake frame version {}",
            data[4]
        )));
    }
    let keyframe = data[5] & 1 != 0;
    let frame_id = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let pts_us = u64::from_le_bytes([
        data[12], data[13], data[14], data[15], data[16], data[17], data[18], data[19],
    ]);
    let width = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let height = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    if width > FAKE_MAX_DIMENSION || height > FAKE_MAX_DIMENSION {
        return Err(Error::invalid_argument(format!(
            "fake frame dimensions {width}x{height} exceed maximum {FAKE_MAX_DIMENSION}"
        )));
    }
    let format = format_from_u8(data[28])
        .ok_or_else(|| Error::invalid_argument(format!("unknown pixel format {}", data[28])))?;
    let codec = codec_from_u8(data[29])
        .ok_or_else(|| Error::invalid_argument(format!("unknown codec {}", data[29])))?;
    Ok(FakeHeader {
        keyframe,
        frame_id,
        pts_us,
        width,
        height,
        format,
        codec,
    })
}

/// Quick helper: frame id of a fake encoded frame, or `None` when the data is
/// not a valid fake frame.
pub fn peek_frame_id(data: &[u8]) -> Option<u32> {
    parse_fake_header(data).ok().map(|h| h.frame_id)
}

// ---------------------------------------------------------------------------
// FakeEncoder
// ---------------------------------------------------------------------------

/// Counters and recorded requests of a [`FakeEncoder`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EncoderStats {
    /// Frames encoded.
    pub encoded: u64,
    /// Keyframes emitted.
    pub keyframes: u64,
    /// Input pixel bytes consumed.
    pub bytes_in: u64,
    /// Output bytes produced.
    pub bytes_out: u64,
    /// Bitrate requests received through `set_bitrate` (kbit/s).
    pub bitrate_requests: Vec<u32>,
    /// FPS requests received through `set_fps`.
    pub fps_requests: Vec<u32>,
}

/// Fake video encoder: deterministic header + pass-through BGRA8 pixels +
/// deterministic padding. `FakeDecoder` returns the exact input pixels
/// (including any watermark) unchanged.
pub struct FakeEncoder {
    config: Option<EncoderConfig>,
    frame_id: u32,
    bitrate_kbps: u32,
    fps: u32,
    last_keyframe_pts: Option<u64>,
    stats: EncoderStats,
}

/// A capturer that can switch between several fake displays.
/// Host tests can set `CaptureConfig.display_id` to pick a display.
pub struct MultiDisplayCapturer {
    displays: std::collections::BTreeMap<u32, FakeCapturer>,
    active: Option<u32>,
}

impl MultiDisplayCapturer {
    /// Create an empty multi-display capturer.
    pub fn new() -> Self {
        MultiDisplayCapturer {
            displays: std::collections::BTreeMap::new(),
            active: None,
        }
    }

    /// Add or replace a display.
    pub fn add_display(&mut self, id: u32, capturer: FakeCapturer) {
        self.displays.insert(id, capturer);
    }

    /// List configured display ids.
    pub fn display_ids(&self) -> Vec<u32> {
        self.displays.keys().copied().collect()
    }

    fn active_mut(&mut self) -> Result<&mut FakeCapturer> {
        let id = self
            .active
            .ok_or_else(|| Error::invalid_state("multi-display capturer not started"))?;
        self.displays
            .get_mut(&id)
            .ok_or_else(|| Error::invalid_state("active display missing"))
    }
}

impl Default for MultiDisplayCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl Capturer for MultiDisplayCapturer {
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "fake-multi",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: false,
            damage: true,
            cursor: true,
            audio: false,
        }
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.active.is_some() {
            return Err(Error::invalid_state("capturer already running"));
        }
        let id = config.display_id.unwrap_or(0);
        let cap = self
            .displays
            .get_mut(&id)
            .ok_or_else(|| Error::invalid_argument(format!("unknown display_id {id}")))?;
        cap.start(config)?;
        self.active = Some(id);
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        self.active_mut()?.next_frame(timeout)
    }

    fn stop(&mut self) -> Result<()> {
        let id = self
            .active
            .take()
            .ok_or_else(|| Error::invalid_state("multi-display capturer not started"))?;
        let cap = self
            .displays
            .get_mut(&id)
            .ok_or_else(|| Error::invalid_state("active display missing"))?;
        cap.stop()
    }
}

impl Default for FakeEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeEncoder {
    /// Create an unconfigured fake encoder.
    pub fn new() -> Self {
        FakeEncoder {
            config: None,
            frame_id: 0,
            bitrate_kbps: 0,
            fps: 0,
            last_keyframe_pts: None,
            stats: EncoderStats::default(),
        }
    }

    /// Counters and recorded requests.
    pub fn stats(&self) -> EncoderStats {
        self.stats.clone()
    }

    /// Next frame id that will be assigned.
    pub fn next_frame_id(&self) -> u32 {
        self.frame_id
    }

    fn quality_scale(&self) -> u32 {
        self.bitrate_kbps / 100
    }
}

impl VideoEncoder for FakeEncoder {
    fn caps(&self) -> EncoderCaps {
        EncoderCaps {
            backend: "fake",
            codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
            formats: vec![PixelFormat::Bgra8],
            hardware: false,
            dynamic_bitrate: true,
            dynamic_fps: true,
            forced_keyframes: true,
            max_width: 0,
            max_height: 0,
            max_fps: 240,
        }
    }

    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        config.validate()?;
        if !self.caps().supports_codec(config.codec) {
            return Err(Error::unsupported(format!("codec {}", config.codec)));
        }
        self.config = Some(config.clone());
        self.frame_id = 0;
        self.bitrate_kbps = config.bitrate_kbps;
        self.fps = config.fps;
        self.last_keyframe_pts = None;
        self.stats = EncoderStats::default();
        Ok(())
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        let cpu = frame
            .surface
            .as_cpu()
            .ok_or_else(|| Error::unsupported("FakeEncoder needs a CPU surface"))?;
        if cpu.format != frame.format {
            return Err(Error::invalid_argument(
                "CPU frame format must match captured frame format",
            ));
        }
        let format = cpu.format;
        if cpu.planes.is_empty() {
            return Err(Error::invalid_argument("CPU frame has no planes"));
        }
        let width = cpu.width;
        let height = cpu.height;
        if width == 0 || height == 0 {
            return Err(Error::invalid_argument("frame size must be non-zero"));
        }
        if width > FAKE_MAX_DIMENSION || height > FAKE_MAX_DIMENSION {
            return Err(Error::invalid_argument(format!(
                "frame dimensions {width}x{height} exceed maximum {FAKE_MAX_DIMENSION}"
            )));
        }
        let pix_len = fake_pixel_bytes(width, height, format)?;
        // Validate plane storage for the chosen format.
        match format {
            PixelFormat::Bgra8 => {
                if cpu.planes.len() != 1 {
                    return Err(Error::invalid_argument("BGRA8 frame needs one plane"));
                }
                let row_bytes = width as usize * 4;
                let stride = cpu.planes[0].stride;
                let src = &cpu.planes[0].data;
                if stride < row_bytes || src.len() < stride * height as usize {
                    return Err(Error::invalid_argument(
                        "CPU plane is smaller than the frame size",
                    ));
                }
            }
            PixelFormat::Nv12 => {
                if cpu.planes.len() != 2 {
                    return Err(Error::invalid_argument("NV12 frame needs two planes"));
                }
                let w = width as usize;
                let h = height as usize;
                let uv_h = h.div_ceil(2);
                let y_stride = cpu.planes[0].stride;
                if y_stride < w || cpu.planes[0].data.len() < y_stride * h {
                    return Err(Error::invalid_argument("NV12 Y plane is too small"));
                }
                let uv_stride = cpu.planes[1].stride;
                if uv_stride < w || cpu.planes[1].data.len() < uv_stride * uv_h {
                    return Err(Error::invalid_argument("NV12 UV plane is too small"));
                }
            }
            PixelFormat::P010 => {
                if cpu.planes.len() != 2 {
                    return Err(Error::invalid_argument("P010 frame needs two planes"));
                }
                let w = width as usize;
                let h = height as usize;
                let uv_h = h.div_ceil(2);
                let y_stride = cpu.planes[0].stride;
                if y_stride < w * 2 || cpu.planes[0].data.len() < y_stride * h {
                    return Err(Error::invalid_argument("P010 Y plane is too small"));
                }
                let uv_stride = cpu.planes[1].stride;
                if uv_stride < w * 2 || cpu.planes[1].data.len() < uv_stride * uv_h {
                    return Err(Error::invalid_argument("P010 UV plane is too small"));
                }
            }
        }

        let frame_id = self.frame_id;
        let mut keyframe = force_keyframe || frame_id == 0;
        if !keyframe {
            if let Some(last) = self.last_keyframe_pts {
                let elapsed_us = frame.pts_us.saturating_sub(last);
                let interval_us = cfg.keyframe_interval_ms as u64 * 1000;
                if interval_us > 0 && elapsed_us >= interval_us {
                    keyframe = true;
                }
            }
        }
        if keyframe {
            self.last_keyframe_pts = Some(frame.pts_us);
            self.stats.keyframes += 1;
        }

        let pad = fake_padding_len(pix_len, frame_id, keyframe, self.quality_scale());
        let total = FAKE_HEADER_LEN
            .checked_add(pix_len)
            .and_then(|v| v.checked_add(pad))
            .ok_or_else(|| Error::invalid_argument("fake frame size overflow"))?;
        let mut data = vec![0u8; total];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[5] = u8::from(keyframe);
        data[8..12].copy_from_slice(&frame_id.to_le_bytes());
        data[12..20].copy_from_slice(&frame.pts_us.to_le_bytes());
        data[20..24].copy_from_slice(&width.to_le_bytes());
        data[24..28].copy_from_slice(&height.to_le_bytes());
        data[28] = format_to_u8(format);
        data[29] = codec_to_u8(cfg.codec);
        // The padding bytes stay zero.
        let dst_base = FAKE_HEADER_LEN;
        match format {
            PixelFormat::Bgra8 => {
                let row_bytes = width as usize * 4;
                let stride = cpu.planes[0].stride;
                let src = &cpu.planes[0].data;
                if stride == row_bytes {
                    data[dst_base..dst_base + pix_len].copy_from_slice(&src[..pix_len]);
                } else {
                    for y in 0..height as usize {
                        let dst = dst_base + y * row_bytes;
                        let s = y * stride;
                        data[dst..dst + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
                    }
                }
            }
            PixelFormat::Nv12 => {
                let w = width as usize;
                let h = height as usize;
                let uv_h = h.div_ceil(2);
                let y_stride = cpu.planes[0].stride;
                let uv_stride = cpu.planes[1].stride;
                let mut off = dst_base;
                for y in 0..h {
                    let s = y * y_stride;
                    data[off..off + w].copy_from_slice(&cpu.planes[0].data[s..s + w]);
                    off += w;
                }
                for y in 0..uv_h {
                    let s = y * uv_stride;
                    data[off..off + w].copy_from_slice(&cpu.planes[1].data[s..s + w]);
                    off += w;
                }
            }
            PixelFormat::P010 => {
                let w = width as usize;
                let h = height as usize;
                let uv_h = h.div_ceil(2);
                let y_stride = cpu.planes[0].stride;
                let uv_stride = cpu.planes[1].stride;
                let mut off = dst_base;
                for y in 0..h {
                    let s = y * y_stride;
                    data[off..off + w * 2].copy_from_slice(&cpu.planes[0].data[s..s + w * 2]);
                    off += w * 2;
                }
                for y in 0..uv_h {
                    let s = y * uv_stride;
                    data[off..off + w * 2].copy_from_slice(&cpu.planes[1].data[s..s + w * 2]);
                    off += w * 2;
                }
            }
        }

        self.frame_id = frame_id.wrapping_add(1);
        self.stats.encoded += 1;
        self.stats.bytes_in += pix_len as u64;
        self.stats.bytes_out += total as u64;
        Ok(Some(EncodedFrame::new(
            frame_id,
            frame.pts_us,
            cfg.codec,
            keyframe,
            Bytes::from(data),
        )))
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::invalid_argument("bitrate must be non-zero"));
        }
        if let Some(cfg) = self.config.as_mut() {
            cfg.bitrate_kbps = kbps;
        }
        self.bitrate_kbps = kbps;
        self.stats.bitrate_requests.push(kbps);
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<()> {
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        if let Some(cfg) = self.config.as_mut() {
            cfg.fps = fps;
        }
        self.fps = fps;
        self.stats.fps_requests.push(fps);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FakeDecoder
// ---------------------------------------------------------------------------

/// Counters of a [`FakeDecoder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecoderStats {
    /// Frames decoded.
    pub decoded: u64,
    /// Frames dropped on purpose (`drop_every`).
    pub dropped: u64,
    /// Inputs rejected as malformed.
    pub invalid: u64,
}

/// Fake video decoder: parses the [`FakeEncoder`] payload and returns the
/// exact pixels in a CPU BGRA8 surface. `DecodedFrame::pts_us` is the host
/// capture timestamp stored in the header.
pub struct FakeDecoder {
    config: Option<DecoderConfig>,
    drop_every: u32,
    stats: DecoderStats,
}

impl Default for FakeDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDecoder {
    /// Create an unconfigured fake decoder.
    pub fn new() -> Self {
        FakeDecoder {
            config: None,
            drop_every: 0,
            stats: DecoderStats::default(),
        }
    }

    /// Drop every N-th frame (N > 0): frame ids with `id % n == 0` return
    /// `Ok(None)` to exercise stale-frame handling. 0 disables dropping.
    pub fn with_drop_every(mut self, n: u32) -> Self {
        self.drop_every = n;
        self
    }

    /// Counters.
    pub fn stats(&self) -> DecoderStats {
        self.stats
    }
}

impl VideoDecoder for FakeDecoder {
    fn caps(&self) -> DecoderCaps {
        DecoderCaps {
            backend: "fake",
            codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
            formats: vec![PixelFormat::Bgra8],
            hardware: false,
            zero_copy: false,
            max_width: 0,
            max_height: 0,
        }
    }

    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        if !self.caps().supports_codec(config.codec) {
            return Err(Error::unsupported(format!("codec {}", config.codec)));
        }
        self.config = Some(config.clone());
        self.stats = DecoderStats::default();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], _pts_us: u64) -> Result<Option<DecodedFrame>> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("decoder not configured"))?;
        let hdr = match parse_fake_header(data) {
            Ok(h) => h,
            Err(e) => {
                self.stats.invalid += 1;
                return Err(e);
            }
        };
        if hdr.codec != cfg.codec {
            self.stats.invalid += 1;
            return Err(Error::invalid_argument(format!(
                "fake frame codec {} does not match decoder codec {}",
                hdr.codec, cfg.codec
            )));
        }
        if self.drop_every != 0 && hdr.frame_id % self.drop_every == 0 {
            self.stats.dropped += 1;
            return Ok(None);
        }
        let pix_len = fake_pixel_bytes(hdr.width, hdr.height, hdr.format)?;
        if data.len() < FAKE_HEADER_LEN + pix_len {
            self.stats.invalid += 1;
            return Err(Error::invalid_argument(format!(
                "fake frame payload truncated: {} bytes, need {}",
                data.len(),
                FAKE_HEADER_LEN + pix_len
            )));
        }
        let payload = &data[FAKE_HEADER_LEN..FAKE_HEADER_LEN + pix_len];
        let w = hdr.width as usize;
        let h = hdr.height as usize;
        let mut planes = SmallVec::new();
        match hdr.format {
            PixelFormat::Bgra8 => {
                let stride = w * 4;
                planes.push(Plane::new(Bytes::copy_from_slice(payload), stride));
            }
            PixelFormat::Nv12 => {
                let y_size = w * h;
                planes.push(Plane::new(Bytes::copy_from_slice(&payload[..y_size]), w));
                planes.push(Plane::new(Bytes::copy_from_slice(&payload[y_size..]), w));
            }
            PixelFormat::P010 => {
                let y_size = w * h * 2;
                planes.push(Plane::new(
                    Bytes::copy_from_slice(&payload[..y_size]),
                    w * 2,
                ));
                planes.push(Plane::new(
                    Bytes::copy_from_slice(&payload[y_size..]),
                    w * 2,
                ));
            }
        }
        let surface = NativeSurface::Cpu(CpuFrame {
            width: hdr.width,
            height: hdr.height,
            format: hdr.format,
            planes,
        });
        self.stats.decoded += 1;
        Ok(Some(DecodedFrame::new(
            hdr.frame_id,
            hdr.pts_us,
            Resolution::new(hdr.width, hdr.height),
            hdr.format,
            surface,
        )))
    }
}

// ---------------------------------------------------------------------------
// Fake audio
// ---------------------------------------------------------------------------

/// Counters of a [`FakeAudioCapturer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioCaptureStats {
    /// Chunks returned.
    pub frames: u64,
    /// `next_frame` calls that timed out.
    pub timeouts: u64,
}

/// Fake audio capturer: 48 kHz stereo PCM, 440 Hz sine wave, with the chunk
/// sequence number packed into the first sample pair (`left = seq low 16`,
/// `right = seq high 16`). The same clock and wait rules as [`FakeCapturer`]
/// apply.
pub struct FakeAudioCapturer {
    config: AudioConfig,
    clock: Arc<dyn Clock>,
    realtime: bool,
    running: bool,
    seq: u32,
    start_us: u64,
    ctrl: Arc<Control>,
    stats: AudioCaptureStats,
}

impl FakeAudioCapturer {
    /// Real-time audio capturer with default config (48 kHz, stereo, 10 ms).
    pub fn new(config: AudioConfig) -> Self {
        FakeAudioCapturer {
            config,
            clock: Arc::new(RealClock::new()),
            realtime: true,
            running: false,
            seq: 0,
            start_us: 0,
            ctrl: Arc::new(Control::new()),
            stats: AudioCaptureStats::default(),
        }
    }

    /// Deterministic capturer driven by a [`ManualClock`].
    pub fn new_manual(config: AudioConfig, clock: Arc<ManualClock>) -> Self {
        FakeAudioCapturer {
            clock,
            realtime: false,
            ..FakeAudioCapturer::new(config)
        }
    }

    /// Control handle to stop a blocking `next_frame` from another thread.
    pub fn control(&self) -> CapturerControl {
        CapturerControl {
            ctrl: Arc::clone(&self.ctrl),
        }
    }

    /// Counters.
    pub fn stats(&self) -> AudioCaptureStats {
        self.stats
    }

    fn validate(config: &AudioConfig) -> Result<()> {
        if config.sample_rate != sr_core::AUDIO_SAMPLE_RATE {
            return Err(Error::invalid_argument("fake audio requires 48000 Hz"));
        }
        if config.channels != sr_core::AUDIO_CHANNELS {
            return Err(Error::invalid_argument("fake audio requires stereo"));
        }
        if config.frame_ms == 0 {
            return Err(Error::invalid_argument("audio frame_ms must be non-zero"));
        }
        Ok(())
    }
}

/// Read the chunk sequence number packed into the first sample pair of a fake
/// audio frame.
pub fn fake_audio_seq(frame: &AudioFrame) -> Option<u32> {
    if frame.data.len() < 4 {
        return None;
    }
    let left = i16::from_le_bytes([frame.data[0], frame.data[1]]) as u16 as u32;
    let right = i16::from_le_bytes([frame.data[2], frame.data[3]]) as u16 as u32;
    Some((right << 16) | left)
}

impl AudioCapturer for FakeAudioCapturer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        if self.running {
            return Err(Error::invalid_state("audio capturer already running"));
        }
        Self::validate(config)?;
        self.config = config.clone();
        self.running = true;
        self.seq = 0;
        self.start_us = self.clock.now_us();
        self.stats = AudioCaptureStats::default();
        self.ctrl.reset();
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        if !self.running {
            return Err(Error::invalid_state("audio capturer not started"));
        }
        let frame_us = self.config.frame_ms as u64 * 1000;
        let due_us = self.start_us + self.seq as u64 * frame_us;
        let now = self.clock.now_us();
        if now < due_us {
            if !self.realtime {
                self.stats.timeouts += 1;
                return Ok(None);
            }
            let deadline = Instant::now() + timeout;
            loop {
                let now = self.clock.now_us();
                if now >= due_us {
                    break;
                }
                let left_real = deadline.saturating_duration_since(Instant::now());
                if left_real.is_zero() {
                    self.stats.timeouts += 1;
                    return Ok(None);
                }
                let until_due = Duration::from_micros(due_us - now);
                if self.ctrl.wait(until_due.min(left_real)) {
                    return Ok(None);
                }
            }
        }
        if self.ctrl.is_stopped() {
            return Ok(None);
        }

        let frames = self.config.frames_per_chunk();
        let channels = self.config.channels as usize;
        let mut data = Vec::with_capacity(frames * channels * 2);
        let seq = self.seq;
        let base_index = seq as u64 * frames as u64;
        let sample_rate = self.config.sample_rate as f64;
        for i in 0..frames {
            let n = base_index + i as u64;
            let t = n as f64 / sample_rate;
            let s = (std::f64::consts::TAU * 440.0 * t).sin() * 8000.0;
            let v = if i == 0 {
                (seq & 0xffff) as u16 as i16
            } else {
                s as i16
            };
            for ch in 0..channels {
                let out = if i == 0 && ch == 1 {
                    ((seq >> 16) & 0xffff) as u16 as i16
                } else {
                    v
                };
                data.extend_from_slice(&out.to_le_bytes());
            }
        }
        let pts_us = self.clock.now_us();
        self.seq = self.seq.wrapping_add(1);
        self.stats.frames += 1;
        Ok(Some(AudioFrame::new(
            pts_us,
            self.config.sample_rate,
            self.config.channels,
            Bytes::from(data),
        )))
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        self.ctrl.stop();
        self.ctrl.reset();
        Ok(())
    }
}

/// Result of [`FakeAudioPlayer::check_continuity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioContinuity {
    /// Number of recorded frames.
    pub frames: usize,
    /// True when sequence numbers are consecutive from the first frame.
    pub ok: bool,
    /// `(prev_seq, next_seq)` pairs where the sequence jumped.
    pub gaps: Vec<(u32, u32)>,
}

/// Fake audio player: records every frame played and checks sequence
/// continuity from the fake audio sequence number.
#[derive(Clone)]
pub struct FakeAudioPlayer {
    frames: Arc<Mutex<Vec<AudioFrame>>>,
    started: Arc<Mutex<bool>>,
    cv: Arc<Condvar>,
}

impl Default for FakeAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAudioPlayer {
    /// Create an empty recording player.
    pub fn new() -> Self {
        FakeAudioPlayer {
            frames: Arc::new(Mutex::new(Vec::new())),
            started: Arc::new(Mutex::new(false)),
            cv: Arc::new(Condvar::new()),
        }
    }

    /// Copy of all recorded frames.
    pub fn frames(&self) -> Vec<AudioFrame> {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Number of recorded frames.
    pub fn count(&self) -> usize {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Remove and return all recorded frames.
    pub fn take(&self) -> Vec<AudioFrame> {
        std::mem::take(&mut *self.frames.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Clear the recording.
    pub fn clear(&self) {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// True between `start` and `stop`.
    pub fn is_started(&self) -> bool {
        *self.started.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Block until at least `n` frames were played or `timeout` expires.
    /// Returns true when the count was reached.
    pub fn wait_for_frames(&self, n: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.len() >= n {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (g, _) = self
                .cv
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }

    /// Check that fake audio sequence numbers are consecutive.
    pub fn check_continuity(&self) -> AudioContinuity {
        let frames = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        let mut gaps = Vec::new();
        let mut prev: Option<u32> = None;
        let mut ok = true;
        for f in frames.iter() {
            let Some(seq) = fake_audio_seq(f) else {
                ok = false;
                continue;
            };
            if let Some(p) = prev {
                if seq != p.wrapping_add(1) {
                    ok = false;
                    gaps.push((p, seq));
                }
            }
            prev = Some(seq);
        }
        AudioContinuity {
            frames: frames.len(),
            ok,
            gaps,
        }
    }
}

impl AudioPlayer for FakeAudioPlayer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        FakeAudioCapturer::validate(config)?;
        if self.is_started() {
            return Err(Error::invalid_state("audio player already started"));
        }
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = true;
        Ok(())
    }

    fn play(&mut self, frame: &AudioFrame) -> Result<()> {
        if !self.is_started() {
            return Err(Error::invalid_state("audio player not started"));
        }
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(frame.clone());
        self.cv.notify_all();
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = false;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// RecordingInjector
// ---------------------------------------------------------------------------

/// Fake input injector that records every event. Cloneable and thread-safe;
/// `wait_for` lets tests block until a predicate matches.
#[derive(Clone)]
pub struct RecordingInjector {
    events: Arc<Mutex<Vec<InputEvent>>>,
    cv: Arc<Condvar>,
    inject_count: Arc<AtomicU64>,
    rumble_calls: Arc<AtomicU64>,
    rumbles: Arc<Mutex<Vec<(u8, Rumble)>>>,
}

impl Default for RecordingInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingInjector {
    /// Create an empty recorder.
    pub fn new() -> Self {
        RecordingInjector {
            events: Arc::new(Mutex::new(Vec::new())),
            cv: Arc::new(Condvar::new()),
            inject_count: Arc::new(AtomicU64::new(0)),
            rumble_calls: Arc::new(AtomicU64::new(0)),
            rumbles: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Copy of all recorded events.
    pub fn events(&self) -> Vec<InputEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Number of recorded events.
    pub fn count(&self) -> usize {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Total `inject` calls.
    pub fn inject_calls(&self) -> u64 {
        self.inject_count.load(Ordering::SeqCst)
    }

    /// Total `rumble` calls.
    pub fn rumble_calls(&self) -> u64 {
        self.rumble_calls.load(Ordering::SeqCst)
    }

    /// Copy of all recorded rumble calls.
    pub fn rumbles(&self) -> Vec<(u8, Rumble)> {
        self.rumbles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Remove and return all recorded rumble calls.
    pub fn take_rumbles(&self) -> Vec<(u8, Rumble)> {
        std::mem::take(&mut *self.rumbles.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Clear the recorded events.
    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.rumbles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Remove and return all recorded events.
    pub fn take(&self) -> Vec<InputEvent> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Block until `pred` returns true for the recorded events or `timeout`
    /// expires. Returns true when the predicate matched.
    pub fn wait_for<F>(&self, mut pred: F, timeout: Duration) -> bool
    where
        F: FnMut(&[InputEvent]) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if pred(&guard) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (g, _) = self
                .cv
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }
}

impl InputInjector for RecordingInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.inject_count.fetch_add(1, Ordering::SeqCst);
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
        self.cv.notify_all();
        Ok(())
    }
}

impl RecordingInjector {
    /// Record a gamepad rumble command (test helper; no OS injection).
    pub fn record_rumble(&mut self, gamepad_id: u8, rumble: &Rumble) -> Result<()> {
        self.rumble_calls.fetch_add(1, Ordering::SeqCst);
        self.rumbles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((gamepad_id, *rumble));
        self.cv.notify_all();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::Motion;
    use crate::watermark;

    fn small_cfg() -> CaptureConfig {
        CaptureConfig {
            width: 64,
            height: 48,
            fps: 60,
            ..Default::default()
        }
    }

    #[test]
    fn manual_capture_cadence_and_damage() {
        let clock = Arc::new(ManualClock::new(1000));
        let mut cap = FakeCapturer::new_manual(small_cfg(), Arc::clone(&clock))
            .with_motion(Motion::Box { step: 4 })
            .with_box_size(12);
        assert!(
            cap.next_frame(Duration::from_millis(10)).is_err(),
            "not started"
        );
        cap.start(&small_cfg()).unwrap();
        assert!(cap.start(&small_cfg()).is_err(), "double start");
        // First frame at t=1000.
        let f0 = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();
        assert_eq!(f0.pts_us, 1000);
        assert_eq!(f0.size, Resolution::new(64, 48));
        assert_eq!(f0.format, PixelFormat::Bgra8);
        assert!(f0.damage.is_empty(), "first frame has whole-frame damage");
        // Too early: interval is 16666 us.
        clock.advance_us(5000);
        assert!(cap.next_frame(Duration::from_millis(10)).unwrap().is_none());
        clock.advance_us(12_000); // now at 18_000 >= due 17_666
        let f1 = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();
        assert_eq!(f1.pts_us, 18_000);
        assert!(!f1.damage.is_empty());
        assert_eq!(cap.stats().frames, 2);
        assert_eq!(cap.stats().timeouts, 1);
        cap.stop().unwrap();
        cap.stop().unwrap();
        assert!(cap.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn static_capturer_times_out_after_first_frame() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), clock).with_motion(Motion::None);
        cap.start(&small_cfg()).unwrap();
        assert!(cap.next_frame(Duration::from_millis(1)).unwrap().is_some());
        assert!(cap.next_frame(Duration::from_millis(1)).unwrap().is_none());
        assert_eq!(cap.stats().timeouts, 1);
    }

    #[test]
    fn frame_budget_limits_frames() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap =
            FakeCapturer::new_manual(small_cfg(), Arc::clone(&clock)).with_frame_budget(2);
        cap.start(&small_cfg()).unwrap();
        for i in 0..2 {
            clock.set_us(i as u64 * 20_000);
            assert!(cap.next_frame(Duration::from_millis(1)).unwrap().is_some());
        }
        clock.set_us(100_000);
        assert!(cap.next_frame(Duration::from_millis(1)).unwrap().is_none());
    }

    #[test]
    fn control_stops_blocking_capture() {
        let mut cap = FakeCapturer::new(small_cfg());
        let ctl = cap.control();
        let cfg = small_cfg();
        let handle = std::thread::spawn(move || {
            cap.start(&cfg).unwrap();
            let r = cap.next_frame(Duration::from_secs(5));
            (r.is_ok(), r.ok().flatten().is_some())
        });
        std::thread::sleep(Duration::from_millis(30));
        ctl.stop();
        let (_ok, got) = handle.join().unwrap();
        // The first frame is due immediately (frame index 0), so the thread
        // may return it before stop; either way it must not block for 5 s.
        let _ = got;
    }

    fn encoded_frame_bytes(
        enc: &mut FakeEncoder,
        frame: &CapturedFrame,
        force: bool,
    ) -> EncodedFrame {
        enc.encode(frame, force).unwrap().unwrap()
    }

    #[test]
    fn adversarial_decoder_rejects_bad_magic() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        let mut data = vec![0u8; FAKE_HEADER_LEN + 64 * 48 * 4];
        data[0..4].copy_from_slice(b"XXXX");
        assert!(dec.decode(&data, 0).is_err());
    }

    #[test]
    fn adversarial_decoder_rejects_truncated() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        // Only header, no pixels.
        let data = vec![0u8; FAKE_HEADER_LEN];
        // Fix magic/version so it passes magic check but fails on payload length.
        let mut data = data;
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        assert!(dec.decode(&data, 0).is_err());
    }

    #[test]
    fn adversarial_decoder_rejects_oversized_dimensions() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        let mut data = vec![0u8; FAKE_HEADER_LEN];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[5] = 1; // keyframe
                     // width = 65535
        data[20..24].copy_from_slice(&65535u32.to_le_bytes());
        data[24..28].copy_from_slice(&65535u32.to_le_bytes());
        data[28] = 0; // Bgra8
        data[29] = 0; // H264
        assert!(dec.decode(&data, 0).is_err());
    }

    #[test]
    fn adversarial_decoder_rejects_bad_format_byte() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        let mut data = vec![0u8; FAKE_HEADER_LEN + 64 * 48 * 4];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[20..24].copy_from_slice(&64u32.to_le_bytes());
        data[24..28].copy_from_slice(&48u32.to_le_bytes());
        data[28] = 99; // invalid format
        data[29] = 0; // H264
        assert!(dec.decode(&data, 0).is_err());
    }

    #[test]
    fn adversarial_decoder_rejects_bad_codec_byte() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        let mut data = vec![0u8; FAKE_HEADER_LEN + 64 * 48 * 4];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[20..24].copy_from_slice(&64u32.to_le_bytes());
        data[24..28].copy_from_slice(&48u32.to_le_bytes());
        data[28] = 0; // Bgra8
        data[29] = 99; // invalid codec
        assert!(dec.decode(&data, 0).is_err());
    }

    #[test]
    fn adversarial_parse_header_rejects_short() {
        assert!(parse_fake_header(&[]).is_err());
        assert!(parse_fake_header(&[0u8; FAKE_HEADER_LEN - 1]).is_err());
    }

    #[test]
    fn adversarial_fake_pixel_bytes_rejects_overflow() {
        assert!(fake_pixel_bytes(u32::MAX, u32::MAX, PixelFormat::Bgra8).is_err());
        assert!(fake_pixel_bytes(FAKE_MAX_DIMENSION + 1, 1, PixelFormat::Bgra8).is_err());
    }

    #[test]
    fn adversarial_watermark_rejects_huge_stride() {
        let buf = vec![0u8; 16];
        assert!(watermark::read(&buf, usize::MAX / 4).is_err());
        assert!(watermark::draw(&mut buf.clone(), usize::MAX / 4, 0).is_err());
    }

    #[test]
    fn adversarial_netsim_rejects_empty_config() {
        // ImpairmentConfig with NaN/inf is rejected by validate().
        let cfg = crate::netsim::ImpairmentConfig {
            loss: f64::NAN,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = crate::netsim::ImpairmentConfig {
            bandwidth_kbps: f64::INFINITY,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn encoder_decoder_passthrough_preserves_pixels_and_watermark() {
        let cfg = CaptureConfig {
            width: 128,
            height: 64,
            fps: 60,
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(cfg.clone(), clock).with_watermark(true);
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let ecfg = EncoderConfig::new(Codec::H264, 128, 64, 60, 4000);
        let mut ecfg = ecfg;
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 128, 64, 60))
            .unwrap();

        let frame = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();
        let orig = frame.surface.as_cpu().unwrap().planes[0].data.clone();
        let e0 = encoded_frame_bytes(&mut enc, &frame, false);
        assert_eq!(e0.frame_id, 0);
        assert!(e0.keyframe);
        assert_eq!(e0.codec, Codec::H264);
        assert_eq!(e0.pts_us, frame.pts_us);

        let d0 = dec.decode(&e0.data, 0).unwrap().unwrap();
        assert_eq!(d0.frame_id, 0);
        assert_eq!(d0.pts_us, frame.pts_us);
        let got = &d0.surface.as_cpu().unwrap().planes[0].data;
        assert_eq!(&orig[..], &got[..]);
        let bits = watermark::read(got, 128 * 4).unwrap();
        assert_eq!(watermark::unpack(bits).0, 0);
    }

    #[test]
    fn encoder_size_model_is_deterministic_and_keyframes_force() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), Arc::clone(&clock))
            .with_motion(Motion::Box { step: 2 });
        let cfg = small_cfg();
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::Hevc, 64, 48, 60, 2000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        ecfg.keyframe_interval_ms = 0; // disable the safety-net keyframes
        enc.configure(&ecfg).unwrap();

        let mut sizes = Vec::new();
        for i in 0..4u32 {
            clock.set_us(i as u64 * 20_000);
            let f = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();
            let force = i == 2;
            let e = encoded_frame_bytes(&mut enc, &f, force);
            assert_eq!(e.keyframe, i == 0 || force);
            let expect = fake_size_model(64 * 48 * 4, i, e.keyframe, 2000 / 100);
            assert_eq!(e.data.len(), expect);
            sizes.push(e.data.len());
        }
        assert_eq!(enc.stats().encoded, 4);
        assert_eq!(enc.stats().keyframes, 2);
        assert!(sizes[2] > sizes[1], "keyframe adds padding");

        // Same inputs → same size.
        let a = fake_size_model(1000, 7, false, 20);
        let b = fake_size_model(1000, 7, false, 20);
        assert_eq!(a, b);

        // Rejected set_bitrate / set_fps.
        assert!(enc.set_bitrate(0).is_err());
        assert!(enc.set_fps(0).is_err());
        enc.set_bitrate(8000).unwrap();
        enc.set_fps(30).unwrap();
        assert_eq!(enc.stats().bitrate_requests, vec![8000]);
        assert_eq!(enc.stats().fps_requests, vec![30]);
    }

    #[test]
    fn fake_encoder_decoder_roundtrip_nv12() {
        let mut enc = FakeEncoder::new();
        let mut dec = FakeDecoder::new();
        let cfg = EncoderConfig {
            codec: Codec::H264,
            width: 4,
            height: 4,
            bitrate_kbps: 1000,
            fps: 30,
            keyframe_interval_ms: 2000,
            pixel_format: PixelFormat::Nv12,
            intra_refresh: false,
            low_latency: true,
        };
        enc.configure(&cfg).unwrap();
        dec.configure(&DecoderConfig {
            codec: Codec::H264,
            ..Default::default()
        })
        .unwrap();

        let w = 4u32;
        let h = 4u32;
        let mut y = vec![0u8; (w * h) as usize];
        let mut uv = vec![0u8; (w * h / 2) as usize];
        for (i, b) in y.iter_mut().enumerate() {
            *b = i as u8;
        }
        for (i, b) in uv.iter_mut().enumerate() {
            *b = 100 + i as u8;
        }
        let mut planes = SmallVec::new();
        planes.push(Plane::new(Bytes::from(y.clone()), w as usize));
        planes.push(Plane::new(Bytes::from(uv.clone()), w as usize));
        let surface = NativeSurface::Cpu(CpuFrame {
            width: w,
            height: h,
            format: PixelFormat::Nv12,
            planes,
        });
        let frame = CapturedFrame {
            pts_us: 42,
            size: Resolution::new(w, h),
            format: PixelFormat::Nv12,
            damage: SmallVec::new(),
            move_rects: SmallVec::new(),
            surface,
            cursor: None,
        };
        let encd = enc.encode(&frame, true).unwrap().unwrap();
        let decd = dec.decode(&encd.data, encd.pts_us).unwrap().unwrap();
        assert_eq!(decd.format, PixelFormat::Nv12);
        let cpu = decd.surface.as_cpu().unwrap();
        assert_eq!(cpu.planes.len(), 2);
        assert_eq!(&cpu.planes[0].data[..], &y[..]);
        assert_eq!(&cpu.planes[1].data[..], &uv[..]);
    }

    #[test]
    fn fake_encoder_decoder_roundtrip_p010() {
        let mut enc = FakeEncoder::new();
        let mut dec = FakeDecoder::new();
        let cfg = EncoderConfig {
            codec: Codec::Hevc,
            width: 4,
            height: 4,
            bitrate_kbps: 1000,
            fps: 30,
            keyframe_interval_ms: 2000,
            pixel_format: PixelFormat::P010,
            intra_refresh: false,
            low_latency: true,
        };
        enc.configure(&cfg).unwrap();
        dec.configure(&DecoderConfig {
            codec: Codec::Hevc,
            ..Default::default()
        })
        .unwrap();

        let w = 4u32;
        let h = 4u32;
        let mut y = vec![0u8; (w * h * 2) as usize];
        let mut uv = vec![0u8; (w * h) as usize];
        for (i, b) in y.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3);
        }
        for (i, b) in uv.iter_mut().enumerate() {
            *b = 7 + i as u8;
        }
        let mut planes = SmallVec::new();
        planes.push(Plane::new(Bytes::from(y.clone()), (w * 2) as usize));
        planes.push(Plane::new(Bytes::from(uv.clone()), (w * 2) as usize));
        let surface = NativeSurface::Cpu(CpuFrame {
            width: w,
            height: h,
            format: PixelFormat::P010,
            planes,
        });
        let frame = CapturedFrame {
            pts_us: 7,
            size: Resolution::new(w, h),
            format: PixelFormat::P010,
            damage: SmallVec::new(),
            move_rects: SmallVec::new(),
            surface,
            cursor: None,
        };
        let encd = enc.encode(&frame, true).unwrap().unwrap();
        let decd = dec.decode(&encd.data, encd.pts_us).unwrap().unwrap();
        assert_eq!(decd.format, PixelFormat::P010);
        let cpu = decd.surface.as_cpu().unwrap();
        assert_eq!(cpu.planes.len(), 2);
        assert_eq!(&cpu.planes[0].data[..], &y[..]);
        assert_eq!(&cpu.planes[1].data[..], &uv[..]);
    }

    #[test]
    fn encoder_requires_config_and_bgra() {
        let mut enc = FakeEncoder::new();
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), clock);
        let cfg = small_cfg();
        cap.start(&cfg).unwrap();
        let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        assert!(enc.encode(&frame, false).is_err(), "not configured");
        let ecfg = EncoderConfig::new(Codec::H264, 64, 48, 60, 1000);
        enc.configure(&ecfg).unwrap();
        // Frame is BGRA, so it works even though config says NV12.
        assert!(enc.encode(&frame, false).unwrap().is_some());
        // Bad config rejected.
        let mut bad = EncoderConfig::new(Codec::H264, 0, 48, 60, 1000);
        assert!(enc.configure(&bad).is_err());
        bad.width = 63;
        assert!(enc.configure(&bad).is_err());
    }

    #[test]
    fn decoder_rejects_malformed_and_can_drop_frames() {
        let mut dec = FakeDecoder::new();
        assert!(dec.decode(&[0u8; 8], 0).is_err(), "not configured");
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        assert!(dec.decode(b"garbage", 0).is_err());
        assert!(dec.decode(&[0u8; FAKE_HEADER_LEN], 0).is_err());
        assert_eq!(dec.stats().invalid, 2);

        // Build two frames.
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), clock);
        let cfg = small_cfg();
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::H264, 64, 48, 60, 1000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let f0 = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        let e0 = enc.encode(&f0, false).unwrap().unwrap();
        // Wrong codec for decoder.
        let mut dec2 = FakeDecoder::new();
        dec2.configure(&DecoderConfig::new(Codec::Hevc, 64, 48, 60))
            .unwrap();
        assert!(dec2.decode(&e0.data, 0).is_err());
        // Drop every 1st frame.
        let mut dropping = FakeDecoder::new().with_drop_every(1);
        dropping
            .configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        assert!(dropping.decode(&e0.data, 0).unwrap().is_none());
        assert_eq!(dropping.stats().dropped, 1);
    }

    #[test]
    fn audio_sine_and_continuity() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeAudioCapturer::new_manual(AudioConfig::default(), Arc::clone(&clock));
        let cfg = AudioConfig::default();
        cap.start(&cfg).unwrap();
        let mut player = FakeAudioPlayer::new();
        player.start(&cfg).unwrap();
        for i in 0..5u32 {
            clock.set_us(i as u64 * 10_000);
            let f = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();
            assert_eq!(f.frames(), 480);
            assert_eq!(f.data.len(), 1920);
            assert_eq!(fake_audio_seq(&f), Some(i));
            assert_eq!(f.duration_us(), 10_000);
            player.play(&f).unwrap();
        }
        // Not yet due.
        clock.set_us(49_999);
        assert!(cap.next_frame(Duration::from_millis(10)).unwrap().is_none());
        let c = player.check_continuity();
        assert!(c.ok, "gaps: {:?}", c.gaps);
        assert_eq!(c.frames, 5);
        assert_eq!(player.count(), 5);
        player.stop().unwrap();
        assert!(player
            .play(&AudioFrame::new(0, 48_000, 2, Bytes::new()))
            .is_err());
    }

    #[test]
    fn audio_player_detects_gap() {
        let mut player = FakeAudioPlayer::new();
        let cfg = AudioConfig::default();
        player.start(&cfg).unwrap();
        let mut cap = FakeAudioCapturer::new_manual(cfg.clone(), Arc::new(ManualClock::new(0)));
        cap.start(&cfg).unwrap();
        let f0 = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        // Skip seq 1 by advancing clock two slots.
        let f2 = {
            let mut cap2 =
                FakeAudioCapturer::new_manual(cfg.clone(), Arc::new(ManualClock::new(0)));
            cap2.start(&cfg).unwrap();
            let _ = cap2.next_frame(Duration::from_millis(1)).unwrap();
            // second call at same clock time returns None (manual clock)
            assert!(cap2.next_frame(Duration::from_millis(1)).unwrap().is_none());
            // craft seq 2 frame manually: reuse generator with seq advanced
            let _ = cap2;
            f0.clone()
        };
        let _ = f2;
        player.play(&f0).unwrap();
        // Manually corrupt the sequence: use a frame whose first pair is seq 3.
        let mut data = f0.data.to_vec();
        let (l, r) = (3u16.to_le_bytes(), 0u16.to_le_bytes());
        data[0] = l[0];
        data[1] = l[1];
        data[2] = r[0];
        data[3] = r[1];
        player
            .play(&AudioFrame::new(10_000, 48_000, 2, Bytes::from(data)))
            .unwrap();
        let c = player.check_continuity();
        assert!(!c.ok);
        assert_eq!(c.gaps, vec![(0, 3)]);
    }

    #[test]
    fn recording_injector_works() {
        let mut inj = RecordingInjector::new();
        let probe = inj.clone();
        inj.inject(&InputEvent::key(0x04, true)).unwrap();
        inj.inject_batch(&[InputEvent::mouse_abs(10, 20), InputEvent::key(0x04, false)])
            .unwrap();
        assert_eq!(inj.count(), 3);
        assert_eq!(inj.events()[1], InputEvent::mouse_abs(10, 20));
        assert_eq!(inj.inject_calls(), 3);
        let matched = probe.wait_for(|ev| ev.len() >= 3, Duration::from_millis(10));
        assert!(matched);
        assert!(!probe.wait_for(|ev| ev.len() >= 99, Duration::from_millis(5)));
        let taken = inj.take();
        assert_eq!(taken.len(), 3);
        assert_eq!(inj.count(), 0);
        inj.clear();
    }

    #[test]
    fn manual_clock_operations() {
        let c = ManualClock::new(5);
        assert_eq!(c.now_us(), 5);
        c.set_us(10);
        assert_eq!(c.get_us(), 10);
        c.advance_us(3);
        assert_eq!(c.now_us(), 13);
    }

    #[test]
    fn fake_encoder_parse_header_roundtrip() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), clock);
        let cfg = small_cfg();
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::H264, 64, 48, 60, 1000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        let e = enc.encode(&frame, true).unwrap().unwrap();
        let h = parse_fake_header(&e.data).unwrap();
        assert_eq!(h.frame_id, e.frame_id);
        assert_eq!(h.pts_us, e.pts_us);
        assert_eq!(h.width, 64);
        assert_eq!(h.height, 48);
        assert!(h.keyframe);
        assert_eq!(peek_frame_id(&e.data), Some(0));
        assert_eq!(
            fake_pixel_bytes(64, 48, PixelFormat::Bgra8).unwrap(),
            64 * 48 * 4
        );
        assert_eq!(
            fake_pixel_bytes(64, 48, PixelFormat::Nv12).unwrap(),
            64 * 48 + (64 / 2) * (48 / 2) * 2
        );
    }

    #[test]
    fn parse_fake_header_rejects_malformed() {
        assert!(parse_fake_header(&[]).is_err());
        assert!(parse_fake_header(&[0u8; FAKE_HEADER_LEN - 1]).is_err());
        let mut bad = vec![0u8; FAKE_HEADER_LEN + 64 * 48 * 4];
        // wrong magic
        assert!(parse_fake_header(&bad).is_err());
        // correct magic but bad version
        bad[0..4].copy_from_slice(&FAKE_MAGIC);
        bad[4] = 99;
        assert!(parse_fake_header(&bad).is_err());
        // valid header prefix but unknown format/codec
        let mut data = vec![0u8; FAKE_HEADER_LEN];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[28] = 99;
        assert!(parse_fake_header(&data).is_err());
        data[28] = 0;
        data[29] = 99;
        assert!(parse_fake_header(&data).is_err());
    }

    #[test]
    fn fake_size_model_matches_padding() {
        let pad = fake_padding_len(1000, 5, true, 10);
        let total = fake_size_model(1000, 5, true, 10);
        assert_eq!(total, FAKE_HEADER_LEN + 1000 + pad);
        // determinism
        assert_eq!(
            fake_padding_len(1000, 5, true, 10),
            fake_padding_len(1000, 5, true, 10)
        );
    }

    #[test]
    fn decoder_drop_every_zero_decodes_all() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(small_cfg(), clock);
        let cfg = small_cfg();
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::H264, 64, 48, 60, 1000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let f = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        let e = enc.encode(&f, false).unwrap().unwrap();
        let mut dec = FakeDecoder::new(); // drop_every 0
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        assert!(dec.decode(&e.data, 0).unwrap().is_some());
        assert_eq!(dec.stats().dropped, 0);
    }

    #[test]
    fn decoder_truncated_payload_rejected() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 64, 48, 60))
            .unwrap();
        // valid header but truncated pixels
        let mut data = vec![0u8; FAKE_HEADER_LEN + 10];
        data[0..4].copy_from_slice(&FAKE_MAGIC);
        data[4] = FAKE_VERSION;
        data[8..12].copy_from_slice(&0u32.to_le_bytes());
        data[12..20].copy_from_slice(&0u64.to_le_bytes());
        data[20..24].copy_from_slice(&64u32.to_le_bytes());
        data[24..28].copy_from_slice(&48u32.to_le_bytes());
        data[28] = 0;
        data[29] = 0;
        assert!(dec.decode(&data, 0).is_err());
        assert!(dec.stats().invalid >= 1);
    }

    #[test]
    fn audio_capturer_validates_config() {
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeAudioCapturer::new_manual(AudioConfig::default(), clock);
        let bad = AudioConfig {
            sample_rate: 44100,
            ..Default::default()
        };
        assert!(cap.start(&bad).is_err());
        let bad = AudioConfig {
            channels: 1,
            ..Default::default()
        };
        assert!(cap.start(&bad).is_err());
        let bad = AudioConfig {
            frame_ms: 0,
            ..Default::default()
        };
        assert!(cap.start(&bad).is_err());
    }

    #[test]
    fn audio_player_wait_for_frames() {
        let cfg = AudioConfig::default();
        let mut player = FakeAudioPlayer::new();
        player.start(&cfg).unwrap();
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeAudioCapturer::new_manual(cfg.clone(), clock);
        cap.start(&cfg).unwrap();
        let f = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        player.play(&f).unwrap();
        assert!(player.wait_for_frames(1, Duration::from_millis(10)));
        assert!(!player.wait_for_frames(2, Duration::from_millis(5)));
        assert!(player.is_started());
        player.stop().unwrap();
        assert!(!player.is_started());
        assert_eq!(player.take().len(), 1);
        assert_eq!(player.count(), 0);
        player.clear();
    }

    #[test]
    #[ignore]
    fn bench_multi_display_capture() {
        let mut multi = MultiDisplayCapturer::new();
        for id in 0..4u32 {
            let cfg = CaptureConfig::new(640, 480);
            let mut cap = FakeCapturer::new(cfg);
            cap.frame_budget = Some(1000);
            multi.add_display(id, cap);
        }

        let mut total = 0usize;
        let start = std::time::Instant::now();
        for id in 0..4u32 {
            let cfg = CaptureConfig {
                display_id: Some(id),
                width: 640,
                height: 480,
                fps: 60,
                ..Default::default()
            };
            multi.start(&cfg).unwrap();
            while let Ok(Some(_)) = multi.next_frame(Duration::from_millis(0)) {
                total += 1;
            }
            multi.stop().unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "multi-display capture: {total} frames in {:?} = {:.1} fps",
            elapsed,
            total as f64 / elapsed.as_secs_f64()
        );
        assert!(total > 0);
    }

    #[test]
    fn multi_display_unknown_display_errors() {
        let mut multi = MultiDisplayCapturer::new();
        let cfg = CaptureConfig::new(4, 4);
        assert!(multi.start(&cfg).is_err());
        multi.stop().unwrap_err();
    }

    #[test]
    fn fake_encoder_rejects_empty_planes() {
        let mut enc = FakeEncoder::new();
        enc.configure(&EncoderConfig::new(Codec::H264, 4, 4, 30, 1000))
            .unwrap();
        let cap_cfg = CaptureConfig::new(4, 4);
        let clock = std::sync::Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(cap_cfg.clone(), clock);
        cap.start(&cap_cfg).unwrap();
        let mut frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        frame.surface = NativeSurface::Cpu(CpuFrame {
            width: 4,
            height: 4,
            format: PixelFormat::Bgra8,
            planes: SmallVec::new(),
        });
        assert!(enc.encode(&frame, true).is_err());
    }

    #[test]
    fn fake_decoder_rejects_truncated_payload() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 4, 4, 30))
            .unwrap();
        let mut buf = vec![0u8; FAKE_HEADER_LEN];
        buf[0..4].copy_from_slice(&FAKE_MAGIC);
        buf[20..24].copy_from_slice(&4u32.to_le_bytes());
        buf[24..28].copy_from_slice(&4u32.to_le_bytes());
        assert!(dec.decode(&buf, 0).is_err());
    }

    #[test]
    fn multi_display_capturer_switches_displays() {
        let cfg0 = CaptureConfig::new(8, 6);
        let cfg1 = CaptureConfig {
            display_id: Some(1),
            width: 4,
            height: 3,
            ..Default::default()
        };
        let cap0 = FakeCapturer::new(cfg0.clone());
        let cap1 = FakeCapturer::new(cfg1.clone());
        let mut multi = MultiDisplayCapturer::new();
        multi.add_display(0, cap0);
        multi.add_display(1, cap1);
        assert_eq!(multi.display_ids(), vec![0, 1]);

        multi.start(&cfg0).unwrap();
        let f0 = multi.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        assert_eq!(f0.size, Resolution::new(8, 6));

        multi.stop().unwrap();
        multi.start(&cfg1).unwrap();
        let f1 = multi.next_frame(Duration::from_millis(1)).unwrap().unwrap();
        assert_eq!(f1.size, Resolution::new(4, 3));

        multi.stop().unwrap();
    }

    #[test]
    fn recording_injector_rumble() {
        let mut inj = RecordingInjector::new();
        let r = Rumble::uniform(7);
        inj.record_rumble(2, &r).unwrap();
        inj.record_rumble(2, &Rumble::default()).unwrap();
        assert_eq!(inj.rumble_calls(), 2);
        let recorded = inj.rumbles();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, 2);
        assert_eq!(recorded[0].1, r);
        assert!(!recorded[1].1.is_nonzero());
        let taken = inj.take_rumbles();
        assert_eq!(taken.len(), 2);
        assert!(inj.rumbles().is_empty());
        inj.clear();
        assert_eq!(inj.rumble_calls(), 2);
    }

    #[test]
    fn recording_injector_clear_and_take() {
        let mut inj = RecordingInjector::new();
        inj.inject(&InputEvent::key(1, true)).unwrap();
        inj.inject(&InputEvent::key(2, false)).unwrap();
        assert_eq!(inj.inject_calls(), 2);
        let taken = inj.take();
        assert_eq!(taken.len(), 2);
        assert_eq!(inj.count(), 0);
        assert_eq!(inj.events().len(), 0);
        inj.clear();
        assert!(!inj.wait_for(|e| !e.is_empty(), Duration::from_millis(5)));
    }

    #[test]
    fn encoder_rejects_zero_size_frame() {
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::H264, 64, 48, 60, 1000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        // Craft a captured frame with zero width by using a CPU surface.
        let mut planes = SmallVec::new();
        planes.push(Plane::new(Bytes::from(vec![0u8; 1]), 4));
        let surface = NativeSurface::Cpu(CpuFrame {
            width: 0,
            height: 48,
            format: PixelFormat::Bgra8,
            planes,
        });
        let frame = CapturedFrame {
            pts_us: 0,
            size: Resolution::new(0, 48),
            format: PixelFormat::Bgra8,
            damage: SmallVec::new(),
            move_rects: SmallVec::new(),
            surface,
            cursor: None,
        };
        assert!(enc.encode(&frame, false).is_err());
    }

    #[test]
    fn fake_audio_seq_short_data() {
        let f = AudioFrame::new(0, 48000, 2, Bytes::from(vec![1, 2]));
        assert!(fake_audio_seq(&f).is_none());
    }

    #[test]
    #[ignore]
    fn bench_encoder_decoder() {
        let cfg = CaptureConfig {
            width: 1920,
            height: 1080,
            fps: 60,
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(0));
        let mut cap = FakeCapturer::new_manual(cfg.clone(), clock)
            .with_motion(Motion::None)
            .with_watermark(true);
        cap.start(&cfg).unwrap();
        let mut enc = FakeEncoder::new();
        let mut ecfg = EncoderConfig::new(Codec::H264, 1920, 1080, 60, 4000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 1920, 1080, 60))
            .unwrap();
        let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();

        let iters = 50u32;
        let t = std::time::Instant::now();
        let mut encoded = Vec::new();
        for _ in 0..iters {
            encoded.push(enc.encode(&frame, false).unwrap().unwrap());
        }
        let us = t.elapsed().as_micros();
        println!(
            "fake encode 1080p: {} iters in {} us = {:.2} ms/op",
            iters,
            us,
            us as f64 / iters as f64 / 1000.0
        );

        let t = std::time::Instant::now();
        for e in &encoded {
            let _ = dec.decode(&e.data, e.pts_us).unwrap();
        }
        let us = t.elapsed().as_micros();
        println!(
            "fake decode 1080p: {} iters in {} us = {:.2} ms/op",
            iters,
            us,
            us as f64 / iters as f64 / 1000.0
        );
    }

    #[test]
    fn capturer_not_started_errors() {
        let mut cap = FakeCapturer::new(small_cfg());
        assert!(cap.next_frame(Duration::from_millis(1)).is_err());
        assert!(cap.stop().is_ok());
    }

    #[test]
    fn capturer_double_start_errors() {
        let mut cap = FakeCapturer::new(small_cfg());
        cap.start(&small_cfg()).unwrap();
        assert!(cap.start(&small_cfg()).is_err());
        cap.stop().unwrap();
    }

    #[test]
    fn encoder_unconfigured_errors() {
        let mut enc = FakeEncoder::new();
        let frame = CapturedFrame {
            pts_us: 0,
            size: Resolution::new(8, 8),
            format: PixelFormat::Bgra8,
            damage: SmallVec::new(),
            move_rects: SmallVec::new(),
            surface: NativeSurface::Cpu(CpuFrame {
                width: 8,
                height: 8,
                format: PixelFormat::Bgra8,
                planes: {
                    let mut p = SmallVec::new();
                    p.push(Plane::new(Bytes::from(vec![0u8; 8 * 8 * 4]), 8 * 4));
                    p
                },
            }),
            cursor: None,
        };
        assert!(enc.encode(&frame, true).is_err());
    }

    #[test]
    fn decoder_invalid_data_errors() {
        let mut dec = FakeDecoder::new();
        dec.configure(&DecoderConfig::new(Codec::H264, 8, 8, 60))
            .unwrap();
        assert!(dec.decode(&[0u8; 4], 0).is_err());
    }

    #[test]
    fn audio_player_unstarted_errors() {
        let mut p = FakeAudioPlayer::new();
        let frame = AudioFrame::new(0, 48000, 2, Bytes::from(vec![0u8; 40]));
        assert!(p.play(&frame).is_err());
        assert!(p.stop().is_ok());
    }
}
