//! Keyframe scheduling policy for low-latency streaming.
//!
//! Decides when the encoder should force a keyframe (`force_keyframe = true`).
//! The policy is pure Rust and stateless-ish: callers feed it events (frames
//! encoded, loss reported, scene change) and it returns a decision. This keeps
//! the VA-API encoder free of policy and makes the logic unit-testable.

/// Reason a keyframe was (or should be) forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyframeReason {
    /// First frame of a session.
    SessionStart,
    /// Periodic interval elapsed.
    Periodic,
    /// Receiver reported loss / decode failure.
    LossRecovery,
    /// Scene change or reference-frame invalidation.
    SceneChange,
    /// Explicit request (e.g. from the control channel).
    Requested,
    /// No keyframe needed.
    None,
}

/// Stateful keyframe scheduler.
#[derive(Debug, Clone)]
pub struct KeyframeScheduler {
    /// Interval between periodic keyframes, in microseconds. 0 disables.
    pub interval_us: u64,
    /// Minimum gap between forced keyframes, in microseconds (debounce).
    pub min_gap_us: u64,
    last_keyframe_us: Option<u64>,
    frames_since_keyframe: u32,
    /// Frames between periodic keyframes (alternative to time-based). 0 disables.
    pub frame_interval: u32,
}

impl Default for KeyframeScheduler {
    fn default() -> Self {
        Self {
            interval_us: 2_000_000, // 2 s
            min_gap_us: 100_000,    // 100 ms
            last_keyframe_us: None,
            frames_since_keyframe: 0,
            frame_interval: 0,
        }
    }
}

impl KeyframeScheduler {
    /// Create a scheduler with the given time interval (microseconds). 0 disables.
    pub fn new(interval_us: u64) -> Self {
        Self {
            interval_us,
            min_gap_us: Self::default().min_gap_us,
            last_keyframe_us: None,
            frames_since_keyframe: 0,
            frame_interval: Self::default().frame_interval,
        }
    }

    /// Reset state for a new session.
    pub fn reset(&mut self) {
        self.last_keyframe_us = None;
        self.frames_since_keyframe = 0;
    }

    /// Decide whether the frame at `pts_us` should be a keyframe.
    ///
    /// `force` overrides (explicit request / loss recovery). Returns the reason.
    pub fn decide(
        &mut self,
        pts_us: u64,
        force: bool,
        loss: bool,
        scene_change: bool,
    ) -> KeyframeReason {
        // First frame of session.
        if self.last_keyframe_us.is_none() {
            self.last_keyframe_us = Some(pts_us);
            self.frames_since_keyframe = 0;
            return KeyframeReason::SessionStart;
        }
        // Debounce: never force within min_gap of the last keyframe.
        // (last_keyframe_us is Some here: the None case returned above.)
        let last = self.last_keyframe_us.unwrap_or(0);
        let since = pts_us.saturating_sub(last);

        if force {
            if since >= self.min_gap_us {
                self.last_keyframe_us = Some(pts_us);
                self.frames_since_keyframe = 0;
                return KeyframeReason::Requested;
            }
            return KeyframeReason::None;
        }
        if loss {
            if since >= self.min_gap_us {
                self.last_keyframe_us = Some(pts_us);
                self.frames_since_keyframe = 0;
                return KeyframeReason::LossRecovery;
            }
            return KeyframeReason::None;
        }
        if scene_change {
            if since >= self.min_gap_us {
                self.last_keyframe_us = Some(pts_us);
                self.frames_since_keyframe = 0;
                return KeyframeReason::SceneChange;
            }
            return KeyframeReason::None;
        }
        // Periodic by time.
        if self.interval_us > 0 && since >= self.interval_us {
            self.last_keyframe_us = Some(pts_us);
            self.frames_since_keyframe = 0;
            return KeyframeReason::Periodic;
        }
        // Periodic by frame count.
        self.frames_since_keyframe += 1;
        if self.frame_interval > 0 && self.frames_since_keyframe >= self.frame_interval {
            self.last_keyframe_us = Some(pts_us);
            self.frames_since_keyframe = 0;
            return KeyframeReason::Periodic;
        }
        KeyframeReason::None
    }

    /// True when `decide` returned anything other than `None`.
    pub fn is_keyframe(reason: KeyframeReason) -> bool {
        reason != KeyframeReason::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_is_session_start() {
        let mut s = KeyframeScheduler::default();
        assert_eq!(
            s.decide(1000, false, false, false),
            KeyframeReason::SessionStart
        );
    }

    #[test]
    fn periodic_by_time() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        assert_eq!(s.decide(500_000, false, false, false), KeyframeReason::None);
        assert_eq!(
            s.decide(1_000_000, false, false, false),
            KeyframeReason::Periodic
        );
    }

    #[test]
    fn debounce_prevents_rapid_keyframes() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        // Force within min_gap (100ms) is suppressed.
        assert_eq!(s.decide(50_000, true, false, false), KeyframeReason::None);
    }

    #[test]
    fn loss_recovery() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        assert_eq!(
            s.decide(200_000, false, true, false),
            KeyframeReason::LossRecovery
        );
    }

    #[test]
    fn scene_change() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        assert_eq!(
            s.decide(200_000, false, false, true),
            KeyframeReason::SceneChange
        );
    }

    #[test]
    fn requested() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        assert_eq!(
            s.decide(200_000, true, false, false),
            KeyframeReason::Requested
        );
    }

    #[test]
    fn frame_interval() {
        let mut s = KeyframeScheduler {
            frame_interval: 3,
            ..KeyframeScheduler::default()
        };
        s.decide(0, false, false, false);
        assert_eq!(s.decide(1, false, false, false), KeyframeReason::None);
        assert_eq!(s.decide(2, false, false, false), KeyframeReason::None);
        assert_eq!(s.decide(3, false, false, false), KeyframeReason::Periodic);
    }

    #[test]
    fn zero_interval_disables_periodic_time() {
        let mut s = KeyframeScheduler {
            interval_us: 0,
            frame_interval: 0,
            ..KeyframeScheduler::default()
        };
        s.decide(0, false, false, false);
        // No periodic trigger; only explicit events.
        assert_eq!(
            s.decide(10_000_000, false, false, false),
            KeyframeReason::None
        );
    }

    #[test]
    fn min_gap_debounces_periodic() {
        let mut s = KeyframeScheduler {
            interval_us: 100,
            min_gap_us: 1000,
            ..KeyframeScheduler::default()
        };
        s.decide(0, false, false, false);
        // Even though interval elapsed, min_gap blocks forced periodic.
        assert_eq!(s.decide(50, false, false, false), KeyframeReason::None);
    }

    #[test]
    fn requested_debounced() {
        let mut s = KeyframeScheduler {
            min_gap_us: 1000,
            ..KeyframeScheduler::default()
        };
        s.decide(0, false, false, false);
        assert_eq!(s.decide(10, true, false, false), KeyframeReason::None);
    }

    #[test]
    fn is_keyframe_helper() {
        assert!(KeyframeScheduler::is_keyframe(KeyframeReason::SessionStart));
        assert!(!KeyframeScheduler::is_keyframe(KeyframeReason::None));
    }

    #[test]
    fn reset() {
        let mut s = KeyframeScheduler::new(1_000_000);
        s.decide(0, false, false, false);
        s.reset();
        assert_eq!(
            s.decide(5, false, false, false),
            KeyframeReason::SessionStart
        );
    }
}
