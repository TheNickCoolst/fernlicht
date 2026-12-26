//! Pure helpers for cursor positions. Platform independent.

/// Normalize a pixel position into the `0..=65535` range used by
/// [`sr_core::CursorUpdate`].
///
/// # Examples
///
/// ```
/// use sr_capture_linux::cursor::normalize;
/// assert_eq!(normalize(0, 0, 100, 100), (0, 0));
/// assert_eq!(normalize(100, 100, 100, 100), (65535, 65535));
/// ```
#[inline]
pub fn normalize(px: i32, py: i32, width: u32, height: u32) -> (u16, u16) {
    let x = if width == 0 {
        0u16
    } else {
        let v = (px as i64 * 65535) / width as i64;
        if v <= 0 {
            0u16
        } else if v >= 65535 {
            65535u16
        } else {
            v as u16
        }
    };
    let y = if height == 0 {
        0u16
    } else {
        let v = (py as i64 * 65535) / height as i64;
        if v <= 0 {
            0u16
        } else if v >= 65535 {
            65535u16
        } else {
            v as u16
        }
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_corners() {
        assert_eq!(normalize(0, 0, 100, 100), (0, 0));
        assert_eq!(normalize(99, 99, 100, 100), (64879, 64879));
        assert_eq!(normalize(1000, -5, 100, 100), (65535, 0));
    }

    #[test]
    fn adversarial_extremes() {
        assert_eq!(normalize(i32::MIN, i32::MIN, u32::MAX, u32::MAX), (0, 0));
        assert_eq!(
            normalize(i32::MAX, i32::MAX, u32::MAX, u32::MAX),
            (32767, 32767)
        );
        assert_eq!(normalize(i32::MIN, i32::MAX, 1, 1), (0, 65535));
        // Large dimensions must not overflow.
        assert_eq!(normalize(10, 10, u32::MAX, u32::MAX), (0, 0));
    }

    #[test]
    fn normalize_boundaries() {
        assert_eq!(normalize(0, 0, 1, 1), (0, 0));
        assert_eq!(normalize(1, 1, 1, 1), (65535, 65535));
        assert_eq!(normalize(-1, -1, 10, 10), (0, 0));
        assert_eq!(normalize(10, 10, 10, 10), (65535, 65535));
        assert_eq!(normalize(5, 5, 10, 10), (32767, 32767));
    }

    #[test]
    fn normalize_large_negative() {
        assert_eq!(normalize(i32::MIN, 0, 10, 10), (0, 0));
    }

    #[test]
    fn normalize_zero_size() {
        assert_eq!(normalize(5, 5, 0, 0), (0, 0));
    }

    #[test]
    fn property_normalize_range() {
        for px in [i32::MIN, -1, 0, 1, 5, 100, i32::MAX] {
            for py in [i32::MIN, -1, 0, 1, 5, 100, i32::MAX] {
                for w in [0u32, 1, 2, 10, u32::MAX] {
                    for h in [0u32, 1, 2, 10, u32::MAX] {
                        let (x, y) = normalize(px, py, w, h);
                        // u16 is always within range; touch the values.
                        let _ = (x, y);
                    }
                }
            }
        }
    }

    #[test]
    fn property_normalize_monotonic_for_positive() {
        let (a, _) = normalize(0, 0, 100, 100);
        let (b, _) = normalize(50, 0, 100, 100);
        let (c, _) = normalize(100, 0, 100, 100);
        assert!(a <= b);
        assert!(b <= c);
    }
}
