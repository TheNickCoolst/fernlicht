//! Cauchy parity matrix coefficients over GF(2^8).

use crate::gf256::inv;
use crate::{FecError, Result};

/// Maximum total shards (`k + r`) because GF(2^8) has 256 elements.
pub(crate) const MAX_SHARDS: usize = 256;

/// Validate `(k, r)`.
pub(crate) fn validate_counts(k: usize, r: usize) -> Result<()> {
    if k == 0 || k + r > MAX_SHARDS {
        return Err(FecError::InvalidShardCount { data: k, parity: r });
    }
    Ok(())
}

/// Cauchy coefficient `C[row][col] = 1 / ((k + row) XOR col)`.
///
/// `row < r` and `col < k` with `k + r <= 256`; `k + row` and `col` are always
/// distinct so the inverse exists and every square submatrix is invertible
/// (MDS property).
#[inline]
pub(crate) fn cauchy(k: usize, row: usize, col: usize) -> u8 {
    inv(((k + row) as u8) ^ (col as u8))
}

/// Build the full coefficient matrix `(k + r) x k`:
/// rows `0..k` are the identity (data shards), rows `k..k+r` are the Cauchy
/// parity rows.
pub(crate) fn build_coeffs(k: usize, r: usize) -> Vec<u8> {
    let mut coeffs = vec![0u8; (k + r) * k];
    for i in 0..k {
        coeffs[i * k + i] = 1;
    }
    for row in 0..r {
        for col in 0..k {
            coeffs[(k + row) * k + col] = cauchy(k, row, col);
        }
    }
    coeffs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf256::{inv, mul};

    /// Invert a small square matrix; `None` when singular.
    fn invert(mut m: Vec<u8>, n: usize) -> Option<Vec<u8>> {
        let mut a = vec![0u8; n * 2 * n];
        for r in 0..n {
            a[r * 2 * n..r * 2 * n + n].copy_from_slice(&m[r * n..(r + 1) * n]);
            a[r * 2 * n + n + r] = 1;
        }
        for col in 0..n {
            let piv = (col..n).find(|&r| a[r * 2 * n + col] != 0)?;
            if piv != col {
                for c in 0..2 * n {
                    a.swap(col * 2 * n + c, piv * 2 * n + c);
                }
            }
            let ip = inv(a[col * 2 * n + col]);
            for c in 0..2 * n {
                a[col * 2 * n + c] = mul(a[col * 2 * n + c], ip);
            }
            for r in 0..n {
                if r != col {
                    let f = a[r * 2 * n + col];
                    if f != 0 {
                        for c in 0..2 * n {
                            let v = mul(f, a[col * 2 * n + c]);
                            a[r * 2 * n + c] ^= v;
                        }
                    }
                }
            }
        }
        m.clear();
        let mut out = vec![0u8; n * n];
        for r in 0..n {
            out[r * n..(r + 1) * n].copy_from_slice(&a[r * 2 * n + n..r * 2 * n + 2 * n]);
        }
        Some(out)
    }

    #[test]
    fn cauchy_entries_are_nonzero() {
        for (k, r) in [(1usize, 1usize), (4, 2), (8, 4), (64, 16), (240, 16)] {
            let c = build_coeffs(k, r);
            for row in 0..r {
                for col in 0..k {
                    assert_ne!(c[(k + row) * k + col], 0, "k={k} r={r}");
                }
            }
        }
    }

    #[test]
    fn every_square_submatrix_of_cauchy_part_is_invertible() {
        // MDS property: every square submatrix of the Cauchy parity matrix is
        // invertible (checked for all row/column subsets up to size 4).
        for k in 1..=6usize {
            for r in 1..=4usize {
                let row_total = 1usize << r;
                for row_mask in 1..row_total {
                    let rows: Vec<usize> = (0..r).filter(|i| row_mask & (1 << i) != 0).collect();
                    let n = rows.len();
                    if n > 4 || n > k {
                        continue;
                    }
                    let col_total = 1usize << k;
                    for col_mask in 0..col_total {
                        let cols: Vec<usize> =
                            (0..k).filter(|i| col_mask & (1 << i) != 0).collect();
                        if cols.len() != n {
                            continue;
                        }
                        let mut m = vec![0u8; n * n];
                        for (ri, &row) in rows.iter().enumerate() {
                            for (ci, &col) in cols.iter().enumerate() {
                                m[ri * n + ci] = cauchy(k, row, col);
                            }
                        }
                        assert!(
                            invert(m, n).is_some(),
                            "k={k} r={r} rows={rows:?} cols={cols:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn any_k_of_k_plus_r_coefficient_rows_are_invertible() {
        // Systematic generator [I; C]: any k rows form an invertible k x k matrix.
        for k in 1..=5usize {
            for r in 1..=3usize {
                let coeffs = build_coeffs(k, r);
                let rows_all = k + r;
                let total = 1usize << rows_all;
                for mask in 0..total {
                    if mask.count_ones() as usize != k {
                        continue;
                    }
                    let rows: Vec<usize> = (0..rows_all).filter(|i| mask & (1 << i) != 0).collect();
                    let mut m = vec![0u8; k * k];
                    for (ri, &row) in rows.iter().enumerate() {
                        m[ri * k..(ri + 1) * k].copy_from_slice(&coeffs[row * k..(row + 1) * k]);
                    }
                    assert!(invert(m, k).is_some(), "k={k} r={r} rows={rows:?}");
                }
            }
        }
    }

    #[test]
    fn invalid_counts_rejected() {
        assert!(validate_counts(0, 1).is_err());
        assert!(validate_counts(1, 256).is_err());
        assert!(validate_counts(256, 1).is_err());
        assert!(validate_counts(256, 0).is_ok());
        assert!(validate_counts(64, 16).is_ok());
    }
}
