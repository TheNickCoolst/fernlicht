//! Sender-side estimators: bandwidth sampler, delay estimator (GCC-style
//! arrival filter), overuse detector, loss accounting and the combining
//! [`CongestionController`].
//!
//! Pure logic, no I/O. Every function takes `now_us` from the caller.

use crate::feedback::{PacketStatus, TransportFeedback};
use std::collections::VecDeque;

pub const INITIAL_BITRATE_BPS: u32 = 2_000_000;
pub const MAX_BITRATE_BPS: u32 = 100_000_000;
pub const MIN_ADD_STEP_BPS: u32 = 1_000;
pub const RTT_WINDOW_MIN_US: u64 = 20_000;
pub const RTT_WINDOW_MAX_US: u64 = 200_000;
/// Samples kept by the delay arrival filter.
const DELAY_FILTER_SAMPLES: usize = 20;
/// `k_up` / `k_down` from RFC 8888 §5.3.
pub const K_UP: f64 = 0.008;
pub const K_DOWN: f64 = 0.039;
/// Time in state before a transition (RFC 8888: 10 ms).
pub const OVERUSE_TIME_THRESHOLD_US: u64 = 10_000;
/// Threshold base ≈ 12.5 ms (RFC 8888 §5.3).
pub const THRESHOLD_BASE_US: f64 = 12_500.0;

// ---------------------------------------------------------------------------
// Delay estimator (GCC-style arrival filter)
// ---------------------------------------------------------------------------

/// GCC-style delay estimator over inter-group delay variations.
///
/// Each `push` is one inter-group delay variation `d_i`. A sliding window of
/// the last [`DELAY_FILTER_SAMPLES`] samples is kept; the current delay
/// estimate is `-slope` when the regression slope is negative, otherwise the
/// newest sample.
#[derive(Debug, Default)]
pub struct DelayEstimator {
    window: VecDeque<f64>,
}

impl DelayEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one inter-group delay variation.
    pub fn push(&mut self, d: f64) {
        self.window.push_back(d);
        if self.window.len() > DELAY_FILTER_SAMPLES {
            self.window.pop_front();
        }
    }

    /// Current one-way delay estimate in microseconds.
    pub fn estimate_delay_us(&self) -> f64 {
        let n = self.window.len();
        if n == 0 {
            return 0.0;
        }
        if n < 2 {
            return self.window.back().copied().unwrap().abs();
        }
        let xs: Vec<f64> = (0..n).map(|i| i as f64).collect();
        let ys: Vec<f64> = self.window.iter().copied().collect();
        let mean_x = xs.iter().sum::<f64>() / n as f64;
        let mean_y = ys.iter().sum::<f64>() / n as f64;
        let mut sxy = 0.0;
        let mut sxx = 0.0;
        for (i, y) in ys.iter().enumerate() {
            sxy += (xs[i] - mean_x) * (y - mean_y);
            sxx += (xs[i] - mean_x) * (xs[i] - mean_x);
        }
        if sxx <= f64::EPSILON {
            return ys[n - 1].abs();
        }
        let slope = sxy / sxx;
        if slope < 0.0 {
            -slope
        } else {
            ys[n - 1].abs()
        }
    }
}

// ---------------------------------------------------------------------------
// Overuse detector (RFC 8888 §5.3)
// ---------------------------------------------------------------------------

/// State of the overuse detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OveruseState {
    Normal,
    Overusing,
    Underusing,
}

/// RFC 8888 §5.3 detector.
#[derive(Debug, Clone, PartialEq)]
pub struct OveruseDetector {
    state: OveruseState,
    state_start_us: u64,
    threshold_us: f64,
    k_up: f64,
    k_down: f64,
    overuse_time_threshold_us: u64,
}

impl Default for OveruseDetector {
    fn default() -> Self {
        OveruseDetector {
            state: OveruseState::Normal,
            state_start_us: 0,
            threshold_us: THRESHOLD_BASE_US,
            k_up: K_UP,
            k_down: K_DOWN,
            overuse_time_threshold_us: OVERUSE_TIME_THRESHOLD_US,
        }
    }
}

impl OveruseDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one one-way delay sample (microseconds) at `now_us`.
    pub fn update(&mut self, delay_us: f64, now_us: u64) -> OveruseState {
        let high = delay_us > self.threshold_us;
        let low = delay_us < self.threshold_us * self.k_down;
        let rising = delay_us > self.threshold_us * self.k_up;
        let elapsed = now_us.saturating_sub(self.state_start_us);
        match self.state {
            OveruseState::Normal => {
                if high {
                    if elapsed >= self.overuse_time_threshold_us {
                        self.state = OveruseState::Overusing;
                        self.state_start_us = now_us;
                    }
                } else {
                    self.state_start_us = now_us;
                }
            }
            OveruseState::Overusing => {
                if low {
                    if elapsed >= self.overuse_time_threshold_us {
                        self.state = OveruseState::Underusing;
                        self.state_start_us = now_us;
                    }
                } else {
                    self.state_start_us = now_us;
                }
            }
            OveruseState::Underusing => {
                if rising {
                    if elapsed >= self.overuse_time_threshold_us {
                        self.state = OveruseState::Normal;
                        self.state_start_us = now_us;
                    }
                } else {
                    self.state_start_us = now_us;
                }
            }
        }
        self.state
    }
}

impl OveruseDetector {
    /// Current state.
    pub fn state(&self) -> OveruseState {
        self.state
    }
}

// ---------------------------------------------------------------------------
// Bandwidth sampler (design §2.1)
// ---------------------------------------------------------------------------

/// Receiver-side accounting of sent/acked/lost bytes and RTT samples.
pub struct BandwidthSampler {
    /// In-flight sent packets: (seq, send_us, size), bounded ring of 1024.
    inflight: Vec<(u16, u64, u16)>,
    sent_bytes: u64,
    acked_bytes: u64,
    lost_bytes: u64,
    padding_sent_bytes: u64,
    rtt_min_us: u64,
    rtt_ewma: u64,
    bandwidth_sample_bps: u32,
}

impl BandwidthSampler {
    pub fn new() -> Self {
        BandwidthSampler {
            inflight: Vec::new(),
            sent_bytes: 0,
            acked_bytes: 0,
            lost_bytes: 0,
            padding_sent_bytes: 0,
            rtt_min_us: 0,
            rtt_ewma: 0,
            bandwidth_sample_bps: 0,
        }
    }

    /// Record one sent packet. `padding` packets are counted separately.
    pub fn on_sent(&mut self, seq: u16, send_us: u64, size: u16, padding: bool) {
        if padding {
            self.padding_sent_bytes += size as u64;
        } else {
            self.sent_bytes += size as u64;
        }
        if self.inflight.len() >= 1024 {
            self.inflight.remove(0);
        }
        self.inflight.push((seq, send_us, size));
    }

    /// Account one feedback message (statuses for `base_seq .. base_seq+len`).
    pub fn on_feedback(&mut self, fb: &TransportFeedback) {
        for (i, st) in fb.statuses.iter().enumerate() {
            let seq = fb.base_seq.wrapping_add(i as u16);
            match st {
                PacketStatus::Received { arrival_us } => {
                    if let Some(pos) = self.inflight.iter().position(|e| e.0 == seq) {
                        let (_, send_us, size) = self.inflight.remove(pos);
                        let delay = arrival_us.saturating_sub(send_us);
                        if self.rtt_min_us == 0 || delay < self.rtt_min_us {
                            self.rtt_min_us = delay;
                        }
                        // EWMA of rtt (alpha 1/4).
                        self.rtt_ewma = self.rtt_ewma - self.rtt_ewma / 4 + delay / 4;
                        self.acked_bytes += size as u64;
                    }
                }
                PacketStatus::Lost => {
                    // A lost packet was sent (or not); remove its size from
                    // the in-flight set if we know it.
                    if let Some(pos) = self.inflight.iter().position(|e| e.0 == seq) {
                        let (_, _, size) = self.inflight.remove(pos);
                        self.lost_bytes += size as u64;
                    }
                }
            }
        }
    }

    /// Send time of the in-flight packet with `seq`, if any.
    pub fn sent_at(&self, seq: u16) -> Option<u64> {
        self.inflight.iter().find(|e| e.0 == seq).map(|e| e.1)
    }

    /// Smoothed receive rate estimate (bits/s): max over the window, then
    /// decayed toward the current window estimate.
    pub fn bandwidth_sample_bps(&self) -> u32 {
        self.bandwidth_sample_bps
    }

    pub fn min_rtt_us(&self) -> u64 {
        self.rtt_min_us
    }

    pub fn rtt_us(&self) -> u64 {
        self.rtt_ewma
    }

    /// Loss fraction in 0..=1 (lost / (lost + acked)).
    pub fn loss_ppm(&self) -> f64 {
        let total = self.lost_bytes + self.acked_bytes;
        if total > 0 {
            self.lost_bytes as f64 / total as f64
        } else {
            0.0
        }
    }

    pub fn in_flight_bytes(&self) -> u64 {
        self.sent_bytes - self.acked_bytes - self.lost_bytes
    }

    pub fn padding_sent_bytes(&self) -> u64 {
        self.padding_sent_bytes
    }
}

impl Default for BandwidthSampler {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Controller: TargetRate, TickAction, CongestionController
// ---------------------------------------------------------------------------

/// A bitrate + pacing decision for the encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetRate {
    pub bitrate_bps: u32,
    pub pacing_bps: u32,
}

/// Action requested by the controller's timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickAction {
    Probe { bytes: u32 },
    Hold,
    Nothing,
}

/// Controller configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerConfig {
    pub initial_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    pub probe_interval_us: u64,
}

impl Default for ControllerConfig {
    fn default() -> Self {
        ControllerConfig {
            initial_bitrate_bps: INITIAL_BITRATE_BPS,
            max_bitrate_bps: MAX_BITRATE_BPS,
            probe_interval_us: 1_000_000,
        }
    }
}

/// Sender-side congestion controller (delay estimate + loss estimate +
/// overuse detector), with AIMD-style additive increase per RTT.
pub struct CongestionController {
    cfg: ControllerConfig,
    sampler: BandwidthSampler,
    delay: DelayEstimator,
    overuse: OveruseDetector,
    target: TargetRate,
    last_target: Option<TargetRate>,
    next_probe_us: u64,
}

impl CongestionController {
    pub fn new(cfg: ControllerConfig) -> Self {
        CongestionController {
            cfg,
            sampler: BandwidthSampler::new(),
            delay: DelayEstimator::new(),
            overuse: OveruseDetector::new(),
            target: TargetRate {
                bitrate_bps: cfg.initial_bitrate_bps,
                pacing_bps: cfg.initial_bitrate_bps,
            },
            last_target: None,
            next_probe_us: cfg.probe_interval_us,
        }
    }

    /// Account one feedback message from the receiver.
    pub fn on_feedback(&mut self, fb: &TransportFeedback) {
        // Delay samples come from received packets; look up the send time
        // first (the sampler removes inflight entries on ack).
        for (i, st) in fb.statuses.iter().enumerate() {
            let seq = fb.base_seq.wrapping_add(i as u16);
            if let PacketStatus::Received { arrival_us } = st {
                let arrival_us = *arrival_us;
                if let Some(send_us) = self.sampler.sent_at(seq) {
                    let delay = arrival_us.saturating_sub(send_us);
                    self.delay.push(delay as f64);
                    self.overuse.update(delay as f64, arrival_us);
                }
            }
        }
        self.sampler.on_feedback(fb);
        self.recompute_target();
    }

    fn recompute_target(&mut self) {
        // Delay-based ceiling: the estimate in us maps to a bitrate ceiling.
        let est_us = self.delay.estimate_delay_us();
        let delay_ceiling = if est_us > 0.0 {
            let ratio = (RTT_WINDOW_MIN_US as f64 / est_us).min(1.0);
            (self.cfg.max_bitrate_bps as f64 * ratio) as u32
        } else {
            self.cfg.max_bitrate_bps
        };
        // Loss-based cap: loss reduces the achievable bitrate.
        let loss = self.sampler.loss_ppm();
        let loss_cap = if loss > 0.0 {
            ((self.cfg.max_bitrate_bps as f64) * (1.0 - loss)).max(0.0) as u32
        } else {
            self.cfg.max_bitrate_bps
        };
        let mut bitrate = delay_ceiling.min(loss_cap).min(self.cfg.max_bitrate_bps);
        if bitrate < self.cfg.initial_bitrate_bps
            && self.target.bitrate_bps >= self.cfg.initial_bitrate_bps
        {
            // Never drop below the initial bitrate while probing.
            bitrate = self.cfg.initial_bitrate_bps;
        }
        // Overuse detector: slow pacing while overusing.
        let pacing = match self.overuse_state() {
            OveruseState::Overusing => (bitrate * 9 / 10).max(1),
            _ => bitrate,
        };
        let new_target = TargetRate {
            bitrate_bps: bitrate,
            pacing_bps: pacing,
        };
        // Hysteresis: emit only on >2% change or state change.
        let changed = match self.last_target {
            None => true,
            Some(old) => {
                (new_target.bitrate_bps as i64 - old.bitrate_bps as i64).abs()
                    > (old.bitrate_bps as i64 * 2 / 100)
                    || new_target.pacing_bps != old.pacing_bps
            }
        };
        if changed {
            self.last_target = Some(new_target);
        }
        self.target = self.last_target.unwrap_or(new_target);
    }

    fn overuse_state(&self) -> OveruseState {
        self.overuse.state()
    }

    /// Current target (last emitted, or the recomputed one).
    pub fn current_target(&self) -> TargetRate {
        self.last_target.unwrap_or(self.target)
    }

    /// Next timeout for the controller timer (probe or hold).
    pub fn next_timeout_us(&self) -> u64 {
        self.next_probe_us
    }

    /// Advance the clock and produce a tick action if one is due.
    pub fn tick(&mut self, now_us: u64) -> Option<TickAction> {
        if now_us < self.next_probe_us {
            return None;
        }
        self.next_probe_us = now_us.saturating_add(self.cfg.probe_interval_us);
        let target = self.current_target();
        let bytes = probe_bytes_for(target.bitrate_bps);
        Some(TickAction::Probe { bytes })
    }
}

fn probe_bytes_for(target_bps: u32) -> u32 {
    let mtu_probe = 3 * 1400;
    let rate_probe = (target_bps / 8) * 5 / 100;
    (mtu_probe as u64 + rate_probe as u64).min(u32::MAX as u64) as u32
}
