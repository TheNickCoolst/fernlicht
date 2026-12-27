//! # sr-host — SuperRemote host daemon library
//!
//! The `srhost` binary wires capture, encoding, transport, audio, input and
//! congestion control together. This library exposes the pure-logic modules so
//! they can be unit-tested and reused:
//!
//! * [`cli`] / [`config`]: argument and config-file parsing.
//! * [`logger`]: tiny `log` backend writing to stderr.
//! * [`state`]: the session state machine.
//! * [`ring`]: bounded drop-oldest channel for network/input events.
//! * [`pattern`]: synthetic test-pattern [`Capturer`](sr_core::Capturer) and
//!   [`VideoEncoder`](sr_core::VideoEncoder) implementing the sr-core traits.
//! * [`pipeline`]: capture → encode → link thread with atomic control flags.
//! * [`stats`]: lock-free counters, latency rings and `--stats` formatting.
//! * [`adaptive`]: loss-based quality fallback until `sr-congestion` lands.
//! * [`resolution`]: adaptive resolution (dynamic resolution) policy.
//! * [`metrics`]: process CPU and RSS sampling (cfg-gated per OS).
//! * [`platform`]: cfg-selected capturer/encoder/injector factories.
//! * [`transport`]: `sr-transport`/`sr-proto` integration: video link, input and control events.
//! * [`status`]: the state a window can show.
//! * [`tuning`]: the client's wishes and the network's limits.
//! * [`level`]: how much data the video takes, found out by trying.
//! * [`ffmpeg`]: video through an ffmpeg child process (Windows).
//! * [`session`]: daemon and loopback session orchestration.

pub mod adaptive;
pub mod audio;
pub mod cli;
pub mod config;
pub mod discovery;
pub mod door;
pub mod ffmpeg;
pub mod level;
pub mod logger;
pub mod metrics;
pub mod pattern;
pub mod pipeline;
pub mod platform;
pub mod pointer;
pub mod resolution;
pub mod ring;
pub mod session;
pub mod state;
pub mod stats;
pub mod status;
pub mod transport;
pub mod tuning;
#[cfg(windows)]
mod windows;
