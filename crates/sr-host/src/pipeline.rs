//! Capture → encode → link pipeline thread.
//!
//! The thread blocks in `Capturer::next_frame(keepalive_ms)`: a frame wakes it
//! for real work, a timeout checks for shutdown or a requested idle refresh
//! without a busy loop. Encoder changes travel
//! through atomics on [`EncControl`]; stats are atomics + fixed rings.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sr_core::{
    CaptureConfig, Capturer, EncodedFrame, EncoderConfig, Error, Resolution, Result, VideoEncoder,
};

use crate::stats::Stats;

/// Destination for encoded frames (transport seam until `sr-transport` lands).
pub trait VideoLink: Send {
    /// Hand one encoded frame to the link (packetize/FEC/encrypt/send).
    fn send_frame(&mut self, frame: &EncodedFrame) -> Result<()>;

    /// Periodic service call (pacing/retransmit); called after each frame.
    fn poll(&mut self, now_us: u64);
}

/// Link that drops frames after counting the call — used with `--test-pattern`
/// until transport integration.
#[derive(Debug, Default)]
pub struct NullLink {
    /// Frames received.
    pub frames: u64,
    /// Bytes received.
    pub bytes: u64,
}

impl VideoLink for NullLink {
    fn send_frame(&mut self, frame: &EncodedFrame) -> Result<()> {
        self.frames += 1;
        self.bytes += frame.data.len() as u64;
        Ok(())
    }

    fn poll(&mut self, _now_us: u64) {}
}

/// Atomic control block shared between the control thread and the pipeline
/// thread. No locks, no per-frame allocation.
#[derive(Debug)]
pub struct EncControl {
    bitrate_kbps: AtomicU32,
    fps: AtomicU32,
    force_keyframe: AtomicBool,
    shutdown: AtomicBool,
    resolution: Mutex<Option<Resolution>>,
}

impl EncControl {
    /// Create a control block with initial bitrate and fps.
    pub fn new(bitrate_kbps: u32, fps: u32) -> Self {
        EncControl {
            bitrate_kbps: AtomicU32::new(bitrate_kbps),
            fps: AtomicU32::new(fps),
            force_keyframe: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            resolution: Mutex::new(None),
        }
    }

    /// Request a new encoded/captured resolution. The pipeline applies it
    /// before the next frame: capture restarts and the encoder is reconfigured
    /// at the new size (which starts the stream with a keyframe).
    pub fn set_resolution(&self, width: u32, height: u32) {
        *self.resolution.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Resolution::new(width, height));
    }

    /// Consume the pending resolution request, if any.
    pub fn take_resolution(&self) -> Option<Resolution> {
        self.resolution
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Request a new bitrate (in kbit/s) from the encoder.
    pub fn set_bitrate(&self, kbps: u32) {
        self.bitrate_kbps.store(kbps, Ordering::Release);
    }

    /// Request a new fps from the encoder.
    pub fn set_fps(&self, fps: u32) {
        self.fps.store(fps, Ordering::Release);
    }

    /// Force the next encoded frame to be a keyframe.
    pub fn request_keyframe(&self) {
        self.force_keyframe.store(true, Ordering::Release);
    }

    /// Consume the pending keyframe request.
    pub fn take_keyframe(&self) -> bool {
        self.force_keyframe.swap(false, Ordering::AcqRel)
    }

    /// Request shutdown of the pipeline thread.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    /// True after [`EncControl::shutdown`].
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// Current requested bitrate.
    pub fn bitrate(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Acquire)
    }

    /// Current requested fps.
    pub fn fps(&self) -> u32 {
        self.fps.load(Ordering::Acquire)
    }
}

/// Configuration for one pipeline run.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Capturer start config.
    pub capture: CaptureConfig,
    /// Encoder configure config.
    pub encoder: EncoderConfig,
    /// Capture wait timeout; also bounds shutdown reaction time.
    pub keepalive_ms: u32,
}

/// Owns the pipeline thread and its control block.
pub struct PipelineHandle {
    control: Arc<EncControl>,
    join: Option<JoinHandle<()>>,
    stats: Arc<Stats>,
}

impl PipelineHandle {
    /// Shared control block.
    pub fn control(&self) -> &Arc<EncControl> {
        &self.control
    }

    /// Stats shared with the pipeline.
    pub fn stats(&self) -> &Arc<Stats> {
        &self.stats
    }

    /// Request shutdown and join the thread (bounded by `keepalive_ms`).
    pub fn shutdown(mut self) {
        self.control.shutdown();
        if let Some(join) = self.join.take() {
            if join.join().is_err() {
                log::error!("pipeline thread panicked");
            }
        }
    }
}

/// Start capturer and encoder on the calling thread (so permission/config
/// errors surface immediately), then spawn the pipeline thread.
pub fn spawn_pipeline(
    mut capturer: Box<dyn Capturer>,
    mut encoder: Box<dyn VideoEncoder>,
    mut link: Box<dyn VideoLink>,
    cfg: PipelineConfig,
    stats: Arc<Stats>,
    errors: SyncSender<Error>,
) -> Result<PipelineHandle> {
    cfg.capture.validate()?;
    cfg.encoder.validate()?;
    capturer.start(&cfg.capture)?;
    if let Err(e) = encoder.configure(&cfg.encoder) {
        let _ = capturer.stop();
        return Err(e);
    }
    let control = Arc::new(EncControl::new(cfg.encoder.bitrate_kbps, cfg.encoder.fps));
    let ctrl = Arc::clone(&control);
    let st = Arc::clone(&stats);
    let join = std::thread::Builder::new()
        .name("sr-pipeline".to_string())
        .spawn(move || {
            run_loop(
                &mut *capturer,
                &mut *encoder,
                &mut *link,
                &ctrl,
                &st,
                cfg,
                &errors,
            );
        })
        .map_err(Error::Io)?;
    Ok(PipelineHandle {
        control,
        join: Some(join),
        stats,
    })
}

pub(crate) fn mono_us() -> u64 {
    // Microseconds since an arbitrary process-wide origin.
    use std::sync::OnceLock;
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    origin.elapsed().as_micros() as u64
}

/// Restart capture and reconfigure the encoder at `res`. On any error the
/// previous configuration is left in place (as far as the backend allows).
fn apply_resolution(
    capturer: &mut dyn Capturer,
    encoder: &mut dyn VideoEncoder,
    cfg: &mut PipelineConfig,
    res: Resolution,
    control: &EncControl,
) -> Result<()> {
    let old_cap = cfg.capture.clone();
    let old_enc = cfg.encoder.clone();
    let mut cap = old_cap.clone();
    cap.width = res.width;
    cap.height = res.height;
    let mut enc = old_enc.clone();
    enc.width = res.width;
    enc.height = res.height;
    enc.bitrate_kbps = control.bitrate();
    enc.fps = control.fps();
    cap.validate()?;
    enc.validate()?;
    capturer.stop()?;
    if let Err(e) = capturer.start(&cap) {
        // Try to keep streaming at the old size.
        let _ = capturer.start(&old_cap);
        return Err(e);
    }
    if let Err(e) = encoder.configure(&enc) {
        let _ = capturer.stop();
        let _ = capturer.start(&old_cap);
        let _ = encoder.configure(&old_enc);
        return Err(e);
    }
    cfg.capture = cap;
    cfg.encoder = enc;
    Ok(())
}

fn run_loop(
    capturer: &mut dyn Capturer,
    encoder: &mut dyn VideoEncoder,
    link: &mut dyn VideoLink,
    control: &EncControl,
    stats: &Stats,
    cfg: PipelineConfig,
    errors: &SyncSender<Error>,
) {
    if let Err(e) = drive(capturer, encoder, link, control, stats, cfg) {
        let _ = errors.try_send(e);
    }
    let _ = capturer.stop();
    let _ = encoder.flush();
}

/// Run until shutdown or the first fatal error. The caller reports the error
/// and always stops the capturer and flushes the encoder.
fn drive(
    capturer: &mut dyn Capturer,
    encoder: &mut dyn VideoEncoder,
    link: &mut dyn VideoLink,
    control: &EncControl,
    stats: &Stats,
    mut cfg: PipelineConfig,
) -> Result<()> {
    let keepalive = Duration::from_millis(cfg.keepalive_ms.max(1) as u64);
    let mut last_bitrate = control.bitrate();
    let mut last_fps = control.fps();
    // Keep ownership of one surface, without copying its pixels. A static
    // desktop may never deliver another frame after the viewer loses one.
    let mut latest: Option<(sr_core::CapturedFrame, Instant)> = None;
    let can_refresh = encoder.caps().forced_keyframes;
    while !control.is_shutdown() {
        if let Some(res) = control.take_resolution() {
            if res.width != cfg.capture.width || res.height != cfg.capture.height {
                let old = Resolution::new(cfg.capture.width, cfg.capture.height);
                latest = None;
                match apply_resolution(capturer, encoder, &mut cfg, res, control) {
                    Ok(()) => {
                        stats.record_resolution_change();
                        log::info!(
                            "pipeline: resolution {}x{} -> {}x{}",
                            old.width,
                            old.height,
                            res.width,
                            res.height
                        );
                    }
                    Err(e) => {
                        log::warn!(
                            "pipeline: resolution change to {}x{} failed: {e}",
                            res.width,
                            res.height
                        );
                        // If the old configuration could not be restored the
                        // pipeline may be without a running capturer/encoder.
                        apply_resolution(capturer, encoder, &mut cfg, old, control)?;
                    }
                }
                last_bitrate = control.bitrate();
                last_fps = control.fps();
            }
        }
        let frame = match capturer.next_frame(keepalive) {
            Ok(Some(mut fresh)) => {
                stats.record_captured();
                if let Some((previous, _)) = &latest {
                    fresh.pts_us = fresh.pts_us.max(previous.pts_us.saturating_add(1));
                }
                &mut latest.insert((fresh, Instant::now())).0
            }
            Ok(None) | Err(Error::Timeout) => {
                stats.record_timeout();
                if !can_refresh || !control.force_keyframe.load(Ordering::Acquire) {
                    continue;
                }
                let Some((last, at)) = &mut latest else {
                    continue;
                };
                let elapsed = at.elapsed().as_micros().max(1) as u64;
                last.pts_us = last.pts_us.saturating_add(elapsed);
                *at = Instant::now();
                last
            }
            Err(e) => return Err(e),
        };
        if control.is_shutdown() {
            break;
        }

        let bitrate = control.bitrate();
        if bitrate != last_bitrate && encoder.set_bitrate(bitrate).is_ok() {
            last_bitrate = bitrate;
            stats.record_bitrate_cmd();
        }
        let fps = control.fps();
        if fps != last_fps && encoder.set_fps(fps).is_ok() {
            last_fps = fps;
            stats.record_fps_cmd();
        }
        let force_key = control.take_keyframe();
        if force_key {
            stats.record_keyframe_req();
        }

        let enc_start = Instant::now();
        let encoded = match encoder.encode(frame, force_key) {
            Ok(encoded) => encoded,
            // A late hardware encoder costs this frame, not the session.
            Err(Error::Timeout) => {
                stats.record_timeout();
                None
            }
            Err(e) => return Err(e),
        };
        if !can_refresh {
            latest = None;
        }
        // A dropped input may already be a reference in the encoder. Resume
        // with an independent picture, even when the desktop goes quiet.
        if can_refresh
            && encoded
                .as_ref()
                .is_none_or(|enc| force_key && !enc.keyframe)
        {
            control.request_keyframe();
        }
        if let Some(enc) = encoded {
            let enc_us = enc_start.elapsed().as_micros().min(u32::MAX as u128) as u32;
            let bytes = enc.data.len().min(u32::MAX as usize) as u32;
            if enc.keyframe {
                stats.record_keyframe();
            }
            stats.record_encoded(bytes, enc_us);
            let send_start = Instant::now();
            link.send_frame(&enc)?;
            let send_us = send_start.elapsed().as_micros().min(u32::MAX as u128) as u32;
            stats.record_sent(send_us);
            link.poll(mono_us());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::{PatternCapturer, PatternEncoder};
    use std::sync::mpsc;

    fn pipe_cfg(fps: u32, keepalive_ms: u32) -> PipelineConfig {
        PipelineConfig {
            capture: CaptureConfig {
                width: 160,
                height: 120,
                fps,
                ..CaptureConfig::default()
            },
            encoder: EncoderConfig::new(sr_core::Codec::H264, 160, 120, fps, 4000),
            keepalive_ms,
        }
    }

    struct SharedCollect(Arc<std::sync::Mutex<Vec<EncodedFrame>>>);
    impl VideoLink for SharedCollect {
        fn send_frame(&mut self, frame: &EncodedFrame) -> Result<()> {
            self.0.lock().unwrap().push(frame.clone());
            Ok(())
        }
        fn poll(&mut self, _now_us: u64) {}
    }

    #[test]
    fn pipeline_encodes_and_orders_frames() {
        let stats = Arc::new(Stats::new());
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(4);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 120, false)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(120, 50),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        // Wait for ~10 frames.
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.lock().unwrap().len() < 10 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.shutdown();
        let got = frames.lock().unwrap().clone();
        assert!(got.len() >= 10, "got {} frames", got.len());
        for (i, f) in got.iter().enumerate() {
            assert_eq!(f.frame_id, i as u32);
            assert_eq!(f.codec, sr_core::Codec::H264);
        }
        assert!(got[0].keyframe);
        assert!(!got[1].keyframe, "only the first frame is a keyframe");
        assert!(!got.iter().skip(1).any(|f| f.keyframe));
        let (captured, encoded, sent, dropped, timeouts, _) = stats.raw();
        assert!(captured >= 10 && encoded >= 10 && sent >= 10);
        assert_eq!(dropped, 0);
        let _ = timeouts;
    }

    #[test]
    fn commands_reach_encoder_and_keyframe_is_forced() {
        let stats = Arc::new(Stats::new());
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(4);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 120, false)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(120, 50),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        // Wait for first frame, then send commands.
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.control().set_bitrate(2500);
        handle.control().set_fps(30);
        handle.control().request_keyframe();
        let deadline = Instant::now() + Duration::from_secs(2);
        while stats.command_counts().2 == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.shutdown();
        let got = frames.lock().unwrap().clone();
        assert!(got.len() >= 2);
        assert!(
            got.iter().skip(1).any(|f| f.keyframe),
            "forced keyframe must appear"
        );
        let (b, f, k) = stats.command_counts();
        assert!(b >= 1, "bitrate command must reach encoder");
        assert!(f >= 1, "fps command must reach encoder");
        assert!(k >= 1, "keyframe request counted");
    }

    #[test]
    fn static_pattern_sends_only_first_frame() {
        let stats = Arc::new(Stats::new());
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(4);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 120, true)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(120, 30),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(120));
        handle.shutdown();
        let got = frames.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "static screen = no encode after first frame");
        let (_, encoded, _, _, timeouts, _) = stats.raw();
        assert_eq!(encoded, 1);
        assert!(timeouts >= 1, "capture timeout counted");
    }

    #[test]
    fn an_idle_refresh_reuses_the_surface_on_request_only() {
        let stats = Arc::new(Stats::new());
        let frames = Arc::new(Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(1);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 60, true)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(60, 20),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        for expected in 1..=2 {
            let deadline = Instant::now() + Duration::from_secs(2);
            while frames.lock().unwrap().len() < expected && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(frames.lock().unwrap().len(), expected);
            if expected == 1 {
                handle.control().request_keyframe();
            }
        }
        handle.shutdown();
        let got = frames.lock().unwrap();
        assert_eq!(stats.raw().0, 1, "one capture, two encodes");
        assert!(got[1].keyframe && got[1].pts_us > got[0].pts_us);
    }

    #[test]
    fn start_error_surfaces_from_spawn() {
        struct FailingCapturer;
        impl Capturer for FailingCapturer {
            fn caps(&self) -> sr_core::CaptureCaps {
                PatternCapturer::new(16, 16, 1, false).caps()
            }
            fn start(&mut self, _cfg: &CaptureConfig) -> Result<()> {
                Err(Error::permission_denied("screen recording"))
            }
            fn next_frame(&mut self, _t: Duration) -> Result<Option<sr_core::CapturedFrame>> {
                Ok(None)
            }
            fn stop(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let stats = Arc::new(Stats::new());
        let (tx, _rx) = mpsc::sync_channel(1);
        let err = spawn_pipeline(
            Box::new(FailingCapturer),
            Box::new(PatternEncoder::new()),
            Box::new(NullLink::default()),
            pipe_cfg(60, 50),
            stats,
            tx,
        )
        .err()
        .expect("must fail");
        assert!(err.is_permission_denied());
    }

    #[test]
    fn enc_control_atomics() {
        let c = EncControl::new(8000, 60);
        assert_eq!(c.bitrate(), 8000);
        assert_eq!(c.fps(), 60);
        assert!(!c.take_keyframe());
        c.request_keyframe();
        assert!(c.take_keyframe());
        assert!(!c.take_keyframe());
        c.set_bitrate(4000);
        c.set_fps(30);
        assert_eq!(c.bitrate(), 4000);
        assert_eq!(c.fps(), 30);
        assert!(!c.is_shutdown());
        c.shutdown();
        assert!(c.is_shutdown());
    }

    #[test]
    fn resolution_change_reconfigures_pipeline_and_emits_keyframe() {
        use crate::pattern::PATTERN_HEADER_LEN;

        let stats = Arc::new(Stats::new());
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(4);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 120, false)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(120, 50),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        // Wait for some frames at the original size.
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.control().set_resolution(80, 60);
        // Wait until frames at the new size arrive.
        let size_of = |f: &EncodedFrame| -> (u32, u32) {
            let d = &f.data;
            assert_eq!(d.len(), PATTERN_HEADER_LEN);
            let w = u32::from_le_bytes(d[16..20].try_into().unwrap());
            let h = u32::from_le_bytes(d[20..24].try_into().unwrap());
            (w, h)
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut changed_at = None;
        while Instant::now() < deadline {
            let guard = frames.lock().unwrap();
            if let Some(idx) = guard.iter().position(|f| size_of(f) == (80, 60)) {
                changed_at = Some(idx);
                break;
            }
            drop(guard);
            std::thread::sleep(Duration::from_millis(5));
        }
        let changed_at = changed_at.expect("pipeline must produce 80x60 frames");
        // Let a few more frames through, then stop.
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.lock().unwrap().len() < changed_at + 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.shutdown();
        let got = frames.lock().unwrap().clone();
        assert!(changed_at > 0);
        assert!(got[..changed_at].iter().all(|f| size_of(f) == (160, 120)));
        assert!(got[changed_at..].iter().all(|f| size_of(f) == (80, 60)));
        assert!(
            got[changed_at].keyframe,
            "new resolution starts with a keyframe"
        );
        assert!(stats.resolution_changes() >= 1);
    }

    #[test]
    fn resolution_request_to_same_size_is_noop() {
        let stats = Arc::new(Stats::new());
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, _rx) = mpsc::sync_channel(4);
        let handle = spawn_pipeline(
            Box::new(PatternCapturer::new(160, 120, 120, false)),
            Box::new(PatternEncoder::new()),
            Box::new(SharedCollect(Arc::clone(&frames))),
            pipe_cfg(120, 50),
            Arc::clone(&stats),
            tx,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.control().set_resolution(160, 120);
        std::thread::sleep(Duration::from_millis(20));
        handle.shutdown();
        assert_eq!(stats.resolution_changes(), 0);
        let got = frames.lock().unwrap().clone();
        assert!(
            got.iter().skip(1).all(|f| !f.keyframe),
            "no extra keyframe for a no-op"
        );
    }
}
