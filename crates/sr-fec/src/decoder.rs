//! Erasure decoder: recover missing data shards from any `k` of the `k + r`
//! shards using Gauss-Jordan inversion over GF(2^8).

use crate::gf256::{inv as gf_inv, mul as gf_mul};
use crate::matrix::{build_coeffs, validate_counts, MAX_SHARDS};
use crate::simd::{FactorTables, Kernel, FACTOR_TABLES};
use crate::{FecError, Result};

/// Systematic erasure decoder over GF(2^8) with a Cauchy parity matrix.
///
/// Reconstructs any missing data shards from `k` or more received shards.
/// All scratch memory (augmented matrix, inverse, packet scratch) is allocated
/// in [`Decoder::new`] or grown lazily; `reconstruct` allocates nothing.
pub struct Decoder {
    k: usize,
    r: usize,
    /// Full `(k + r) x k` coefficient matrix.
    coeffs: Vec<u8>,
    kernel: Kernel,
    /// Augmented `k x 2k` Gauss-Jordan scratch.
    aug: Vec<u8>,
    /// Positions in the `received` slice of the `k` chosen shards.
    slot_pos: Vec<usize>,
    /// Pivot row copy for row elimination.
    row_tmp: Vec<u8>,
    /// Scratch for variable-length packet recovery.
    out_scratch: Vec<u8>,
}

impl Decoder {
    /// Create a decoder for the same `(data_shards, parity_shards)` pair the
    /// encoder used.
    pub fn new(data_shards: usize, parity_shards: usize) -> Result<Self> {
        validate_counts(data_shards, parity_shards)?;
        let coeffs = build_coeffs(data_shards, parity_shards);
        let k = data_shards;
        Ok(Self {
            k,
            r: parity_shards,
            coeffs,
            kernel: Kernel::detect(),
            aug: vec![0u8; k * 2 * k],
            slot_pos: vec![0usize; k],
            row_tmp: vec![0u8; 2 * k],
            out_scratch: Vec::new(),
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

    /// Name of the SIMD kernel selected for this decoder.
    pub fn kernel_name(&self) -> &'static str {
        self.kernel.name()
    }

    /// Recover missing data shards.
    ///
    /// * `received`: `(shard_index, bytes)` of every arrived shard; indices
    ///   `0..k` are data shards, `k..k+r` are parity shards. At least `k`
    ///   distinct shards are required. Shards must be at least `shard_len`
    ///   bytes; only the first `shard_len` bytes are used.
    /// * `missing_data`: indices (`< k`) of the data shards to recover, no
    ///   duplicates.
    /// * `out`: one buffer per entry of `missing_data` in the same order,
    ///   each at least `shard_len` bytes. The first `shard_len` bytes are
    ///   overwritten.
    ///
    /// Allocates nothing. Errors when there are too few shards, duplicate or
    /// out-of-range indices, or bad buffer sizes.
    pub fn reconstruct(
        &mut self,
        shard_len: usize,
        received: &[(usize, &[u8])],
        missing_data: &[usize],
        out: &mut [&mut [u8]],
    ) -> Result<()> {
        if missing_data.len() != out.len() {
            return Err(FecError::ShardCountMismatch {
                expected: missing_data.len(),
                got: out.len(),
            });
        }
        for (m, &idx) in missing_data.iter().enumerate() {
            if idx >= self.k {
                return Err(FecError::InvalidIndex(idx));
            }
            if out[m].len() < shard_len {
                return Err(FecError::BufferTooSmall {
                    needed: shard_len,
                    got: out[m].len(),
                });
            }
        }
        if missing_data.is_empty() {
            return Ok(());
        }
        self.build_recovery(received, missing_data, shard_len)?;
        let k = self.k;
        let stride = 2 * k;
        let aug = &self.aug;
        let slot_pos = &self.slot_pos;
        let kernel = self.kernel;
        for (m, &data_idx) in missing_data.iter().enumerate() {
            let dst = &mut out[m][..shard_len];
            apply_row(
                aug, stride, k, slot_pos, kernel, received, data_idx, shard_len, dst,
            );
        }
        Ok(())
    }

    /// Recover missing data shards of a variable-length packet group.
    ///
    /// * `received`: padded shards as in [`Decoder::reconstruct`] (pad each
    ///   shard with zeros to the group maximum length `max(lengths)`).
    /// * `lengths`: original length of each of the `k` data shards, for
    ///   example from [`crate::decode_lengths`]. The padded shard length is
    ///   `max(lengths)`.
    /// * `missing_data`: indices of the data shards to recover.
    /// * `out`: one buffer per missing shard, each at least the recovered
    ///   original length (`lengths[index]`); the recovered bytes are written
    ///   truncated to that length.
    ///
    /// Allocates nothing after the first call of a given size (reuses an
    /// internal scratch buffer).
    pub fn reconstruct_packets(
        &mut self,
        received: &[(usize, &[u8])],
        lengths: &[usize],
        missing_data: &[usize],
        out: &mut [&mut [u8]],
    ) -> Result<()> {
        if lengths.len() != self.k {
            return Err(FecError::ShardCountMismatch {
                expected: self.k,
                got: lengths.len(),
            });
        }
        if missing_data.len() != out.len() {
            return Err(FecError::ShardCountMismatch {
                expected: missing_data.len(),
                got: out.len(),
            });
        }
        let shard_len = lengths.iter().copied().max().unwrap_or(0);
        for (m, &idx) in missing_data.iter().enumerate() {
            if idx >= self.k {
                return Err(FecError::InvalidIndex(idx));
            }
            let need = lengths[idx];
            if out[m].len() < need {
                return Err(FecError::BufferTooSmall {
                    needed: need,
                    got: out[m].len(),
                });
            }
        }
        if missing_data.is_empty() {
            return Ok(());
        }
        self.build_recovery(received, missing_data, shard_len)?;
        let k = self.k;
        let stride = 2 * k;
        let m = missing_data.len();
        let need = m * shard_len;
        if self.out_scratch.len() < need {
            self.out_scratch.resize(need, 0);
        }
        let mut scratch = std::mem::take(&mut self.out_scratch);
        let kernel = self.kernel;
        let result = {
            let aug = &self.aug;
            let slot_pos = &self.slot_pos;
            for (mi, &data_idx) in missing_data.iter().enumerate() {
                let start = mi * shard_len;
                let dst = &mut scratch[start..start + shard_len];
                apply_row(
                    aug, stride, k, slot_pos, kernel, received, data_idx, shard_len, dst,
                );
            }
            for (mi, &data_idx) in missing_data.iter().enumerate() {
                let start = mi * shard_len;
                let orig = lengths[data_idx];
                out[mi][..orig].copy_from_slice(&scratch[start..start + orig]);
            }
            Ok(())
        };
        self.out_scratch = scratch;
        result
    }

    /// Validate received/missing indices, pick `k` shards and invert the
    /// shard matrix into `self.aug` (`[I | B^-1]`).
    fn build_recovery(
        &mut self,
        received: &[(usize, &[u8])],
        missing_data: &[usize],
        shard_len: usize,
    ) -> Result<()> {
        let k = self.k;
        let total = k + self.r;
        debug_assert!(total <= MAX_SHARDS);

        // Missing indices must be distinct and in range.
        let mut seen_missing = [0u64; 4];
        for &idx in missing_data {
            if idx >= k {
                return Err(FecError::InvalidIndex(idx));
            }
            let w = idx >> 6;
            let b = 1u64 << (idx & 63);
            if seen_missing[w] & b != 0 {
                return Err(FecError::DuplicateIndex(idx));
            }
            seen_missing[w] |= b;
        }

        // Validate received shards and choose the first k distinct ones.
        let mut seen = [0u64; 4];
        let mut have = 0usize;
        for (pos, &(idx, bytes)) in received.iter().enumerate() {
            if idx >= total {
                return Err(FecError::InvalidIndex(idx));
            }
            if bytes.len() < shard_len {
                return Err(FecError::LengthMismatch {
                    expected: shard_len,
                    got: bytes.len(),
                });
            }
            let w = idx >> 6;
            let b = 1u64 << (idx & 63);
            if seen[w] & b != 0 {
                return Err(FecError::DuplicateIndex(idx));
            }
            seen[w] |= b;
            if have < k {
                self.slot_pos[have] = pos;
                have += 1;
            }
        }
        if have < k {
            return Err(FecError::TooFewShards { have, need: k });
        }

        // Build augmented matrix [B | I], where row s of B is the coefficient
        // row of the s-th chosen shard.
        let stride = 2 * k;
        let aug = &mut self.aug[..k * stride];
        for s in 0..k {
            let idx = received[self.slot_pos[s]].0;
            let row = &mut aug[s * stride..s * stride + stride];
            row[..k].copy_from_slice(&self.coeffs[idx * k..idx * k + k]);
            row[k..stride].fill(0);
            row[k + s] = 1;
        }

        // Gauss-Jordan elimination in GF(2^8).
        let kernel = self.kernel;
        let row_tmp = &mut self.row_tmp[..stride];
        for col in 0..k {
            let mut piv = col;
            while piv < k && aug[piv * stride + col] == 0 {
                piv += 1;
            }
            if piv == k {
                return Err(FecError::SingularMatrix);
            }
            if piv != col {
                let (a, b) = aug.split_at_mut(piv * stride);
                let r1 = &mut a[col * stride..(col + 1) * stride];
                let r2 = &mut b[..stride];
                r1.swap_with_slice(r2);
            }
            let pivot = aug[col * stride + col];
            if pivot != 1 {
                let ip = gf_inv(pivot);
                for v in &mut aug[col * stride + col..col * stride + stride] {
                    *v = gf_mul(*v, ip);
                }
            }
            row_tmp.copy_from_slice(&aug[col * stride..col * stride + stride]);
            for r in 0..k {
                if r == col {
                    continue;
                }
                let f = aug[r * stride + col];
                if f == 0 {
                    continue;
                }
                let row = &mut aug[r * stride..r * stride + stride];
                let t: &FactorTables = &FACTOR_TABLES[f as usize];
                kernel.mul_add(row, &row_tmp[..], t);
            }
        }
        Ok(())
    }
}

/// Compute one recovered data shard: `dst = sum_s inv[data_idx][s] * shard_s`.
#[allow(clippy::too_many_arguments)]
fn apply_row(
    aug: &[u8],
    stride: usize,
    k: usize,
    slot_pos: &[usize],
    kernel: Kernel,
    received: &[(usize, &[u8])],
    data_idx: usize,
    shard_len: usize,
    dst: &mut [u8],
) {
    dst.fill(0);
    for s in 0..k {
        let coeff = aug[data_idx * stride + k + s];
        if coeff == 0 {
            continue;
        }
        let src = &received[slot_pos[s]].1[..shard_len];
        kernel.mul_add(dst, src, &FACTOR_TABLES[coeff as usize]);
    }
}
