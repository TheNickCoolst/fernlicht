//! GF(2^8) arithmetic with primitive polynomial `0x11D` (x^8 + x^4 + x^3 + x^2 + 1).
//!
//! Log/exp tables are built at compile time. `EXP` is doubled (512 bytes) so
//! that `EXP[LOG[a] + LOG[b]]` needs no modulo.

/// Build the log and doubled exp tables at compile time.
pub(crate) const fn make_tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        let mut x2 = x << 1;
        if x2 & 0x100 != 0 {
            x2 ^= 0x11d;
        }
        x = x2;
        i += 1;
    }
    let mut j = 255usize;
    while j < 512 {
        exp[j] = exp[j - 255];
        j += 1;
    }
    (exp, log)
}

const TABLES: ([u8; 512], [u8; 256]) = make_tables();
pub(crate) static EXP: [u8; 512] = TABLES.0;
pub(crate) static LOG: [u8; 256] = TABLES.1;

/// Multiply two field elements.
#[inline]
pub(crate) fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        EXP[LOG[a as usize] as usize + LOG[b as usize] as usize]
    }
}

/// Multiplicative inverse (`a` must be non-zero).
#[inline]
pub(crate) fn inv(a: u8) -> u8 {
    debug_assert!(a != 0, "inverse of zero");
    EXP[255 - LOG[a as usize] as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference multiply using shift-and-xor polynomial reduction.
    fn mul_ref(mut a: u8, mut b: u8) -> u8 {
        let mut p = 0u8;
        for _ in 0..8 {
            if b & 1 != 0 {
                p ^= a;
            }
            let hi = a & 0x80;
            a <<= 1;
            if hi != 0 {
                a ^= 0x1d;
            }
            b >>= 1;
        }
        p
    }

    #[test]
    fn tables_match_reference_for_all_pairs() {
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                assert_eq!(mul(a, b), mul_ref(a, b), "a={a} b={b}");
            }
        }
    }

    #[test]
    fn inv_is_inverse() {
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a)), 1, "a={a}");
        }
    }

    #[test]
    fn exp_log_are_inverse() {
        for i in 0..255usize {
            assert_eq!(LOG[EXP[i] as usize] as usize, i);
        }
        assert_eq!(EXP[255], EXP[0]);
        assert_eq!(EXP[510], EXP[0]);
    }
}
