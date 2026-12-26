//! Congestion control and adaptive quality controller (pure logic, no I/O).
//!
//! Layers, from receiver to sender to encoder knobs:
//!
//! ```text
//! receiver: ReceivedPacket -> FeedbackGenerator -> TransportFeedback (~every 25 ms)
//! sender:   TransportFeedback + SentPacket -> CongestionController -> TargetRate
//! encoder: TargetRate + ContentSignal -> AdaptiveQuality -> QualitySetting
//! ```
//!
//! The network simulator is not implemented yet.

mod feedback;

pub mod estimator;
pub mod quality;

pub use feedback::{
    FeedbackConfig, FeedbackGenerator, PacketStatus, ReceivedPacket, TransportFeedback,
    MAX_STATUSES,
};

/// Wrapping `u16` sequence ordering: true when `a` precedes `b`.
pub fn seq_lt(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) < 0
}
