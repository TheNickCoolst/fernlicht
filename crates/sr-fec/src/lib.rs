//! # sr-fec — Forward error correction for SuperRemote
//!
//! Fast systematic erasure coding over GF(2^8) with a Cauchy Reed-Solomon
//! matrix: `k` data shards plus `r` parity shards, any `k` of the `k + r`
//! shards recover all data. Designed for packets (shards up to ~1200 B,
//! `k` 4..64, `r` 1..16), with SIMD nibble-table multiply (NEON, AVX2, SSSE3
//! or scalar, detected at runtime) and zero allocations on the hot path.
//!
//! * [`Encoder`]: computes parity into caller-provided buffers, equal-length
//!   shards ([`Encoder::encode`]) or variable-length packets
//!   ([`Encoder::encode_packets`]).
//! * [`Decoder`]: recovers missing data shards from any `k` received shards
//!   ([`Decoder::reconstruct`], [`Decoder::reconstruct_packets`]).
//! * [`recommend_shards`]: adaptive parity count from loss/burst/RTT
//!   telemetry, with extra protection for keyframes.
//! * [`encode_lengths`] / [`decode_lengths`]: compact original-length header
//!   for variable-length groups.
//!
//! Errors are reported as [`FecError`], which converts into
//! [`sr_core::Error::InvalidArgument`].
//!
//! ## Example
//!
//! ```
//! use sr_fec::{Decoder, Encoder};
//!
//! let mut enc = Encoder::new(4, 2).unwrap();
//! let mut dec = Decoder::new(4, 2).unwrap();
//! let data: Vec<Vec<u8>> = (0..4u8).map(|i| vec![i; 8]).collect();
//! let data_refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
//!
//! let mut parity: Vec<Vec<u8>> = (0..2).map(|_| vec![0u8; 8]).collect();
//! let mut parity_refs: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
//! enc.encode(&data_refs, &mut parity_refs).unwrap();
//!
//! // Lose data shard 1 and parity shard 0: recover data shard 1 from 0, 2, 3 + parity 1.
//! let received: Vec<(usize, &[u8])> = vec![
//!     (0, data[0].as_slice()),
//!     (2, data[2].as_slice()),
//!     (3, data[3].as_slice()),
//!     (5, parity[1].as_slice()),
//! ];
//! let mut out = vec![0u8; 8];
//! let mut out_refs = vec![out.as_mut_slice()];
//! dec.reconstruct(8, &received, &[1], &mut out_refs).unwrap();
//! assert_eq!(out, data[1]);
//! ```

#![forbid(unsafe_op_in_unsafe_fn)]

mod decoder;
mod encoder;
mod gf256;
mod matrix;
mod policy;
mod simd;

use std::fmt;

pub use decoder::Decoder;
pub use encoder::Encoder;
pub use policy::{recommend_shards, PolicyConfig, Recommend};

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, FecError>;

/// Errors produced by the FEC encoder/decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FecError {
    /// `data_shards == 0` or `data_shards + parity_shards > 256`.
    InvalidShardCount {
        /// Requested data shard count.
        data: usize,
        /// Requested parity shard count.
        parity: usize,
    },
    /// Shard index out of range for the configured `(k, r)`.
    InvalidIndex(usize),
    /// The same shard index appeared twice.
    DuplicateIndex(usize),
    /// Wrong number of data/parity shards or output buffers.
    ShardCountMismatch {
        /// Number expected from the configuration.
        expected: usize,
        /// Number provided by the caller.
        got: usize,
    },
    /// Shard lengths do not match the required shard length.
    LengthMismatch {
        /// Required length.
        expected: usize,
        /// Provided length.
        got: usize,
    },
    /// A caller buffer is too small.
    BufferTooSmall {
        /// Minimum required capacity.
        needed: usize,
        /// Provided capacity.
        got: usize,
    },
    /// Fewer than `k` distinct shards were received.
    TooFewShards {
        /// Number of distinct shards available.
        have: usize,
        /// Number needed.
        need: usize,
    },
    /// The shard matrix was singular (cannot happen with valid distinct shards
    /// for the Cauchy matrix; indicates an internal inconsistency).
    SingularMatrix,
    /// A length does not fit in the 16-bit length header field.
    LengthTooLarge(usize),
}

impl fmt::Display for FecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FecError::InvalidShardCount { data, parity } => write!(
                f,
                "invalid shard count: k={data}, r={parity} (need k>=1 and k+r<=256)"
            ),
            FecError::InvalidIndex(idx) => write!(f, "shard index {idx} out of range"),
            FecError::DuplicateIndex(idx) => write!(f, "duplicate shard index {idx}"),
            FecError::ShardCountMismatch { expected, got } => {
                write!(f, "shard count mismatch: expected {expected}, got {got}")
            }
            FecError::LengthMismatch { expected, got } => {
                write!(f, "shard length mismatch: expected {expected}, got {got}")
            }
            FecError::BufferTooSmall { needed, got } => {
                write!(f, "buffer too small: need {needed} bytes, got {got}")
            }
            FecError::TooFewShards { have, need } => {
                write!(f, "too few shards: have {have}, need {need}")
            }
            FecError::SingularMatrix => f.write_str("singular shard matrix"),
            FecError::LengthTooLarge(len) => write!(f, "packet length {len} exceeds 65535"),
        }
    }
}

impl std::error::Error for FecError {}

impl From<FecError> for sr_core::Error {
    fn from(e: FecError) -> Self {
        sr_core::Error::InvalidArgument(e.to_string())
    }
}

/// Encode the original lengths of `k` variable-length packets into a compact
/// header (2 bytes little-endian per length, `2 * lengths.len()` bytes).
///
/// Returns the number of bytes written. `out` must be at least
/// `2 * lengths.len()` bytes.
pub fn encode_lengths(lengths: &[u16], out: &mut [u8]) -> Result<usize> {
    let need = lengths.len() * 2;
    if out.len() < need {
        return Err(FecError::BufferTooSmall {
            needed: need,
            got: out.len(),
        });
    }
    for (i, &len) in lengths.iter().enumerate() {
        let b = len.to_le_bytes();
        out[i * 2] = b[0];
        out[i * 2 + 1] = b[1];
    }
    Ok(need)
}

/// Decode a length header produced by [`encode_lengths`] into `out`.
///
/// Returns the number of lengths read (`out.len()`). `buf` must be at least
/// `2 * out.len()` bytes.
pub fn decode_lengths(buf: &[u8], out: &mut [u16]) -> Result<usize> {
    let need = out.len() * 2;
    if buf.len() < need {
        return Err(FecError::BufferTooSmall {
            needed: need,
            got: buf.len(),
        });
    }
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
    }
    Ok(out.len())
}

/// Check that `len` fits in the 16-bit length header.
pub fn check_length(len: usize) -> Result<u16> {
    if len > u16::MAX as usize {
        return Err(FecError::LengthTooLarge(len));
    }
    Ok(len as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_header_roundtrip() {
        let lengths: Vec<u16> = vec![0, 1, 1200, 65535, 42];
        let mut buf = vec![0u8; lengths.len() * 2];
        let n = encode_lengths(&lengths, &mut buf).unwrap();
        assert_eq!(n, lengths.len() * 2);
        let mut out = vec![0u16; lengths.len()];
        let m = decode_lengths(&buf, &mut out).unwrap();
        assert_eq!(m, lengths.len());
        assert_eq!(out, lengths);
    }

    #[test]
    fn length_header_errors() {
        let mut small = [0u8; 3];
        assert_eq!(
            encode_lengths(&[1, 2], &mut small),
            Err(FecError::BufferTooSmall { needed: 4, got: 3 })
        );
        let mut out = [0u16; 2];
        assert_eq!(
            decode_lengths(&[0u8; 3], &mut out),
            Err(FecError::BufferTooSmall { needed: 4, got: 3 })
        );
        assert_eq!(check_length(65535), Ok(65535));
        assert_eq!(check_length(65536), Err(FecError::LengthTooLarge(65536)));
    }

    #[test]
    fn errors_convert_to_sr_core() {
        let e: sr_core::Error = FecError::TooFewShards { have: 2, need: 4 }.into();
        assert!(matches!(e, sr_core::Error::InvalidArgument(_)));
        assert!(e.to_string().contains("too few shards"));
    }

    #[test]
    fn encoder_decoder_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Encoder>();
        assert_send::<Decoder>();
    }
}
