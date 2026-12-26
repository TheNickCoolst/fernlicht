//! # sr-testkit — fakes, network impairment simulator, loopback E2E, metrics
//!
//! Test support for every SuperRemote crate:
//!
//! * [`watermark`]: frame-id / timestamp blocks drawn into the top-left of a
//!   BGRA frame and read back after decode (latency measurement).
//! * [`pattern`]: deterministic test pattern with damage rectangles.
//! * [`fakes`]: `sr-core` trait implementations (`FakeCapturer`, `FakeEncoder`,
//!   `FakeDecoder`, `FakeAudioCapturer`, `FakeAudioPlayer`, `RecordingInjector`)
//!   plus the injectable [`fakes::Clock`].
//! * [`netsim`]: deterministic network impairment engine (delay, jitter, random
//!   and Gilbert-Elliott loss, reorder, duplication, bandwidth cap with queue)
//!   and a UDP socket wrapper.
//! * [`proxy`]: the `sr-netsim` UDP proxy engine and argument parser.
//! * [`metrics`]: fixed-memory latency histogram.
//! * [`e2e`]: deterministic capture → encode → netsim → decode pipeline.

#![warn(missing_docs)]

pub mod e2e;
pub mod fakes;
pub mod metrics;
pub mod netsim;
pub mod pattern;
pub mod proxy;
pub mod watermark;
