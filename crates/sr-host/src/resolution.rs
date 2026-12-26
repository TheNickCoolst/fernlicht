//! Adaptive resolution scaling (dynamic resolution).
//!
//! Sunshine/Moonlight keep the stream usable on slow links by lowering bitrate
//! and fps; a third lever is the encoded resolution itself. At low bitrates a
//! 1080p frame gets so few bits per pixel that it turns into a blocky mess,
//! while the same bits at 720p or 540p look clean. This module picks the
//! largest resolution from a fixed scale ladder that the current bitrate can
//! support at the target fps, with hysteresis so it does not flap.
//!
//! It is pure logic: the control plane feeds `(bitrate_kbps, fps)` samples and
//! gets an optional new [`Resolution`]. The pipeline applies it by restarting
//! the capturer and reconfiguring the encoder at the new size (which also
//! produces a fresh keyframe, so the client always has a clean restart point).
//!
//! ## Model
//!
//! A frame needs roughly `bpp_milli / 1000` bits per pixel, so
//! `required_kbps = width * height * fps * bpp_milli / 1_000_000`.
//! The default `bpp_milli = 90` (0.09 bit/pixel) means 1080p60 asks for
//! about 11.2 Mbit/s, 720p60 for about 5.0 Mbit/s, 540p60 for about
//! 2.8 Mbit/s. Dimensions always come from the base aspect ratio and are
//! rounded down to even numbers (4:2:0 encoders require even sizes) and
//! clamped to the configured minimum.

use sr_core::Resolution;

/// Scale ladder in permille of the base resolution, largest first.
pub const DEFAULT_LADDER_PERMILLE: [u16; 5] = [1000, 750, 625, 500, 375];

/// Tuning knobs for [`ResolutionPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionPolicyConfig {
    /// Capture resolution at scale 1000 (the full size).
    pub base_width: u32,
    /// Capture resolution height at scale 1000.
    pub base_height: u32,
    /// Smallest allowed width (even, at least 16).
    pub min_width: u32,
    /// Smallest allowed height (even, at least 16).
    pub min_height: u32,
    /// Target bits per pixel in thousandths (90 = 0.09 bit/pixel).
    pub bpp_milli: u32,
    /// Scale ladder in permille of the base size, largest first, ending at
    /// or above the minimum size.
    pub ladder_permille: Vec<u16>,
    /// Consecutive samples that ask for a smaller resolution before scaling
    /// down (1 = react on the first sample).
    pub down_steps: u32,
    /// Consecutive samples that allow a larger resolution before scaling up.
    pub up_steps: u32,
}

impl ResolutionPolicyConfig {
    /// Default policy for a base resolution: `bpp_milli = 90`, ladder
    /// [`DEFAULT_LADDER_PERMILLE`], minimum 640x360 (or the base size when it
    /// is smaller), scale down after 2 samples, scale up after 6.
    pub fn new(base_width: u32, base_height: u32) -> Self {
        let base_width = base_width.max(16) & !1;
        let base_height = base_height.max(16) & !1;
        ResolutionPolicyConfig {
            base_width,
            base_height,
            min_width: base_width.min(640) & !1,
            min_height: base_height.min(360) & !1,
            bpp_milli: 90,
            ladder_permille: DEFAULT_LADDER_PERMILLE.to_vec(),
            down_steps: 2,
            up_steps: 6,
        }
    }
}

/// Resolution of the base capture size at `scale_permille` of full size.
///
/// Always even on both axes and never below `min_width` x `min_height` (nor
/// above the base size).
pub fn scaled_resolution(
    base_width: u32,
    base_height: u32,
    scale_permille: u16,
    min_width: u32,
    min_height: u32,
) -> Resolution {
    let base_w = base_width.max(16) & !1;
    let base_h = base_height.max(16) & !1;
    let min_w = (min_width.max(16) & !1).min(base_w);
    let min_h = (min_height.max(16) & !1).min(base_h);
    let scale = scale_permille as u64;
    if scale >= 1000 {
        return Resolution::new(base_w, base_h);
    }
    let w = ((base_w as u64 * scale / 1000) as u32) & !1;
    let h = ((base_h as u64 * scale / 1000) as u32) & !1;
    Resolution::new(w.clamp(min_w, base_w), h.clamp(min_h, base_h))
}

/// Bitrate in kbit/s needed to encode `res` at `fps` with `bpp_milli` bits per
/// pixel (thousandths).
pub fn required_kbps(res: Resolution, fps: u32, bpp_milli: u32) -> u32 {
    let bits = res.pixels() as u128 * fps.max(1) as u128 * bpp_milli as u128;
    (bits / 1_000_000).min(u32::MAX as u128) as u32
}

/// Picks the encoded resolution for the current bitrate and fps with
/// hysteresis.
#[derive(Debug, Clone)]
pub struct ResolutionPolicy {
    cfg: ResolutionPolicyConfig,
    ladder: Vec<Resolution>,
    current_index: usize,
    down_count: u32,
    up_count: u32,
}

impl ResolutionPolicy {
    /// Create a policy starting at the full base resolution.
    pub fn new(cfg: ResolutionPolicyConfig) -> Self {
        let mut cfg = cfg;
        cfg.base_width = cfg.base_width.max(16) & !1;
        cfg.base_height = cfg.base_height.max(16) & !1;
        cfg.min_width = cfg.min_width.max(16) & !1;
        cfg.min_height = cfg.min_height.max(16) & !1;
        if cfg.down_steps == 0 {
            cfg.down_steps = 1;
        }
        if cfg.up_steps == 0 {
            cfg.up_steps = 1;
        }
        let mut ladder: Vec<Resolution> = cfg
            .ladder_permille
            .iter()
            .map(|&s| {
                scaled_resolution(
                    cfg.base_width,
                    cfg.base_height,
                    s,
                    cfg.min_width,
                    cfg.min_height,
                )
            })
            .collect();
        if ladder.is_empty() {
            ladder.push(Resolution::new(cfg.base_width, cfg.base_height));
        }
        // Ladder must be strictly descending or equal; drop duplicates and
        // anything larger than a previous entry so index order is monotonic.
        let mut cleaned: Vec<Resolution> = Vec::with_capacity(ladder.len());
        for r in ladder {
            match cleaned.last() {
                Some(prev) if r.pixels() >= prev.pixels() => {}
                _ => cleaned.push(r),
            }
        }
        if cleaned.is_empty() {
            cleaned.push(Resolution::new(cfg.base_width, cfg.base_height));
        }
        ResolutionPolicy {
            cfg,
            ladder: cleaned,
            current_index: 0,
            down_count: 0,
            up_count: 0,
        }
    }

    /// Resolution of the current ladder step (starts at the full base size).
    pub fn current(&self) -> Resolution {
        self.ladder[self.current_index]
    }

    /// Ladder of resolutions, largest first.
    pub fn ladder(&self) -> &[Resolution] {
        &self.ladder
    }

    /// Index of the largest ladder entry whose required bitrate fits in
    /// `bitrate_kbps` at `fps`; the last (smallest) entry when none fits.
    pub fn target_index(&self, bitrate_kbps: u32, fps: u32) -> usize {
        for (i, &res) in self.ladder.iter().enumerate() {
            if required_kbps(res, fps, self.cfg.bpp_milli) <= bitrate_kbps {
                return i;
            }
        }
        self.ladder.len() - 1
    }

    /// Feed one `(bitrate_kbps, fps)` sample. Returns the new resolution when
    /// the hysteresis thresholds fire, else `None`.
    pub fn on_sample(&mut self, bitrate_kbps: u32, fps: u32) -> Option<Resolution> {
        let target = self.target_index(bitrate_kbps, fps);
        if target == self.current_index {
            self.down_count = 0;
            self.up_count = 0;
            return None;
        }
        if target > self.current_index {
            // Need a smaller resolution.
            self.up_count = 0;
            self.down_count = self.down_count.saturating_add(1);
            if self.down_count >= self.cfg.down_steps {
                self.down_count = 0;
                self.current_index = target;
                return Some(self.current());
            }
        } else {
            // Room for a larger resolution.
            self.down_count = 0;
            self.up_count = self.up_count.saturating_add(1);
            if self.up_count >= self.cfg.up_steps {
                self.up_count = 0;
                self.current_index = target;
                return Some(self.current());
            }
        }
        None
    }

    /// Reset to the full base resolution and clear hysteresis counters.
    pub fn reset(&mut self) {
        self.current_index = 0;
        self.down_count = 0;
        self.up_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ResolutionPolicyConfig {
        ResolutionPolicyConfig::new(1920, 1080)
    }

    #[test]
    fn scaled_resolution_preserves_aspect_and_even_dims() {
        let r = scaled_resolution(1920, 1080, 750, 640, 360);
        assert_eq!(r, Resolution::new(1440, 810));
        let r = scaled_resolution(1920, 1080, 500, 640, 360);
        assert_eq!(r, Resolution::new(960, 540));
        let r = scaled_resolution(1920, 1080, 375, 640, 360);
        assert_eq!(r, Resolution::new(720, 404));
        // Odd base sizes are rounded to even.
        let r = scaled_resolution(1281, 721, 1000, 640, 360);
        assert_eq!(r, Resolution::new(1280, 720));
        for &s in &DEFAULT_LADDER_PERMILLE {
            let r = scaled_resolution(1280, 720, s, 640, 360);
            assert_eq!(r.width % 2, 0);
            assert_eq!(r.height % 2, 0);
            assert!(r.width >= 640 && r.height >= 360);
        }
    }

    #[test]
    fn scaled_resolution_clamps_to_minimum() {
        let r = scaled_resolution(1920, 1080, 100, 640, 360);
        assert_eq!(r, Resolution::new(640, 360));
        // Minimum never exceeds the base.
        let r = scaled_resolution(320, 240, 500, 640, 360);
        assert_eq!(r, Resolution::new(320, 240));
    }

    #[test]
    fn required_kbps_matches_1080p_reference() {
        // 0.09 bit/pixel at 1080p60 -> ~11.2 Mbit/s.
        let k = required_kbps(Resolution::new(1920, 1080), 60, 90);
        assert_eq!(k, 11_197);
        // 720p60 -> ~5.0 Mbit/s.
        assert_eq!(required_kbps(Resolution::new(1280, 720), 60, 90), 4_976);
        // Zero fps is treated as 1, never divides by zero or returns 0.
        assert!(required_kbps(Resolution::new(640, 360), 0, 90) > 0);
    }

    #[test]
    fn target_picks_largest_resolution_that_fits() {
        let p = ResolutionPolicy::new(cfg());
        assert_eq!(p.ladder().len(), 5);
        // Plenty of bitrate: full 1080p.
        assert_eq!(p.target_index(12_000, 60), 0);
        // 8 Mbit/s: 1080p needs 11.2, 1440x810 needs 6.3 -> 810p.
        assert_eq!(p.target_index(8_000, 60), 1);
        // 4 Mbit/s: 1080x608 needs 3.5 -> index 3.
        assert_eq!(p.target_index(4_000, 60), 3);
        // Starvation: clamp to the smallest ladder entry.
        assert_eq!(p.target_index(200, 60), 4);
        // Lower fps needs less bitrate, so the same bitrate allows more pixels.
        assert!(p.target_index(4_000, 30) < p.target_index(4_000, 60));
    }

    #[test]
    fn scales_down_after_hysteresis_and_starts_at_full_size() {
        let mut p = ResolutionPolicy::new(cfg());
        assert_eq!(p.current(), Resolution::new(1920, 1080));
        // 6 Mbit/s at 60 fps -> 1080p needs 11.2, 1440x810 needs 6.3 -> 594x... 960x540.
        let target = p.target_index(6_000, 60);
        assert_eq!(target, 2);
        assert_eq!(p.on_sample(6_000, 60), None, "1st sample below down_steps");
        let r = p.on_sample(6_000, 60).expect("2nd sample fires");
        assert_eq!(r, p.ladder()[2]);
        assert_eq!(p.current(), r);
        // No further change while the sample stays in the same band.
        assert_eq!(p.on_sample(6_000, 60), None);
    }

    #[test]
    fn scales_up_after_up_steps() {
        let mut p = ResolutionPolicy::new(cfg());
        // Drop to the smallest step.
        let mut res = None;
        for _ in 0..4 {
            if let Some(r) = p.on_sample(300, 60) {
                res = Some(r);
                break;
            }
        }
        assert_eq!(res, Some(p.ladder()[4]));
        // Clean samples: up_steps (6) are required.
        for _ in 0..5 {
            assert_eq!(p.on_sample(12_000, 60), None);
        }
        let r = p.on_sample(12_000, 60).expect("6th clean sample scales up");
        assert_eq!(r, Resolution::new(1920, 1080));
        assert_eq!(p.current(), r);
    }

    #[test]
    fn hysteresis_resets_on_band_change() {
        let mut p = ResolutionPolicy::new(cfg());
        let bad = 6_000; // target index 2
        let good = 12_000; // target index 0
        assert_eq!(p.on_sample(bad, 60), None);
        // Back to full-size band: down counter cleared.
        assert_eq!(p.on_sample(good, 60), None);
        assert_eq!(p.on_sample(bad, 60), None);
        assert_eq!(p.current(), Resolution::new(1920, 1080));
        // Up-hysteresis also resets when a bad sample interrupts it.
        let mut q = ResolutionPolicy::new(cfg());
        for _ in 0..4 {
            q.on_sample(300, 60);
        }
        let low = q.current();
        for _ in 0..5 {
            assert_eq!(q.on_sample(12_000, 60), None);
        }
        // One bad sample clears the 5 clean samples, then 6 fresh are needed.
        let _ = q.on_sample(300, 60);
        for _ in 0..5 {
            assert_eq!(q.on_sample(12_000, 60), None);
        }
        assert_eq!(q.current(), low);
        assert!(q.on_sample(12_000, 60).is_some());
    }

    #[test]
    fn reset_returns_to_base_and_clears_counters() {
        let mut p = ResolutionPolicy::new(cfg());
        p.on_sample(500, 60);
        p.on_sample(500, 60);
        assert!(p.current().width < 1920);
        p.reset();
        assert_eq!(p.current(), Resolution::new(1920, 1080));
        // Downsteps are counted from scratch after reset.
        assert_eq!(p.on_sample(500, 60), None);
        assert!(p.on_sample(500, 60).is_some());
    }

    #[test]
    fn small_base_never_upscales() {
        let mut p = ResolutionPolicy::new(ResolutionPolicyConfig::new(640, 360));
        assert_eq!(p.current(), Resolution::new(640, 360));
        for _ in 0..20 {
            assert_eq!(p.on_sample(100, 30), None);
        }
        assert_eq!(p.current(), Resolution::new(640, 360));
    }

    #[test]
    fn required_kbps_matches_u128_reference_and_saturates() {
        for (w, h, fps, bpp) in [
            (1920u32, 1080u32, 60u32, 90u32),
            (1280, 720, 30, 120),
            (640, 360, 144, 45),
            (16, 16, 1, 1),
        ] {
            let r = Resolution::new(w, h);
            let exact = ((w as u128 * h as u128) * fps as u128 * bpp as u128 / 1_000_000) as u32;
            assert_eq!(required_kbps(r, fps, bpp), exact);
        }
        // Huge inputs saturate to u32::MAX instead of overflowing or panicking.
        assert_eq!(
            required_kbps(
                Resolution::new(u32::MAX - 1, u32::MAX - 1),
                u32::MAX,
                u32::MAX
            ),
            u32::MAX
        );
        // Zero bits per pixel means "needs nothing".
        assert_eq!(required_kbps(Resolution::new(1920, 1080), 60, 0), 0);
        let p = ResolutionPolicy::new(cfg());
        let mut zero = ResolutionPolicyConfig::new(1920, 1080);
        zero.bpp_milli = 0;
        let pz = ResolutionPolicy::new(zero);
        assert_eq!(pz.target_index(0, 60), 0);
        assert_eq!(p.target_index(u32::MAX, 60), 0);
    }

    #[test]
    fn ladder_is_cleaned_and_scaled_monotonic() {
        let mut c = ResolutionPolicyConfig::new(1920, 1080);
        c.ladder_permille = vec![1000, 1000, 750, 1200, 500];
        let p = ResolutionPolicy::new(c);
        let ladder = p.ladder();
        // Duplicates and entries larger than the previous one are dropped.
        assert_eq!(ladder.len(), 3);
        assert!(ladder.windows(2).all(|w| w[0].pixels() > w[1].pixels()));
        // Empty ladder still yields a usable full-size single step.
        let mut c = ResolutionPolicyConfig::new(1280, 720);
        c.ladder_permille = Vec::new();
        let p = ResolutionPolicy::new(c);
        assert_eq!(p.ladder(), &[Resolution::new(1280, 720)]);
        // Deterministic pseudo-random sizes/scales stay even, in range and monotonic.
        let mut x: u32 = 0x9e37_79b9;
        for _ in 0..500 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let bw = 16 + (x % 4000) * 2;
            let bh = 16 + ((x >> 11) % 2000) * 2;
            let min_w = 16 + ((x >> 5) % 300) * 2;
            let min_h = 16 + ((x >> 9) % 200) * 2;
            let mut prev = Resolution::new(0, 0);
            for &scale in &[0u16, 1, 250, 375, 500, 625, 750, 999, 1000, 2000] {
                let r = scaled_resolution(bw, bh, scale, min_w, min_h);
                assert!(r.width.is_multiple_of(2) && r.height.is_multiple_of(2));
                assert!(r.width >= 16 && r.height >= 16);
                assert!(r.width <= bw && r.height <= bh);
                assert_eq!(r.width.min(bw), r.width);
                if scale <= 1000 && prev.width != 0 {
                    assert!(
                        r.width >= prev.width && r.height >= prev.height,
                        "bw={bw} bh={bh} scale={scale} prev={prev:?} r={r:?}"
                    );
                }
                if scale >= 1000 {
                    assert_eq!(r, Resolution::new(bw, bh));
                }
                prev = r;
            }
        }
    }

    #[test]
    fn zero_hysteresis_steps_act_like_one() {
        let mut c = cfg();
        c.down_steps = 0;
        c.up_steps = 0;
        let mut p = ResolutionPolicy::new(c);
        let low = p.on_sample(6_000, 60);
        assert!(low.is_some(), "down fires on the first sample");
        let up = p.on_sample(12_000, 60);
        assert_eq!(up, Some(Resolution::new(1920, 1080)));
    }

    #[test]
    fn custom_bpp_changes_ladder_fit() {
        let mut c = cfg();
        c.bpp_milli = 180; // twice the bits per pixel -> needs twice the bitrate
        let p = ResolutionPolicy::new(c);
        assert_eq!(p.target_index(12_000, 60), 2);
        let p2 = ResolutionPolicy::new(cfg());
        assert_eq!(p2.target_index(12_000, 60), 0);
    }
}
