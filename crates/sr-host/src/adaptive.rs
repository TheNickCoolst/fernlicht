//! Adaptive quality fallback until `sr-congestion` lands.
//!
//! Consumes receiver feedback samples (loss permille, RTT) and frame-loss
//! events, and emits [`QualityCommand`]s with hysteresis:
//! * loss >= `loss_high_permille` for `down_steps` consecutive samples: reduce
//!   bitrate by `down_percent`; at double the high threshold also reduce fps.
//! * loss <= `loss_low_permille` for `up_steps` consecutive samples: raise
//!   bitrate by `up_percent` and recover fps towards `max_fps`.
//! * keyframe loss forces a keyframe immediately (no rate change).
//!
//! When it lands, this module becomes a thin adapter around its controller
//! while keeping the same [`QualityCommand`] output.

/// Tuning knobs for the fallback controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveConfig {
    /// Lower bitrate bound in kbit/s.
    pub min_bitrate_kbps: u32,
    /// Upper bitrate bound in kbit/s.
    pub max_bitrate_kbps: u32,
    /// Lower fps bound.
    pub min_fps: u32,
    /// Upper fps bound.
    pub max_fps: u32,
    /// Loss threshold (permille) that triggers a reduction.
    pub loss_high_permille: u32,
    /// Loss threshold (permille) at or below which we probe upwards.
    pub loss_low_permille: u32,
    /// Consecutive high-loss samples before reducing.
    pub down_steps: u32,
    /// Consecutive low-loss samples before increasing.
    pub up_steps: u32,
    /// Bitrate increase step in percent.
    pub up_percent: u32,
    /// Bitrate decrease step in percent.
    pub down_percent: u32,
}

impl Default for AdaptiveConfig {
    fn default() -> Self {
        AdaptiveConfig {
            min_bitrate_kbps: 1_000,
            max_bitrate_kbps: 50_000,
            min_fps: 15,
            max_fps: 60,
            loss_high_permille: 50, // 5 %
            loss_low_permille: 10,  // 1 %
            down_steps: 2,
            up_steps: 10,
            up_percent: 5,
            down_percent: 20,
        }
    }
}

/// One receiver feedback sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FeedbackSample {
    /// Packet loss in permille (0..=1000).
    pub loss_permille: u32,
    /// Round-trip time in milliseconds (0 = unknown).
    pub rtt_ms: u32,
}

/// Command to apply to the encoder/capture pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QualityCommand {
    /// New bitrate in kbit/s, when it changed.
    pub bitrate_kbps: Option<u32>,
    /// New fps, when it changed.
    pub fps: Option<u32>,
    /// Request a keyframe.
    pub keyframe: bool,
}

impl QualityCommand {
    /// True when the command carries no change.
    pub fn is_empty(&self) -> bool {
        self.bitrate_kbps.is_none() && self.fps.is_none() && !self.keyframe
    }
}

/// Loss-based adaptive controller fallback.
#[derive(Debug, Clone)]
pub struct AdaptiveQuality {
    cfg: AdaptiveConfig,
    bitrate_kbps: u32,
    fps: u32,
    high_count: u32,
    low_count: u32,
    loss_permille: u32,
    rtt_ms: u32,
}

impl AdaptiveQuality {
    /// Create a controller starting at the given bitrate and fps (clamped to
    /// the configured bounds).
    pub fn new(cfg: AdaptiveConfig, start_bitrate_kbps: u32, start_fps: u32) -> Self {
        let max_fps = cfg.max_fps.max(cfg.min_fps);
        let max_bitrate = cfg.max_bitrate_kbps.max(cfg.min_bitrate_kbps);
        AdaptiveQuality {
            cfg: AdaptiveConfig {
                max_fps,
                max_bitrate_kbps: max_bitrate,
                ..cfg
            },
            bitrate_kbps: start_bitrate_kbps.clamp(cfg.min_bitrate_kbps, max_bitrate),
            fps: start_fps.clamp(cfg.min_fps, max_fps),
            high_count: 0,
            low_count: 0,
            loss_permille: 0,
            rtt_ms: 0,
        }
    }

    /// Process one feedback sample. Returns a command only when a threshold
    /// with hysteresis fires.
    pub fn on_feedback(&mut self, sample: &FeedbackSample) -> Option<QualityCommand> {
        self.loss_permille = sample.loss_permille.min(1000);
        self.rtt_ms = sample.rtt_ms;
        if self.loss_permille >= self.cfg.loss_high_permille {
            self.low_count = 0;
            self.high_count = self.high_count.saturating_add(1);
            if self.high_count >= self.cfg.down_steps {
                self.high_count = 0;
                let mut cmd = QualityCommand::default();
                let reduced = (self.bitrate_kbps * (100u32.saturating_sub(self.cfg.down_percent))
                    / 100)
                    .max(self.cfg.min_bitrate_kbps);
                if reduced < self.bitrate_kbps {
                    self.bitrate_kbps = reduced;
                    cmd.bitrate_kbps = Some(reduced);
                }
                if self.loss_permille >= self.cfg.loss_high_permille.saturating_mul(2) {
                    let new_fps = (self.fps * 80 / 100).max(self.cfg.min_fps);
                    if new_fps < self.fps {
                        self.fps = new_fps;
                        cmd.fps = Some(new_fps);
                    }
                }
                if !cmd.is_empty() {
                    return Some(cmd);
                }
            }
            return None;
        }
        if self.loss_permille <= self.cfg.loss_low_permille {
            self.high_count = 0;
            self.low_count = self.low_count.saturating_add(1);
            if self.low_count >= self.cfg.up_steps {
                self.low_count = 0;
                let mut cmd = QualityCommand::default();
                let raised = (self.bitrate_kbps * (100 + self.cfg.up_percent) / 100)
                    .min(self.cfg.max_bitrate_kbps);
                if raised > self.bitrate_kbps {
                    self.bitrate_kbps = raised;
                    cmd.bitrate_kbps = Some(raised);
                }
                if self.fps < self.cfg.max_fps {
                    let new_fps = ((self.fps * 110 / 100) + 1).min(self.cfg.max_fps);
                    self.fps = new_fps;
                    cmd.fps = Some(new_fps);
                }
                if !cmd.is_empty() {
                    return Some(cmd);
                }
            }
            return None;
        }
        // Between thresholds: no change, reset both streak counters.
        self.high_count = 0;
        self.low_count = 0;
        None
    }

    /// Handle a lost frame. A lost keyframe always forces a new keyframe
    /// immediately; a lost delta frame is left to NACK/FEC recovery.
    pub fn on_frame_lost(&mut self, keyframe: bool) -> Option<QualityCommand> {
        if keyframe {
            Some(QualityCommand {
                bitrate_kbps: None,
                fps: None,
                keyframe: true,
            })
        } else {
            None
        }
    }

    /// Current (bitrate_kbps, fps).
    pub fn current(&self) -> (u32, u32) {
        (self.bitrate_kbps, self.fps)
    }

    /// Last observed loss in permille.
    pub fn loss_permille(&self) -> u32 {
        self.loss_permille
    }

    /// Last observed RTT in milliseconds.
    pub fn rtt_ms(&self) -> u32 {
        self.rtt_ms
    }

    /// Reset state for a new session.
    pub fn reset(&mut self, start_bitrate_kbps: u32, start_fps: u32) {
        self.bitrate_kbps =
            start_bitrate_kbps.clamp(self.cfg.min_bitrate_kbps, self.cfg.max_bitrate_kbps);
        self.fps = start_fps.clamp(self.cfg.min_fps, self.cfg.max_fps);
        self.high_count = 0;
        self.low_count = 0;
        self.loss_permille = 0;
        self.rtt_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AdaptiveConfig {
        AdaptiveConfig {
            min_bitrate_kbps: 1000,
            max_bitrate_kbps: 10_000,
            min_fps: 15,
            max_fps: 60,
            ..AdaptiveConfig::default()
        }
    }

    #[test]
    fn clean_link_stays_put_at_max() {
        let mut a = AdaptiveQuality::new(cfg(), 10_000, 60);
        for _ in 0..100 {
            assert_eq!(
                a.on_feedback(&FeedbackSample {
                    loss_permille: 0,
                    rtt_ms: 5
                }),
                None
            );
        }
        assert_eq!(a.current(), (10_000, 60));
    }

    #[test]
    fn high_loss_reduces_after_hysteresis() {
        let mut a = AdaptiveQuality::new(cfg(), 5000, 60);
        let high = FeedbackSample {
            loss_permille: 80,
            rtt_ms: 20,
        };
        assert_eq!(a.on_feedback(&high), None); // 1st sample below down_steps
        let cmd = a.on_feedback(&high).expect("2nd sample fires");
        assert_eq!(cmd.bitrate_kbps, Some(4000));
        assert_eq!(cmd.fps, None);
        assert!(!cmd.keyframe);
        assert_eq!(a.current(), (4000, 60));
    }

    #[test]
    fn severe_loss_also_reduces_fps() {
        let mut a = AdaptiveQuality::new(cfg(), 5000, 60);
        let severe = FeedbackSample {
            loss_permille: 150,
            rtt_ms: 30,
        };
        assert_eq!(a.on_feedback(&severe), None);
        let cmd = a.on_feedback(&severe).unwrap();
        assert_eq!(cmd.bitrate_kbps, Some(4000));
        assert_eq!(cmd.fps, Some(48));
    }

    #[test]
    fn moderate_loss_resets_streak() {
        let mut a = AdaptiveQuality::new(cfg(), 5000, 60);
        let high = FeedbackSample {
            loss_permille: 80,
            rtt_ms: 20,
        };
        let mid = FeedbackSample {
            loss_permille: 30,
            rtt_ms: 20,
        };
        assert_eq!(a.on_feedback(&high), None);
        assert_eq!(a.on_feedback(&mid), None);
        assert_eq!(a.on_feedback(&high), None);
        assert_eq!(a.current(), (5000, 60));
    }

    #[test]
    fn clean_link_raises_bitrate_and_fps() {
        let mut a = AdaptiveQuality::new(cfg(), 2000, 30);
        let low = FeedbackSample {
            loss_permille: 0,
            rtt_ms: 4,
        };
        for _ in 0..9 {
            assert_eq!(a.on_feedback(&low), None);
        }
        let cmd = a.on_feedback(&low).expect("10th clean sample");
        assert_eq!(cmd.bitrate_kbps, Some(2100));
        assert_eq!(cmd.fps, Some(34));
        assert!(!cmd.keyframe);
    }

    #[test]
    fn bounds_are_respected() {
        let mut a = AdaptiveQuality::new(cfg(), 1000, 15);
        let high = FeedbackSample {
            loss_permille: 200,
            rtt_ms: 50,
        };
        for _ in 0..20 {
            a.on_feedback(&high);
        }
        assert_eq!(a.current(), (1000, 15));
        let mut b = AdaptiveQuality::new(cfg(), 1000, 15);
        let low = FeedbackSample {
            loss_permille: 0,
            rtt_ms: 1,
        };
        for _ in 0..2_000 {
            b.on_feedback(&low);
        }
        assert_eq!(b.current(), (10_000, 60));
    }

    #[test]
    fn keyframe_loss_forces_keyframe() {
        let mut a = AdaptiveQuality::new(cfg(), 5000, 60);
        assert_eq!(a.on_frame_lost(false), None);
        let cmd = a.on_frame_lost(true).unwrap();
        assert!(cmd.keyframe);
        assert_eq!(cmd.bitrate_kbps, None);
        assert_eq!(cmd.fps, None);
        assert!(!cmd.is_empty());
        assert!(QualityCommand::default().is_empty());
    }

    #[test]
    fn reset_and_clamping() {
        let mut a = AdaptiveQuality::new(cfg(), 99_999, 240);
        assert_eq!(a.current(), (10_000, 60));
        let _ = a.on_feedback(&FeedbackSample {
            loss_permille: 100,
            rtt_ms: 10,
        });
        a.reset(3000, 45);
        assert_eq!(a.current(), (3000, 45));
        assert_eq!(a.loss_permille(), 0);
    }
}
