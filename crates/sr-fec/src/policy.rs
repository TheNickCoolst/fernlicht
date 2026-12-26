//! Adaptive FEC policy: choose the parity count per group from network
//! telemetry (loss rate, burstiness, RTT) and content type.
//!
//! Pure function, no state. Defaults tuned for 60 fps game/desktop streaming:
//! 0 % loss -> 0 parity (clean LAN), ~1 % loss -> 1-2 parity, keyframes get
//! extra protection.

/// Limits for [`recommend_shards`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyConfig {
    /// Minimum parity shards per group (0 = send no parity on a clean link).
    pub min_parity: u8,
    /// Maximum parity shards per group.
    pub max_parity: u8,
    /// Maximum parity-to-data ratio (`parity <= max_ratio * k`).
    pub max_ratio: f32,
    /// Upper bound on data shards per group.
    pub max_data_shards: u8,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        PolicyConfig {
            min_parity: 0,
            max_parity: 16,
            max_ratio: 0.5,
            max_data_shards: 64,
        }
    }
}

/// Result of [`recommend_shards`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recommend {
    /// Group data-shard count `k` (1..=255).
    pub data_shards: u8,
    /// Parity-shard count `r` (`data_shards + parity_shards <= 256`).
    pub parity_shards: u8,
}

/// Choose the data and parity shard counts for one FEC group.
///
/// * `k_hint`: number of data shards the caller wants per group (clamped to
///   `1..=cfg.max_data_shards`).
/// * `loss_rate`: EWMA packet loss fraction (`0.0..=1.0`).
/// * `burst_len`: average length of consecutive loss bursts (packets; `0.0`
///   means random loss).
/// * `rtt_ms`: round-trip time in milliseconds.
/// * `keyframe`: `true` for video keyframes (and audio/video headers), which
///   get extra parity because losing one costs a whole GOP.
///
/// Non-finite inputs are treated as zero. The result is always valid for
/// [`crate::Encoder::new`] and [`crate::Decoder::new`].
pub fn recommend_shards(
    k_hint: usize,
    loss_rate: f32,
    burst_len: f32,
    rtt_ms: f32,
    keyframe: bool,
    cfg: &PolicyConfig,
) -> Recommend {
    let loss = sanitize(loss_rate, 0.0, 1.0);
    let burst = sanitize(burst_len, 0.0, 64.0);
    let rtt = sanitize(rtt_ms, 0.0, 10_000.0);

    let max_k = (cfg.max_data_shards as usize).clamp(1, 255);
    let k = k_hint.clamp(1, max_k);

    // Expected lost shards per group plus a burst margin for correlated loss.
    let kf = k as f32;
    let expected = (kf * loss).ceil();
    let burst_margin = if loss > 0.0 {
        (burst * loss.sqrt()).ceil()
    } else {
        0.0
    };
    // On higher-RTT links a retransmission costs a full round trip; one (or
    // two on very slow links) extra parity shard avoids most stalls.
    let rtt_extra: f32 = if rtt > 120.0 {
        2.0
    } else if rtt > 40.0 {
        1.0
    } else {
        0.0
    };
    let mut parity = expected + burst_margin + rtt_extra;
    if keyframe && loss > 0.0 {
        // Double protection, at least one more than the normal frame.
        parity = (parity * 2.0).max(parity + 1.0);
    }

    // Clamp to field limits and policy bounds.
    let max_by_field = (255 - k) as u8;
    let max_p = cfg.max_parity.min(max_by_field);
    let min_p = cfg.min_parity.min(max_p);
    let ratio_cap = (sanitize(cfg.max_ratio, 0.0, 16.0) * kf).floor();
    let ratio_cap = (ratio_cap as u8).min(max_p).max(min_p);
    let hi = max_p.min(ratio_cap).max(min_p);

    let rounded = if parity.is_finite() {
        parity.round()
    } else {
        0.0
    };
    let r = rounded.clamp(0.0, hi as f32) as u8;
    let r = r.clamp(min_p, hi);

    Recommend {
        data_shards: k as u8,
        parity_shards: r,
    }
}

fn sanitize(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decoder, Encoder};

    const LOSSES: [f32; 8] = [0.0, 0.001, 0.005, 0.01, 0.02, 0.05, 0.10, 0.25];

    #[test]
    fn defaults_behave_as_documented() {
        let cfg = PolicyConfig::default();
        // 0 % loss -> no parity on a clean LAN.
        let r = recommend_shards(8, 0.0, 0.0, 10.0, false, &cfg);
        assert_eq!(
            r,
            Recommend {
                data_shards: 8,
                parity_shards: 0
            }
        );
        // 1 % loss, 4-16 shards -> 1-2 parity.
        for k in [4usize, 8, 12, 16] {
            for burst in [0.0f32, 1.0] {
                let r = recommend_shards(k, 0.01, burst, 10.0, false, &cfg);
                assert!(
                    (1..=2).contains(&r.parity_shards),
                    "k={k} burst={burst}: {r:?}"
                );
            }
        }
        // Keyframe at 1 % -> 2-4 parity.
        for k in [4usize, 8, 12, 16] {
            let r = recommend_shards(k, 0.01, 1.0, 10.0, true, &cfg);
            assert!((2..=4).contains(&r.parity_shards), "k={k}: {r:?}");
        }
    }

    #[test]
    fn monotonic_in_loss_rate() {
        let cfg = PolicyConfig::default();
        for keyframe in [false, true] {
            for k in [4usize, 16, 32, 64] {
                let mut prev = 0u8;
                for &loss in &LOSSES {
                    let r = recommend_shards(k, loss, 1.0, 20.0, keyframe, &cfg).parity_shards;
                    assert!(
                        r >= prev,
                        "k={k} keyframe={keyframe} loss={loss}: {r} < {prev}"
                    );
                    prev = r;
                }
            }
        }
    }

    #[test]
    fn monotonic_in_burst_and_rtt() {
        let cfg = PolicyConfig::default();
        let mut prev = 0u8;
        for burst in [0.0f32, 1.0, 2.0, 4.0, 8.0] {
            let r = recommend_shards(16, 0.05, burst, 20.0, false, &cfg).parity_shards;
            assert!(r >= prev);
            prev = r;
        }
        let low = recommend_shards(16, 0.05, 1.0, 20.0, false, &cfg).parity_shards;
        let mid = recommend_shards(16, 0.05, 1.0, 60.0, false, &cfg).parity_shards;
        let high = recommend_shards(16, 0.05, 1.0, 200.0, false, &cfg).parity_shards;
        assert!(mid >= low && high >= mid && high > low);
    }

    #[test]
    fn keyframe_never_lower_than_normal() {
        let cfg = PolicyConfig::default();
        for &loss in &LOSSES {
            for k in [4usize, 8, 16, 24] {
                let n = recommend_shards(k, loss, 1.0, 30.0, false, &cfg).parity_shards;
                let kf = recommend_shards(k, loss, 1.0, 30.0, true, &cfg).parity_shards;
                assert!(kf >= n, "loss={loss} k={k}: normal={n} keyframe={kf}");
            }
        }
    }

    #[test]
    fn clamps_to_config_and_field() {
        let cfg = PolicyConfig {
            min_parity: 2,
            max_parity: 6,
            max_ratio: 0.25,
            max_data_shards: 20,
        };
        for k_hint in [0usize, 1, 5, 20, 100] {
            for &loss in &LOSSES {
                for keyframe in [false, true] {
                    let r = recommend_shards(k_hint, loss, 3.0, 300.0, keyframe, &cfg);
                    assert!((1..=20).contains(&r.data_shards));
                    assert!(r.parity_shards >= 2 && r.parity_shards <= 6, "{r:?}");
                    let ratio_cap = (0.25 * r.data_shards as f32).floor() as u8;
                    let cap = ratio_cap.clamp(2, 6);
                    assert!(r.parity_shards <= cap, "{r:?} cap={cap}");
                    assert!(r.data_shards as usize + r.parity_shards as usize <= 256);
                    // Always constructible.
                    assert!(Encoder::new(r.data_shards as usize, r.parity_shards as usize).is_ok());
                    assert!(Decoder::new(r.data_shards as usize, r.parity_shards as usize).is_ok());
                }
            }
        }
    }

    #[test]
    fn sanitizes_bad_inputs() {
        let cfg = PolicyConfig::default();
        let a = recommend_shards(8, f32::NAN, f32::INFINITY, f32::NAN, false, &cfg);
        let b = recommend_shards(8, 0.0, 0.0, 0.0, false, &cfg);
        assert_eq!(a, b);
        let neg = recommend_shards(8, -5.0, -1.0, -100.0, false, &cfg);
        assert_eq!(neg, b);
        // Default max_ratio 0.5 caps parity at 4 for k = 8.
        let huge = recommend_shards(8, 5.0, 1000.0, 1e9, true, &cfg);
        assert_eq!(huge.parity_shards, 4);
        // With a high ratio cap the max_parity limit applies.
        let wide = PolicyConfig {
            max_ratio: 10.0,
            ..cfg
        };
        let huge = recommend_shards(8, 5.0, 1000.0, 1e9, true, &wide);
        assert_eq!(huge.parity_shards, cfg.max_parity);
    }

    #[test]
    fn extreme_k_leaves_room_for_parity() {
        let cfg = PolicyConfig {
            max_data_shards: 255,
            ..PolicyConfig::default()
        };
        let r = recommend_shards(255, 0.5, 4.0, 200.0, true, &cfg);
        assert_eq!(r.data_shards, 255);
        assert_eq!(r.parity_shards, 0);
        assert!(Encoder::new(255, 0).is_ok());
    }
}
