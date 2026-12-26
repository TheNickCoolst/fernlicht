//! Adaptive quality controller (design §3).
//!
//! Maps `TargetRate` + `ContentSignal` to a `QualitySetting` with
//! hysteresis. Deterministic: no time source inside.

use crate::estimator::TargetRate;

/// Signals from the host pipeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentSignal {
    /// Sum of damage area / screen area, 0..1.
    pub damage_ratio: f32,
    /// Last encoded frame size in bytes.
    pub frame_bytes: u32,
    /// Scene change reported by the encoder.
    pub scene_change: bool,
    /// Milliseconds since the last damage.
    pub idle_ms: u32,
    /// Loss fraction (0..1) from the receiver feedback.
    pub loss_ppm: f32,
}

impl Default for ContentSignal {
    fn default() -> Self {
        ContentSignal {
            damage_ratio: 0.0,
            frame_bytes: 0,
            scene_change: false,
            idle_ms: 0,
            loss_ppm: 0.0,
        }
    }
}

/// Output quality setting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualitySetting {
    pub bitrate_bps: u32,
    pub fps: u8,
    /// Resolution scale: 100, 85, 75, 62, 50.
    pub scale_pct: u8,
    pub fec_ratio: f32,
    pub request_keyframe: bool,
}

/// Configuration knobs (design §3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityConfig {
    /// Idle when `idle_ms > idle_threshold_ms` and `damage_ratio == 0`.
    pub idle_threshold_ms: u32,
    /// Static content clamps fps into `static_fps_min..=static_fps_max`.
    pub static_fps_min: u8,
    pub static_fps_max: u8,
    /// Motion content fps cap (up to display rate).
    pub motion_fps_cap: u8,
    /// Minimum fps for motion content.
    pub min_fps: u8,
    /// Scale ladder steps down: [100, 85, 75, 62, 50].
    pub scale_steps: [u8; 5],
    /// FEC cap.
    pub fec_max: f32,
    /// Hysteresis dwell (us) for normal knob changes.
    pub hysteresis_dwell_us: u64,
    /// Dwell (us) for scale changes.
    pub scale_dwell_us: u64,
}

impl Default for QualityConfig {
    fn default() -> Self {
        QualityConfig {
            idle_threshold_ms: 300,
            static_fps_min: 1,
            static_fps_max: 5,
            motion_fps_cap: 60,
            min_fps: 24,
            scale_steps: [100, 85, 75, 62, 50],
            fec_max: 0.5,
            hysteresis_dwell_us: 400_000,
            scale_dwell_us: 1_000_000,
        }
    }
}

/// Adaptive quality controller.
pub struct AdaptiveQuality {
    cfg: QualityConfig,
    current: QualitySetting,
    last_change_us: Option<u64>,
}

impl AdaptiveQuality {
    pub fn new(cfg: QualityConfig) -> Self {
        AdaptiveQuality {
            cfg,
            current: QualitySetting {
                bitrate_bps: crate::estimator::INITIAL_BITRATE_BPS,
                fps: 24,
                scale_pct: 100,
                fec_ratio: 0.0,
                request_keyframe: false,
            },
            last_change_us: None,
        }
    }

    pub fn config(&self) -> &QualityConfig {
        &self.cfg
    }

    pub fn current(&self) -> QualitySetting {
        self.current
    }

    /// Update; returns `Some(setting)` only on change (plus the one-shot
    /// keyframe flag).
    pub fn update(
        &mut self,
        now_us: u64,
        rate: TargetRate,
        content: ContentSignal,
    ) -> Option<QualitySetting> {
        let mut s = self.current;

        // Rule 1: idle.
        if content.idle_ms > self.cfg.idle_threshold_ms && content.damage_ratio == 0.0 {
            s.fps = 0;
            s.bitrate_bps = rate.bitrate_bps.min(100_000);
            if content.idle_ms > 3_000 {
                s.request_keyframe = true;
            }
        } else if content.damage_ratio < 0.005 {
            // Rule 2: static-ish -> step fps down (one step at a time).
            if s.fps > self.cfg.static_fps_max {
                s.fps = self.cfg.static_fps_max;
            }
            if s.fps > self.cfg.static_fps_min && s.fps > 1 {
                s.fps = s.fps.saturating_sub(1).max(self.cfg.static_fps_min);
            }
        } else {
            // Rule 3: motion -> fps to cap; bitrate short -> scale down one
            // step (scale changes respect the longer dwell).
            if s.fps < self.cfg.motion_fps_cap {
                s.fps = self.cfg.motion_fps_cap;
            }
            if s.fps < self.cfg.min_fps {
                s.fps = self.cfg.min_fps;
            }
            let needed = s.fps as u32 * 1500; // rough bytes per fps at min scale
            if rate.bitrate_bps < needed && s.scale_pct > self.cfg.scale_steps[4] {
                s.scale_pct = s.scale_pct.saturating_sub(1);
                if s.scale_pct == self.cfg.scale_steps[4] {
                    s.fps = s.fps.saturating_sub(1).max(self.cfg.min_fps);
                }
            }
        }

        // Rule 4: FEC from loss (design: only when rtt_us > 60 ms; we use
        // the loss signal directly).
        if content.loss_ppm > 0.005 {
            let f = ((content.loss_ppm - 0.005) * 3.0).clamp(0.0, self.cfg.fec_max);
            if (f - s.fec_ratio).abs() > f32::EPSILON {
                s.fec_ratio = f;
            }
        }

        // Hysteresis: at most one knob step per dwell.
        let dwell = if s.scale_pct != self.current.scale_pct {
            self.cfg.scale_dwell_us
        } else {
            self.cfg.hysteresis_dwell_us
        };
        if s != self.current && self.dwell_ok(now_us, dwell) {
            self.current = s;
            self.last_change_us = Some(now_us);
            return Some(s);
        }
        None
    }

    fn dwell_ok(&self, now_us: u64, dwell_us: u64) -> bool {
        match self.last_change_us {
            None => true,
            Some(t) => now_us.saturating_sub(t) >= dwell_us,
        }
    }
}
