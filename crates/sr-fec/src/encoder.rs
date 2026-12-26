//! Systematic Reed-Solomon encoder: `k` data shards -> `r` parity shards.

use crate::matrix::{build_coeffs, validate_counts};
use crate::simd::{Kernel, FACTOR_TABLES};
use crate::{FecError, Result};

/// Systematic erasure encoder over GF(2^8) with a Cauchy parity matrix.
///
/// Data shards are sent unchanged; only parity shards are computed.
/// `encode` and `encode_packets` write into caller-provided buffers and do not
/// allocate on the hot path (after the first, possibly growing, call to
/// `encode_packets`).
pub struct Encoder {
    k: usize,
    r: usize,
    coeffs: Vec<u8>,
    kernel: Kernel,
    scratch: Vec<u8>,
}

impl Encoder {
    /// Create an encoder for `data_shards` data shards and `parity_shards`
    /// parity shards.
    ///
    /// Errors with [`FecError::InvalidShardCount`] when `data_shards == 0` or
    /// `data_shards + parity_shards > 256`.
    pub fn new(data_shards: usize, parity_shards: usize) -> Result<Self> {
        validate_counts(data_shards, parity_shards)?;
        let mut coeffs = build_coeffs(data_shards, parity_shards);
        // Only the parity rows are needed for encoding.
        let parity_rows = coeffs.split_off(data_shards * data_shards);
        Ok(Self {
            k: data_shards,
            r: parity_shards,
            coeffs: parity_rows,
            kernel: Kernel::detect(),
            scratch: Vec::new(),
        })
    }

    /// Number of data shards `k`.
    pub fn data_shards(&self) -> usize {
        self.k
    }

    /// Number of parity shards `r`.
    pub fn parity_shards(&self) -> usize {
        self.r
    }

    /// Name of the SIMD kernel selected for this encoder (`neon`, `avx2`,
    /// `ssse3` or `scalar`).
    pub fn kernel_name(&self) -> &'static str {
        self.kernel.name()
    }

    /// Encode equal-length data shards into parity shards.
    ///
    /// * `data.len()` must be `k`; all data shards must have the same length.
    /// * `parity.len()` must be `r`; each parity buffer must be at least as
    ///   long as the data shards. The first `shard_len` bytes are overwritten
    ///   with the parity; extra bytes are left untouched.
    ///
    /// Allocates nothing.
    pub fn encode(&mut self, data: &[&[u8]], parity: &mut [&mut [u8]]) -> Result<()> {
        self.check_counts(data.len(), parity.len())?;
        let len = data.first().map_or(0, |s| s.len());
        for s in data {
            if s.len() != len {
                return Err(FecError::LengthMismatch {
                    expected: len,
                    got: s.len(),
                });
            }
        }
        for p in parity.iter() {
            if p.len() < len {
                return Err(FecError::BufferTooSmall {
                    needed: len,
                    got: p.len(),
                });
            }
        }
        self.encode_rows(data, parity, len);
        Ok(())
    }

    /// Encode variable-length packets.
    ///
    /// Every packet is padded with zeros to the group maximum length, the
    /// parity shards are computed over the padded shards and written to
    /// `parity` (each parity buffer must be at least `max_len` long). Returns
    /// the group maximum length `max_len`. Original packet lengths are not
    /// stored here; carry them separately (see [`crate::encode_lengths`]) and
    /// pad data shards to `max_len` before sending so the decoder can recover
    /// without allocations.
    ///
    /// Reuses an internal scratch buffer: allocates only when the encoder sees
    /// a larger group than before.
    pub fn encode_packets(&mut self, data: &[&[u8]], parity: &mut [&mut [u8]]) -> Result<usize> {
        self.check_counts(data.len(), parity.len())?;
        let max_len = data.iter().map(|s| s.len()).max().unwrap_or(0);
        for p in parity.iter() {
            if p.len() < max_len {
                return Err(FecError::BufferTooSmall {
                    needed: max_len,
                    got: p.len(),
                });
            }
        }
        let need = self.k * max_len;
        if self.scratch.len() < need {
            self.scratch.resize(need, 0);
        }
        // Pad data into the reusable scratch buffer.
        for (i, src) in data.iter().enumerate() {
            let start = i * max_len;
            let dst = &mut self.scratch[start..start + max_len];
            dst[..src.len()].copy_from_slice(src);
            dst[src.len()..].fill(0);
        }
        let kernel = self.kernel;
        let coeffs = &self.coeffs;
        let scratch = &self.scratch;
        for j in 0..self.r {
            let p = &mut parity[j][..max_len];
            p.fill(0);
            for i in 0..self.k {
                let c = coeffs[j * self.k + i];
                let src = &scratch[i * max_len..(i + 1) * max_len];
                kernel.mul_add(p, src, &FACTOR_TABLES[c as usize]);
            }
        }
        Ok(max_len)
    }

    fn check_counts(&self, data_len: usize, parity_len: usize) -> Result<()> {
        if data_len != self.k {
            return Err(FecError::ShardCountMismatch {
                expected: self.k,
                got: data_len,
            });
        }
        if parity_len != self.r {
            return Err(FecError::ShardCountMismatch {
                expected: self.r,
                got: parity_len,
            });
        }
        Ok(())
    }

    fn encode_rows(&self, data: &[&[u8]], parity: &mut [&mut [u8]], len: usize) {
        let kernel = self.kernel;
        for j in 0..self.r {
            let p = &mut parity[j][..len];
            p.fill(0);
            for i in 0..self.k {
                let c = self.coeffs[j * self.k + i];
                kernel.mul_add(p, &data[i][..len], &FACTOR_TABLES[c as usize]);
            }
        }
    }
}
