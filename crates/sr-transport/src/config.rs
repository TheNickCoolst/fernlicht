//! Transport configuration.

use std::time::Duration;

use sr_core::Result;

use crate::wire::HEADER_LEN;

/// Round trip at which a correction can take several frames to reach the viewer.
pub const SLOW_FEEDBACK_US: u64 = 80_000;

/// Let an established stream survive a brief tunnel outage. Media is paused
/// while unreachable, and a goodbye still ends the session immediately.
pub fn session_timeout(normal: Duration, rtt_us: u64) -> Duration {
    if rtt_us >= SLOW_FEEDBACK_US {
        normal * 2
    } else {
        normal
    }
}

/// Conservative UDP payload size for standard IPv4 Ethernet LAN links
/// (1500 Ethernet − 20 IPv4 − 8 UDP − 20 optional tunnel margin = 1452).
pub const LAN_MTU: usize = 1452;
/// Minimum guaranteed IPv6 UDP payload without fragmentation (1280 − 40 − 8).
pub const IPV6_SAFE_MTU: usize = 1232;
/// Ordered DPLPMTUD probe ladder, largest first.
pub const MTU_CANDIDATES: &[usize] = &[LAN_MTU, 1420, 1400, 1280, IPV6_SAFE_MTU, 1200];

/// Choose a safe initial UDP payload MTU without exceeding path guarantees.
///
/// Direct LAN IPv4 can probe up to [`LAN_MTU`] (cutting packet count and header
/// overhead ~17–21% vs `1200`); routed IPv6 falls back to [`IPV6_SAFE_MTU`].
pub fn recommended_mtu(local_lan: bool, ipv6: bool) -> usize {
    if ipv6 {
        IPV6_SAFE_MTU
    } else if local_lan {
        LAN_MTU
    } else {
        1200
    }
}

/// Candidate probe sizes in descending order bounded by `max_mtu`.
pub fn mtu_candidates(max_mtu: usize) -> impl Iterator<Item = usize> {
    MTU_CANDIDATES
        .iter()
        .copied()
        .filter(move |&m| m <= max_mtu)
}

/// Tunables for one [`crate::Transport`] session.
#[derive(Debug, Clone)]
pub struct TransportConfig {
    /// Maximum UDP payload in bytes (header + fragment payload + AEAD tag).
    pub mtu: usize,
    /// Requested socket receive buffer in bytes (best effort).
    pub recv_buf_bytes: usize,
    /// Requested socket send buffer in bytes (best effort).
    pub send_buf_bytes: usize,
    /// Upper bound of reassembly memory in bytes.
    pub reassembly_bytes: usize,
    /// Maximum number of video frames being reassembled at once.
    pub max_inflight_frames: usize,
    /// Deadline for an incomplete video frame after its first fragment. Longer
    /// when the round trip is too slow for several requests in that time.
    pub frame_deadline_ms: u64,
    /// Delay after a hole is detected before the first NACK is sent.
    pub nack_first_delay_us: u64,
    /// Minimum interval between repeated NACKs of the same frame.
    pub nack_interval_us: u64,
    /// Maximum number of NACK rounds per frame.
    pub max_nacks: u32,
    /// Maximum unacknowledged control messages in flight.
    pub control_window: usize,
    /// Byte budget of the video retransmit history.
    pub retransmit_bytes: usize,
    /// Maximum age of a retransmittable video datagram.
    pub retransmit_age_ms: u64,
    /// Fallback send rate for the pacing token bucket, in bit/s.
    pub max_bitrate_kbps: u32,
    /// Burst allowance of the pacer in milliseconds of send rate.
    pub pacing_burst_ms: u64,
    /// Maximum time a paced packet may wait in the queue.
    pub max_pacing_delay_us: u64,
    /// Socket receive timeout used by the receive thread.
    pub recv_timeout_ms: u64,
    /// Minimum interval between control ACK packets.
    pub ack_interval_us: u64,
    /// Number of data shards per FEC group (0 disables FEC grouping).
    pub fec_group_size: usize,
    /// Ping interval for RTT measurement.
    pub ping_interval_ms: u64,
    /// Initial control retransmission timeout.
    pub control_rto_ms: u64,
    /// Maximum control retransmission attempts.
    pub max_control_retries: u32,
    /// Capacity of the application event queue.
    pub max_event_queue: usize,
    /// Capacity of the feedback record ring.
    pub max_feedback_records: usize,
    /// IP TOS / DSCP byte for the send socket (0 leaves it untouched).
    pub tos: u8,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            mtu: 1200,
            recv_buf_bytes: 4 * 1024 * 1024,
            send_buf_bytes: 4 * 1024 * 1024,
            reassembly_bytes: 8 * 1024 * 1024,
            // Half a second at 120 fps: room to wait for a resent packet.
            max_inflight_frames: 64,
            frame_deadline_ms: 100,
            nack_first_delay_us: 3_000,
            nack_interval_us: 10_000,
            max_nacks: 3,
            control_window: 64,
            retransmit_bytes: 4 * 1024 * 1024,
            retransmit_age_ms: 400,
            max_bitrate_kbps: 20_000,
            pacing_burst_ms: 5,
            max_pacing_delay_us: 5_000,
            recv_timeout_ms: 5,
            ack_interval_us: 5_000,
            fec_group_size: 8,
            ping_interval_ms: 1000,
            control_rto_ms: 50,
            max_control_retries: 8,
            max_event_queue: 256,
            max_feedback_records: 2048,
            // Expedited forwarding. The lowest two bits are none of its business.
            tos: 46 << 2,
        }
    }
}

impl TransportConfig {
    /// Check the configuration against the cipher tag overhead.
    pub fn validate(&self, tag_overhead: usize) -> Result<()> {
        let min_mtu = HEADER_LEN + 64 + tag_overhead;
        if self.mtu < min_mtu {
            return Err(sr_core::Error::invalid_argument(format!(
                "mtu {} is too small (need at least {})",
                self.mtu, min_mtu
            )));
        }
        if self.max_inflight_frames == 0 {
            return Err(sr_core::Error::invalid_argument(
                "max_inflight_frames must be >= 1",
            ));
        }
        if self.frame_deadline_ms == 0 {
            return Err(sr_core::Error::invalid_argument(
                "frame_deadline_ms must be >= 1",
            ));
        }
        if self.control_window == 0 {
            return Err(sr_core::Error::invalid_argument(
                "control_window must be >= 1",
            ));
        }
        if self.recv_timeout_ms == 0 {
            return Err(sr_core::Error::invalid_argument(
                "recv_timeout_ms must be >= 1",
            ));
        }
        if self.pacing_burst_ms == 0 || self.max_pacing_delay_us == 0 {
            return Err(sr_core::Error::invalid_argument(
                "pacing burst and delay must be >= 1",
            ));
        }
        if self.max_event_queue == 0 || self.max_feedback_records == 0 {
            return Err(sr_core::Error::invalid_argument(
                "queue capacities must be >= 1",
            ));
        }
        if self.ping_interval_ms == 0 {
            return Err(sr_core::Error::invalid_argument(
                "ping_interval_ms must be >= 1",
            ));
        }
        if self.max_bitrate_kbps == 0 {
            return Err(sr_core::Error::invalid_argument(
                "max_bitrate_kbps must be >= 1",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid() {
        assert!(TransportConfig::default().validate(16).is_ok());
        assert_eq!(recommended_mtu(true, false), LAN_MTU);
        assert_eq!(recommended_mtu(false, false), 1200);
        assert_eq!(recommended_mtu(true, true), IPV6_SAFE_MTU);
        let ladder: Vec<_> = mtu_candidates(1420).collect();
        assert_eq!(ladder, [1420, 1400, 1280, IPV6_SAFE_MTU, 1200]);
        assert!(TransportConfig {
            mtu: LAN_MTU,
            ..TransportConfig::default()
        }
        .validate(16)
        .is_ok());
    }

    #[test]
    fn tiny_mtu_rejected() {
        let c = TransportConfig {
            mtu: 16,
            ..TransportConfig::default()
        };
        assert!(c.validate(0).is_err());
    }

    #[test]
    fn zero_values_rejected() {
        let c = TransportConfig {
            recv_timeout_ms: 0,
            ..TransportConfig::default()
        };
        assert!(c.validate(0).is_err());
    }

    #[test]
    fn validate_each_zero_branch() {
        let base = TransportConfig::default();
        let cases: Vec<TransportConfig> = vec![
            TransportConfig {
                max_inflight_frames: 0,
                ..base.clone()
            },
            TransportConfig {
                frame_deadline_ms: 0,
                ..base.clone()
            },
            TransportConfig {
                control_window: 0,
                ..base.clone()
            },
            TransportConfig {
                pacing_burst_ms: 0,
                ..base.clone()
            },
            TransportConfig {
                max_pacing_delay_us: 0,
                ..base.clone()
            },
            TransportConfig {
                max_event_queue: 0,
                ..base.clone()
            },
            TransportConfig {
                max_feedback_records: 0,
                ..base.clone()
            },
            TransportConfig {
                ping_interval_ms: 0,
                ..base.clone()
            },
            TransportConfig {
                max_bitrate_kbps: 0,
                ..base.clone()
            },
        ];
        for c in cases {
            assert!(c.validate(0).is_err());
        }
    }

    #[test]
    fn validate_mtu_boundary() {
        let base = TransportConfig::default();
        let min_mtu = crate::wire::HEADER_LEN + 64; // tag overhead 0
        let c = TransportConfig {
            mtu: min_mtu - 1,
            ..base.clone()
        };
        assert!(c.validate(0).is_err());
        let c = TransportConfig {
            mtu: min_mtu,
            ..base
        };
        assert!(c.validate(0).is_ok());
    }

    #[test]
    fn validate_with_tag_overhead() {
        let base = TransportConfig::default();
        let min_mtu = crate::wire::HEADER_LEN + 64 + 16;
        let c = TransportConfig {
            mtu: min_mtu - 1,
            ..base.clone()
        };
        assert!(c.validate(16).is_err());
        let c = TransportConfig {
            mtu: min_mtu,
            ..base
        };
        assert!(c.validate(16).is_ok());
    }

    #[test]
    fn default_valid_with_zero_tag() {
        assert!(TransportConfig::default().validate(0).is_ok());
    }

    #[test]
    fn clone_debug() {
        let c = TransportConfig::default();
        let c2 = c.clone();
        assert_eq!(c2.mtu, c.mtu);
        let _ = format!("{:?}", c);
    }
}
