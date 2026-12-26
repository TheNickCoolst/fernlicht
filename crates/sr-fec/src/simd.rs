//! SIMD multiply-by-constant kernels for GF(2^8).
//!
//! A constant multiply is a 4-bit split lookup:
//! `a * v = TLO[v & 0x0F] ^ THI[v >> 4]`, where `TLO[n] = a*n` and
//! `THI[n] = a*(n<<4)`. Each table is 16 bytes, so a single byte shuffle
//! (`vqtbl1q_u8` on NEON, `_mm_shuffle_epi8` on SSSE3, `_mm256_shuffle_epi8`
//! on AVX2) handles 16 or 32 bytes per step. All 256 factor tables are built
//! at compile time into a single 8 KB read-only static.

use crate::gf256::make_tables;

/// Nibble-split multiply tables for one constant factor.
/// `lo[n] = a * n`, `hi[n] = a * (n << 4)` for `n` in `0..16`.
#[repr(align(32))]
#[derive(Clone, Copy)]
pub(crate) struct FactorTables {
    pub lo: [u8; 16],
    pub hi: [u8; 16],
}

const fn build_factor_tables() -> [FactorTables; 256] {
    let (exp, log) = make_tables();
    let zero = FactorTables {
        lo: [0; 16],
        hi: [0; 16],
    };
    let mut out = [zero; 256];
    let mut a = 0usize;
    while a < 256 {
        let mut n = 0usize;
        while n < 16 {
            if a == 0 || n == 0 {
                out[a].lo[n] = 0;
            } else {
                out[a].lo[n] = exp[log[a] as usize + log[n] as usize];
            }
            let v = n << 4;
            if a == 0 || v == 0 {
                out[a].hi[n] = 0;
            } else {
                out[a].hi[n] = exp[log[a] as usize + log[v] as usize];
            }
            n += 1;
        }
        a += 1;
    }
    out
}

/// All 256 factor tables, indexed directly by the coefficient byte.
pub(crate) static FACTOR_TABLES: [FactorTables; 256] = build_factor_tables();

/// Selects the multiply kernel at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kernel {
    Scalar,
    #[cfg(target_arch = "aarch64")]
    Neon,
    #[cfg(target_arch = "x86_64")]
    Ssse3,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl Kernel {
    /// Detect the best kernel for this CPU.
    pub(crate) fn detect() -> Kernel {
        #[cfg(target_arch = "aarch64")]
        {
            if std::arch::is_aarch64_feature_detected!("neon") {
                return Kernel::Neon;
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                return Kernel::Avx2;
            }
            if std::arch::is_x86_feature_detected!("ssse3") {
                return Kernel::Ssse3;
            }
        }
        Kernel::Scalar
    }

    /// Human-readable kernel name (for logs and benchmarks).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kernel::Scalar => "scalar",
            #[cfg(target_arch = "aarch64")]
            Kernel::Neon => "neon",
            #[cfg(target_arch = "x86_64")]
            Kernel::Ssse3 => "ssse3",
            #[cfg(target_arch = "x86_64")]
            Kernel::Avx2 => "avx2",
        }
    }

    /// `dst[i] ^= tables * src[i]` for `i` in `0..min(dst.len(), src.len())`.
    ///
    /// `dst` and `src` must not overlap.
    #[inline]
    pub(crate) fn mul_add(self, dst: &mut [u8], src: &[u8], tables: &FactorTables) {
        let n = dst.len().min(src.len());
        let dst = &mut dst[..n];
        let src = &src[..n];
        match self {
            Kernel::Scalar => scalar_mul_add(dst, src, tables),
            #[cfg(target_arch = "aarch64")]
            Kernel::Neon => unsafe { neon_mul_add(dst, src, tables) },
            #[cfg(target_arch = "x86_64")]
            Kernel::Ssse3 => unsafe { ssse3_mul_add(dst, src, tables) },
            #[cfg(target_arch = "x86_64")]
            Kernel::Avx2 => unsafe { avx2_mul_add(dst, src, tables) },
        }
    }
}

#[inline]
fn scalar_mul_add(dst: &mut [u8], src: &[u8], tables: &FactorTables) {
    let lo = &tables.lo;
    let hi = &tables.hi;
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d ^= lo[(s & 0x0f) as usize] ^ hi[(s >> 4) as usize];
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon_mul_add(dst: &mut [u8], src: &[u8], tables: &FactorTables) {
    use std::arch::aarch64::*;
    let tbl_lo = unsafe { vld1q_u8(tables.lo.as_ptr()) };
    let tbl_hi = unsafe { vld1q_u8(tables.hi.as_ptr()) };
    let mask = vdupq_n_u8(0x0f);
    let n = dst.len();
    let mut i = 0usize;
    while i + 16 <= n {
        let s = unsafe { vld1q_u8(src.as_ptr().add(i)) };
        let d = unsafe { vld1q_u8(dst.as_ptr().add(i)) };
        let lo = vqtbl1q_u8(tbl_lo, vandq_u8(s, mask));
        let hi = vqtbl1q_u8(tbl_hi, vshrq_n_u8(s, 4));
        let r = veorq_u8(d, veorq_u8(lo, hi));
        unsafe { vst1q_u8(dst.as_mut_ptr().add(i), r) };
        i += 16;
    }
    if i < n {
        let t = FactorTables {
            lo: tables.lo,
            hi: tables.hi,
        };
        scalar_mul_add(&mut dst[i..], &src[i..], &t);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn ssse3_mul_add(dst: &mut [u8], src: &[u8], tables: &FactorTables) {
    use std::arch::x86_64::*;
    let tbl_lo = unsafe { _mm_loadu_si128(tables.lo.as_ptr() as *const __m128i) };
    let tbl_hi = unsafe { _mm_loadu_si128(tables.hi.as_ptr() as *const __m128i) };
    let mask = _mm_set1_epi8(0x0f);
    let n = dst.len();
    let mut i = 0usize;
    while i + 16 <= n {
        let s = unsafe { _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i) };
        let d = unsafe { _mm_loadu_si128(dst.as_ptr().add(i) as *const __m128i) };
        let lo = _mm_shuffle_epi8(tbl_lo, _mm_and_si128(s, mask));
        let hi = _mm_shuffle_epi8(tbl_hi, _mm_and_si128(_mm_srli_epi16(s, 4), mask));
        let r = _mm_xor_si128(d, _mm_xor_si128(lo, hi));
        unsafe { _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, r) };
        i += 16;
    }
    if i < n {
        let t = FactorTables {
            lo: tables.lo,
            hi: tables.hi,
        };
        scalar_mul_add(&mut dst[i..], &src[i..], &t);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avx2_mul_add(dst: &mut [u8], src: &[u8], tables: &FactorTables) {
    use std::arch::x86_64::*;
    let tbl_lo = _mm256_broadcastsi128_si256(unsafe {
        _mm_loadu_si128(tables.lo.as_ptr() as *const __m128i)
    });
    let tbl_hi = _mm256_broadcastsi128_si256(unsafe {
        _mm_loadu_si128(tables.hi.as_ptr() as *const __m128i)
    });
    let mask = _mm256_set1_epi8(0x0f);
    let n = dst.len();
    let mut i = 0usize;
    while i + 32 <= n {
        let s = unsafe { _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i) };
        let d = unsafe { _mm256_loadu_si256(dst.as_ptr().add(i) as *const __m256i) };
        let lo = _mm256_shuffle_epi8(tbl_lo, _mm256_and_si256(s, mask));
        let hi = _mm256_shuffle_epi8(tbl_hi, _mm256_and_si256(_mm256_srli_epi16(s, 4), mask));
        let r = _mm256_xor_si256(d, _mm256_xor_si256(lo, hi));
        unsafe { _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, r) };
        i += 32;
    }
    if i < n {
        let t = FactorTables {
            lo: tables.lo,
            hi: tables.hi,
        };
        scalar_mul_add(&mut dst[i..], &src[i..], &t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf256::mul;

    fn mul_ref(dst: &mut [u8], src: &[u8], factor: u8) {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d ^= mul(factor, s);
        }
    }

    #[test]
    fn factor_tables_are_correct() {
        for a in 0..=255u8 {
            let t = &FACTOR_TABLES[a as usize];
            for n in 0..16u8 {
                assert_eq!(t.lo[n as usize], mul(a, n));
                assert_eq!(t.hi[n as usize], mul(a, n << 4));
            }
        }
    }

    #[test]
    fn scalar_and_detected_kernel_match_reference() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rng = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let detected = Kernel::detect();
        for len in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 63, 64, 100, 1200] {
            let src: Vec<u8> = (0..len).map(|_| (rng() & 0xff) as u8).collect();
            let init: Vec<u8> = (0..len).map(|_| (rng() & 0xff) as u8).collect();
            for factor in [0u8, 1, 2, 3, 7, 17, 53, 128, 200, 255] {
                let mut a = init.clone();
                mul_ref(&mut a, &src, factor);
                let mut b = init.clone();
                scalar_mul_add(&mut b, &src, &FACTOR_TABLES[factor as usize]);
                assert_eq!(a, b, "scalar len={len} factor={factor}");
                let mut c = init.clone();
                detected.mul_add(&mut c, &src, &FACTOR_TABLES[factor as usize]);
                assert_eq!(a, c, "kernel={} len={len} factor={factor}", detected.name());
            }
        }
    }
}
