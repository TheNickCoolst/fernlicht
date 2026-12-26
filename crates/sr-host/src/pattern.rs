//! Built-in synthetic test pattern: a [`Capturer`] and a [`VideoEncoder`]
//! implementing the sr-core traits, so the full pipeline and E2E tests work
//! without screen permissions or a hardware codec.
//!
//! The pattern is BGRA8. It draws a static gradient once, then on each frame a
//! moving vertical bar plus a frame-id block in the top-left corner (32 bits,
//! 8×8 pixels each, MSB first) so clients can measure latency and verify frame
//! order. In static mode it emits only the first frame and then returns
//! `Ok(None)` on every wait — the damage-driven case.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sr_core::{
    CaptureCaps, CaptureConfig, CapturedFrame, Capturer, CpuFrame, EncoderCaps, EncoderConfig,
    Error, NativeSurface, PixelFormat, Rect, Resolution, Result, VideoEncoder,
};

/// Sample held by the waiting loop: a stop flag plus a condvar so `stop()` can
/// wake a blocked `next_frame` immediately.
#[derive(Clone, Default)]
struct StopFlag {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl StopFlag {
    fn stop(&self) {
        let (m, cv) = &*self.inner;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// Clear a previous stop so the capturer can be restarted.
    fn reset(&self) {
        *self.inner.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }

    /// Wait until `deadline` or `stop`. Returns true when stopped.
    fn wait_until(&self, deadline: Instant) -> bool {
        let (m, cv) = &*self.inner;
        let mut guard = m.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *guard {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }
}

/// Synthetic capturer that produces a moving BGRA pattern (or one frame in
/// static mode).
pub struct PatternCapturer {
    width: u32,
    height: u32,
    fps: u32,
    static_mode: bool,
    started: bool,
    surface: CpuFrame,
    /// Clean gradient frame without the moving bar or frame-id block. Every
    /// frame starts from this copy so old bars do not leave trails.
    background: CpuFrame,
    frame_id: u32,
    first_sent: bool,
    next_at: Instant,
    stop: StopFlag,
}

impl PatternCapturer {
    /// Create an unstarted capturer. `width` and `height` are even and at least 16.
    pub fn new(width: u32, height: u32, fps: u32, static_mode: bool) -> Self {
        let width = width.max(16) & !1;
        let height = height.max(16) & !1;
        let background = new_surface(width, height);
        let surface = background.clone();
        PatternCapturer {
            width,
            height,
            fps: fps.max(1),
            static_mode,
            started: false,
            surface,
            background,
            frame_id: 0,
            first_sent: false,
            next_at: Instant::now(),
            stop: StopFlag::default(),
        }
    }

    /// Interval between frames.
    pub fn frame_interval(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.fps.max(1) as u64)
    }

    fn build_frame(&mut self, frame_id: u32) -> CapturedFrame {
        // Start from the clean background so the previous bar does not smear.
        self.surface = self.background.clone();
        draw_frame(&mut self.surface, frame_id);
        // One clock for all capturers: a client compares it with its own.
        let pts_us = crate::pipeline::mono_us();
        let mut frame = CapturedFrame::new(
            pts_us,
            Resolution::new(self.width, self.height),
            PixelFormat::Bgra8,
            NativeSurface::Cpu(self.surface.clone()),
        );
        frame.damage.push(Rect::new(0, 0, self.width, self.height));
        frame
    }

    /// Draw and return the frame for `frame_id` without waiting for the frame
    /// clock. Used by tests and benchmarks to measure rendering cost without
    /// frame pacing.
    pub fn render_frame(&mut self, frame_id: u32) -> Result<CapturedFrame> {
        if !self.started {
            return Err(Error::invalid_state("pattern capturer not started"));
        }
        self.first_sent = true;
        Ok(self.build_frame(frame_id))
    }
}

fn new_surface(width: u32, height: u32) -> CpuFrame {
    let mut surface = CpuFrame::zeroed(PixelFormat::Bgra8, width, height);
    draw_background(&mut surface);
    surface
}

fn draw_background(surface: &mut CpuFrame) {
    let w = surface.width as usize;
    let h = surface.height as usize;
    let plane = &mut surface.planes[0];
    let data = &mut plane.data;
    // Plane data is immutable; rebuild once.
    let mut v = data.to_vec();
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            v[i] = (x * 255 / w.max(1)) as u8; // B
            v[i + 1] = (y * 255 / h.max(1)) as u8; // G
            v[i + 2] = 64; // R
            v[i + 3] = 255; // A
        }
    }
    plane.data = v.into();
}

fn draw_frame(surface: &mut CpuFrame, frame_id: u32) {
    let w = surface.width as usize;
    let h = surface.height as usize;
    let plane = &mut surface.planes[0];
    let mut v = plane.data.to_vec();
    // Moving vertical bar: 32 px wide, wraps around.
    let bar_x = ((frame_id as usize) * 8) % w;
    let bar_w = 32.min(w);
    for x in 0..bar_w {
        let px = (bar_x + x) % w;
        for y in 0..h {
            let i = (y * w + px) * 4;
            v[i] = 255;
            v[i + 1] = 255;
            v[i + 2] = 255;
            v[i + 3] = 255;
        }
    }
    // Frame-id block: top-left 32 bits, each bit an 8x8 square. White = 1.
    for bit in 0..32u32 {
        let on = (frame_id >> (31 - bit)) & 1 == 1;
        let bx = (bit as usize % 16) * 8;
        let by = (bit as usize / 16) * 8;
        if bx + 8 > w || by + 8 > h {
            continue;
        }
        let val = if on { 255u8 } else { 40u8 };
        for y in by..by + 8 {
            for x in bx..bx + 8 {
                let i = (y * w + x) * 4;
                v[i] = val;
                v[i + 1] = val;
                v[i + 2] = val;
                v[i + 3] = 255;
            }
        }
    }
    plane.data = v.into();
}

impl Capturer for PatternCapturer {
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "pattern",
            max_width: self.width,
            max_height: self.height,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: false,
            damage: true,
            cursor: false,
            audio: false,
        }
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.started {
            return Err(Error::invalid_state("pattern capturer already started"));
        }
        config.validate()?;
        self.width = config.width.max(16) & !1;
        self.height = config.height.max(16) & !1;
        self.fps = config.fps.max(1);
        self.background = new_surface(self.width, self.height);
        self.surface = self.background.clone();
        self.frame_id = 0;
        self.first_sent = false;
        self.next_at = Instant::now();
        // Reset stop flag for restart.
        self.stop.reset();
        self.started = true;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.started {
            return Err(Error::invalid_state("pattern capturer not started"));
        }
        let deadline = Instant::now() + timeout;
        if self.static_mode && self.first_sent {
            // No damage: block until timeout or stop, never spin.
            self.stop.wait_until(deadline);
            return Ok(None);
        }
        // Wait for the frame slot to arrive, at most `timeout`.
        let due = self.next_at.min(deadline);
        if self.stop.wait_until(due) {
            return Ok(None);
        }
        if Instant::now() < self.next_at {
            // Timeout expired before the next frame is due.
            return Ok(None);
        }
        let frame_id = self.frame_id;
        let frame = self.build_frame(frame_id);
        self.frame_id = self.frame_id.wrapping_add(1);
        self.first_sent = true;
        let interval = self.frame_interval();
        self.next_at += interval;
        let now = Instant::now();
        if self.next_at + interval < now {
            // Fell behind by more than a frame: resync instead of bursting.
            self.next_at = now;
        }
        Ok(Some(frame))
    }

    fn stop(&mut self) -> Result<()> {
        if self.started {
            self.stop.stop();
            self.started = false;
        }
        Ok(())
    }
}

impl Drop for PatternCapturer {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// Test encoder: wraps each frame into a small deterministic payload with a
/// magic header, frame id, pts, size and keyframe flag. No compression, no
/// hardware, no per-frame state beyond the frame counter.
pub struct PatternEncoder {
    config: Option<EncoderConfig>,
    frame_id: u32,
    bitrate_kbps: u32,
    fps: u32,
}

impl PatternEncoder {
    /// Create an unconfigured test encoder.
    pub fn new() -> Self {
        PatternEncoder {
            config: None,
            frame_id: 0,
            bitrate_kbps: 12_000,
            fps: 60,
        }
    }
}

impl Default for PatternEncoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Magic bytes at the start of every pattern-encoder payload.
pub const PATTERN_MAGIC: &[u8; 4] = b"SRP1";
/// Header length of a pattern-encoder payload: magic(4) + frame_id(4) +
/// pts(8) + width(4) + height(4) + key(1) + payload(8).
pub const PATTERN_HEADER_LEN: usize = 33;

impl VideoEncoder for PatternEncoder {
    fn caps(&self) -> EncoderCaps {
        EncoderCaps {
            backend: "pattern",
            codecs: vec![
                sr_core::Codec::H264,
                sr_core::Codec::Hevc,
                sr_core::Codec::Av1,
            ],
            formats: vec![PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::P010],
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
        self.config = Some(config.clone());
        self.frame_id = 0;
        self.bitrate_kbps = config.bitrate_kbps;
        self.fps = config.fps;
        Ok(())
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<sr_core::EncodedFrame>> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("pattern encoder not configured"))?;
        let keyframe = force_keyframe || self.frame_id == 0;
        let mut data: Vec<u8> = Vec::with_capacity(PATTERN_HEADER_LEN);
        data.extend_from_slice(PATTERN_MAGIC);
        data.extend_from_slice(&self.frame_id.to_le_bytes());
        data.extend_from_slice(&frame.pts_us.to_le_bytes());
        data.extend_from_slice(&frame.size.width.to_le_bytes());
        data.extend_from_slice(&frame.size.height.to_le_bytes());
        data.push(u8::from(keyframe));
        // 8 bytes derived from bitrate/fps/id so payload content changes.
        let tag = self.bitrate_kbps ^ (self.fps << 16) ^ self.frame_id.wrapping_mul(2654435761);
        data.extend_from_slice(&tag.to_le_bytes());
        data.extend_from_slice(&tag.rotate_left(7).to_le_bytes());
        let encoded = sr_core::EncodedFrame::new(
            self.frame_id,
            frame.pts_us,
            cfg.codec,
            keyframe,
            data.into(),
        );
        self.frame_id = self.frame_id.wrapping_add(1);
        Ok(Some(encoded))
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::invalid_argument("bitrate must be non-zero"));
        }
        self.bitrate_kbps = kbps;
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<()> {
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        self.fps = fps;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_pts(data: &[u8]) -> (u32, u64, u32, u32, bool) {
        assert_eq!(&data[0..4], PATTERN_MAGIC);
        let id = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let pts = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let w = u32::from_le_bytes(data[16..20].try_into().unwrap());
        let h = u32::from_le_bytes(data[20..24].try_into().unwrap());
        let key = data[24] != 0;
        (id, pts, w, h, key)
    }

    #[test]
    fn caps_and_start_errors() {
        let mut c = PatternCapturer::new(64, 48, 60, false);
        assert_eq!(c.caps().backend, "pattern");
        assert!(!c.caps().zero_copy);
        assert!(c.start(&CaptureConfig::new(64, 48)).is_ok());
        assert!(matches!(
            c.start(&CaptureConfig::new(64, 48)),
            Err(Error::InvalidState(_))
        ));
        c.stop().unwrap();
        // After stop, next_frame is invalid state.
        assert!(c.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn moving_pattern_increments_frames_and_pts() {
        let mut c = PatternCapturer::new(64, 48, 240, false);
        c.start(&CaptureConfig::new(64, 48)).unwrap();
        let f1 = c
            .next_frame(Duration::from_millis(500))
            .unwrap()
            .expect("first frame");
        let f2 = c
            .next_frame(Duration::from_millis(500))
            .unwrap()
            .expect("second frame");
        assert_eq!(f1.size, Resolution::new(64, 48));
        assert_eq!(f1.format, PixelFormat::Bgra8);
        assert!(!f1.damage.is_empty());
        assert!(f2.pts_us >= f1.pts_us);
        let pts_differ = match (&f1.surface, &f2.surface) {
            (NativeSurface::Cpu(a), NativeSurface::Cpu(b)) => a.planes[0].data != b.planes[0].data,
            _ => panic!("expected cpu surface"),
        };
        assert!(pts_differ, "frames must differ");
        c.stop().unwrap();
    }

    #[test]
    fn static_mode_only_sends_first_frame() {
        let mut c = PatternCapturer::new(64, 48, 240, true);
        c.start(&CaptureConfig::new(64, 48)).unwrap();
        assert!(c.next_frame(Duration::from_millis(500)).unwrap().is_some());
        // Subsequent waits time out with Ok(None).
        let t0 = Instant::now();
        let none = c.next_frame(Duration::from_millis(20)).unwrap();
        assert!(none.is_none());
        assert!(t0.elapsed() >= Duration::from_millis(15));
    }

    #[test]
    fn timeout_before_first_frame_is_none() {
        let mut c = PatternCapturer::new(64, 48, 1, false); // 1 fps = 1 s interval
        let mut cfg = CaptureConfig::new(64, 48);
        cfg.fps = 1;
        c.start(&cfg).unwrap();
        // First frame is due immediately, so it arrives.
        assert!(c.next_frame(Duration::from_millis(50)).unwrap().is_some());
        // Second frame is 1 s away; a 20 ms wait times out cleanly.
        assert!(c.next_frame(Duration::from_millis(20)).unwrap().is_none());
    }

    #[test]
    fn encoder_outputs_headers_and_keyframes() {
        let mut enc = PatternEncoder::new();
        let mut c = PatternCapturer::new(32, 32, 60, false);
        c.start(&CaptureConfig::new(32, 32)).unwrap();
        let frame = c.next_frame(Duration::from_millis(100)).unwrap().unwrap();
        assert!(matches!(
            enc.encode(&frame, false),
            Err(Error::InvalidState(_))
        ));
        enc.configure(&EncoderConfig::new(sr_core::Codec::H264, 32, 32, 60, 5000))
            .unwrap();
        let e0 = enc.encode(&frame, false).unwrap().unwrap();
        let e1 = enc.encode(&frame, false).unwrap().unwrap();
        let e2 = enc.encode(&frame, true).unwrap().unwrap();
        assert_eq!(e0.frame_id, 0);
        assert!(e0.keyframe, "first frame must be a keyframe");
        assert!(!e1.keyframe);
        assert!(e2.keyframe);
        assert_eq!(e1.frame_id, 1);
        assert_eq!(e2.frame_id, 2);
        assert_eq!(e0.data.len(), PATTERN_HEADER_LEN);
        let (id, pts, w, h, key) = frame_pts(&e0.data);
        assert_eq!((id, pts, w, h, key), (0, frame.pts_us, 32, 32, true));
        assert!(enc
            .set_bitrate(0)
            .unwrap_err()
            .to_string()
            .contains("non-zero"));
        assert!(enc.set_bitrate(3000).is_ok());
        assert!(enc.set_fps(30).is_ok());
        assert!(enc.set_fps(0).is_err());
        assert!(enc.caps().supports_codec(sr_core::Codec::H264));
    }

    fn pixel(cpu: &CpuFrame, x: usize, y: usize) -> [u8; 4] {
        let stride = cpu.planes[0].stride;
        let i = y * stride + x * 4;
        let d = &cpu.planes[0].data;
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    #[test]
    fn drawn_pattern_has_bar_bits_and_wraps() {
        let mut c = PatternCapturer::new(64, 32, 240, false);
        c.start(&CaptureConfig::new(64, 32)).unwrap();
        // frame_id 0: bar at x=0..32 is white; its bit block is dark (all 0).
        let f0 = c.render_frame(0).unwrap();
        let NativeSurface::Cpu(cpu0) = &f0.surface else {
            panic!()
        };
        assert_eq!(pixel(cpu0, 10, 20), [255, 255, 255, 255]);
        assert_eq!(pixel(cpu0, 10, 4), [40, 40, 40, 255]);
        // Outside the bar the gradient background is intact.
        let bg = pixel(cpu0, 50, 20);
        assert_eq!(bg[2], 64);
        assert_eq!(bg[3], 255);
        assert_ne!(bg, [255, 255, 255, 255]);
        // frame_id 7 -> bar_x = 56, bar wraps to x=0..24.
        let f7 = c.render_frame(7).unwrap();
        let NativeSurface::Cpu(cpu7) = &f7.surface else {
            panic!()
        };
        assert_eq!(pixel(cpu7, 0, 20), [255, 255, 255, 255]);
        assert_eq!(pixel(cpu7, 23, 20), [255, 255, 255, 255]);
        assert_eq!(pixel(cpu7, 56, 20), [255, 255, 255, 255]);
        assert_eq!(pixel(cpu7, 63, 20), [255, 255, 255, 255]);
        assert_ne!(pixel(cpu7, 30, 20), [255, 255, 255, 255]);
        let _ = c.stop();
    }

    #[test]
    fn drawn_frame_id_block_marks_one_bits() {
        let mut c = PatternCapturer::new(160, 48, 240, false);
        c.start(&CaptureConfig::new(160, 48)).unwrap();
        // frame_id 1: bit 31 (x = 15*8 = 120..128, y = 8..16) is white.
        let f = c.render_frame(1).unwrap();
        let NativeSurface::Cpu(cpu) = &f.surface else {
            panic!()
        };
        assert_eq!(pixel(cpu, 124, 12), [255, 255, 255, 255]); // bit 31 = 1
        assert_eq!(pixel(cpu, 4, 4), [40, 40, 40, 255]); // bit 0 = 0
        let _ = c.stop();
    }

    #[test]
    fn render_frame_requires_started_capturer() {
        let mut c = PatternCapturer::new(32, 32, 60, false);
        assert!(matches!(c.render_frame(0), Err(Error::InvalidState(_))));
        c.start(&CaptureConfig::new(32, 32)).unwrap();
        assert!(c.render_frame(3).is_ok());
        c.stop().unwrap();
        assert!(c.render_frame(4).is_err());
    }

    #[test]
    fn restart_resets_frames_and_encoder_reconfigure_resets_ids() {
        let mut c = PatternCapturer::new(32, 32, 240, false);
        let cfg = CaptureConfig::new(32, 32);
        c.start(&cfg).unwrap();
        assert!(c.next_frame(Duration::from_millis(100)).unwrap().is_some());
        assert!(c.next_frame(Duration::from_millis(100)).unwrap().is_some());
        c.stop().unwrap();
        assert!(matches!(
            c.next_frame(Duration::from_millis(1)),
            Err(Error::InvalidState(_))
        ));
        c.start(&cfg).unwrap();
        assert!(c.next_frame(Duration::from_millis(100)).unwrap().is_some());
        // Encoder reconfigure resets the frame counter to 0.
        let mut enc = PatternEncoder::new();
        let e_cfg = EncoderConfig::new(sr_core::Codec::H264, 32, 32, 60, 4000);
        enc.configure(&e_cfg).unwrap();
        let mut cap = PatternCapturer::new(32, 32, 60, false);
        cap.start(&CaptureConfig::new(32, 32)).unwrap();
        let frame = cap.next_frame(Duration::from_millis(100)).unwrap().unwrap();
        let e0 = enc.encode(&frame, false).unwrap().unwrap();
        let e1 = enc.encode(&frame, false).unwrap().unwrap();
        assert_eq!((e0.frame_id, e1.frame_id), (0, 1));
        enc.configure(&e_cfg).unwrap();
        let again = enc.encode(&frame, false).unwrap().unwrap();
        assert_eq!(again.frame_id, 0);
        assert!(again.keyframe);
        // Frame ids wrap without panicking and the keyframe bit stays valid.
        enc.frame_id = u32::MAX;
        let last = enc.encode(&frame, false).unwrap().unwrap();
        assert_eq!(last.frame_id, u32::MAX);
        assert!(!last.keyframe);
        let wrapped = enc.encode(&frame, false).unwrap().unwrap();
        assert_eq!(wrapped.frame_id, 0);
    }

    #[test]
    fn zero_timeout_does_not_wait_between_frames() {
        let mut c = PatternCapturer::new(32, 32, 1, false);
        c.start(&CaptureConfig {
            fps: 1,
            ..CaptureConfig::new(32, 32)
        })
        .unwrap();
        assert!(c.next_frame(Duration::ZERO).unwrap().is_some());
        let t0 = Instant::now();
        assert!(c.next_frame(Duration::ZERO).unwrap().is_none());
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert_eq!(c.frame_interval(), Duration::from_secs(1));
    }

    #[test]
    fn pattern_surface_is_bgra_and_valid() {
        let mut c = PatternCapturer::new(64, 48, 240, false);
        c.start(&CaptureConfig::new(64, 48)).unwrap();
        let f = c.next_frame(Duration::from_millis(500)).unwrap().unwrap();
        match f.surface {
            NativeSurface::Cpu(cpu) => {
                assert_eq!(cpu.planes.len(), 1);
                assert_eq!(cpu.planes[0].stride, 64 * 4);
                assert_eq!(cpu.planes[0].data.len(), 64 * 48 * 4);
            }
            _ => panic!("expected cpu surface"),
        }
    }
}
