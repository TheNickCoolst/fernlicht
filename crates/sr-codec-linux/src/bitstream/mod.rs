//! Pure-Rust bitstream helpers and H.264 parameter-set writers/parsers.
//!
//! Everything in this module is platform independent and tested on every OS,
//! including the macOS development machine.

/// AV1 OBU packed header writers.
pub mod av1;
/// Bit-level reader/writer and RBSP/EBSP helpers.
pub mod bitio;
/// H.264 parameter-set and slice-header writer/parser.
pub mod h264;
/// HEVC (H.265) parameter-set writers.
pub mod hevc;
