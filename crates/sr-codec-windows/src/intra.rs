//! Intra-refresh and reference-frame invalidation helpers.
//!
//! Intra-refresh replaces a full IDR keyframe with a rolling band of
//! intra-coded macroblocks, so loss recovery costs one slice instead of a
//! whole frame (lower burst, lower latency). Reference invalidation tells the
//! encoder to drop specific reference frames after a loss, without a keyframe.
//!
//! All helpers here are pure and allocation-free so they can run on the hot
//! path (per-frame) without adding latency.

/// Minimum intra-refresh period in frames (must be > 0).
/// # Examples
///
/// ```
/// use sr_codec_windows::intra::MIN_INTRA_REFRESH_PERIOD;
/// let _ = MIN_INTRA_REFRESH_PERIOD;
/// ```
pub const MIN_INTRA_REFRESH_PERIOD: u32 = 1;
/// Maximum intra-refresh period in frames (safety cap).
/// # Examples
///
/// ```
/// use sr_codec_windows::intra::MAX_INTRA_REFRESH_PERIOD;
/// let _ = MAX_INTRA_REFRESH_PERIOD;
/// ```
pub const MAX_INTRA_REFRESH_PERIOD: u32 = 4096;

/// Validate an intra-refresh period.
/// # Examples
///
/// ```ignore
/// // Call `intra_refresh_period_valid` with valid arguments.
/// let _ = intra_refresh_period_valid();
/// ```
pub const fn intra_refresh_period_valid(period: u32) -> bool {
    period >= MIN_INTRA_REFRESH_PERIOD && period <= MAX_INTRA_REFRESH_PERIOD
}

/// Number of slices needed to cover `height` pixels with `slice_rows` rows per
/// slice (ceil division). Returns 0 when inputs are zero.
/// # Examples
///
/// ```ignore
/// // Call `intra_refresh_slice_count` with valid arguments.
/// let _ = intra_refresh_slice_count();
/// ```
pub const fn intra_refresh_slice_count(height: u32, slice_rows: u32) -> u32 {
    if height == 0 || slice_rows == 0 {
        return 0;
    }
    // saturating add to avoid overflow on extreme inputs.
    let num = height.saturating_add(slice_rows.saturating_sub(1));
    num / slice_rows
}

/// Validate a reference-invalidation range `[start, end)` (half-open) against
/// a stream length `total_frames`. Returns false when empty or out of bounds.
/// # Examples
///
/// ```ignore
/// // Call `invalidation_range_valid` with valid arguments.
/// let _ = invalidation_range_valid();
/// ```
pub const fn invalidation_range_valid(start: u32, end: u32, total_frames: u32) -> bool {
    start < end && end <= total_frames
}

/// Clamp an invalidation range to `[0, total_frames)`.
/// # Examples
///
/// ```ignore
/// // Call `clamp_invalidation_range` with valid arguments.
/// let _ = clamp_invalidation_range();
/// ```
pub const fn clamp_invalidation_range(start: u32, end: u32, total_frames: u32) -> (u32, u32) {
    let s = if start > total_frames {
        total_frames
    } else {
        start
    };
    let e = if end > total_frames {
        total_frames
    } else {
        end
    };
    if s > e {
        (e, e)
    } else {
        (s, e)
    }
}

/// True when intra-refresh should be preferred over a full keyframe for the
/// given loss severity (0.0..=1.0). Low loss (< 0.05) favours intra-refresh;
/// higher loss favours a full IDR.
/// # Examples
///
/// ```ignore
/// // Call `prefer_intra_refresh` with valid arguments.
/// let _ = prefer_intra_refresh();
/// ```
pub const fn prefer_intra_refresh(loss_rate: f32) -> bool {
    loss_rate < 0.05
}

/// Bitmask of invalidation flags (kept as u32 for FFI friendliness).
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::intra::flags;
/// ```
pub mod flags {
    /// Invalidate the single reference frame at the given index.
    /// # Examples
    ///
    /// ```
    /// use sr_codec_windows::intra::flags::SINGLE;
    /// let _ = SINGLE;
    /// ```
    pub const SINGLE: u32 = 1 << 0;
    /// Invalidate all reference frames in the GOP.
    /// # Examples
    ///
    /// ```
    /// use sr_codec_windows::intra::flags::ALL;
    /// let _ = ALL;
    /// ```
    pub const ALL: u32 = 1 << 1;
    /// Invalidate and request a fresh keyframe instead of intra-refresh.
    /// # Examples
    ///
    /// ```
    /// use sr_codec_windows::intra::flags::FORCE_IDR;
    /// let _ = FORCE_IDR;
    /// ```
    pub const FORCE_IDR: u32 = 1 << 2;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intra_refresh_period_validation() {
        assert!(intra_refresh_period_valid(1));
        assert!(intra_refresh_period_valid(60));
        assert!(intra_refresh_period_valid(MAX_INTRA_REFRESH_PERIOD));
        assert!(!intra_refresh_period_valid(0));
        assert!(!intra_refresh_period_valid(MAX_INTRA_REFRESH_PERIOD + 1));
    }

    #[test]
    fn intra_refresh_slice_count_basic() {
        assert_eq!(intra_refresh_slice_count(1080, 32), 34); // 1080/32=33.75 -> 34
        assert_eq!(intra_refresh_slice_count(1080, 1080), 1);
        assert_eq!(intra_refresh_slice_count(0, 32), 0);
        assert_eq!(intra_refresh_slice_count(1080, 0), 0);
    }

    #[test]
    fn invalidation_range_validation() {
        assert!(invalidation_range_valid(0, 5, 10));
        assert!(invalidation_range_valid(5, 10, 10));
        assert!(!invalidation_range_valid(5, 5, 10)); // empty
        assert!(!invalidation_range_valid(5, 11, 10)); // out of bounds
        assert!(!invalidation_range_valid(10, 5, 10)); // inverted
    }

    #[test]
    fn clamp_invalidation_range_basic() {
        assert_eq!(clamp_invalidation_range(2, 7, 10), (2, 7));
        assert_eq!(clamp_invalidation_range(8, 20, 10), (8, 10));
        assert_eq!(clamp_invalidation_range(15, 20, 10), (10, 10));
        assert_eq!(clamp_invalidation_range(3, 1, 10), (1, 1));
    }

    #[test]
    fn prefer_intra_refresh_threshold() {
        assert!(prefer_intra_refresh(0.0));
        assert!(prefer_intra_refresh(0.04));
        assert!(!prefer_intra_refresh(0.05));
        assert!(!prefer_intra_refresh(0.5));
    }

    #[test]
    fn flags_are_distinct() {
        assert_ne!(flags::SINGLE, flags::ALL);
        assert_ne!(flags::ALL, flags::FORCE_IDR);
        assert_eq!(flags::SINGLE & flags::ALL, 0);
    }

    #[test]
    fn clamp_handles_u32_max() {
        assert_eq!(clamp_invalidation_range(0, u32::MAX, 10), (0, 10));
        assert_eq!(clamp_invalidation_range(u32::MAX, u32::MAX, 10), (10, 10));
    }

    #[test]
    fn slice_count_no_overflow() {
        assert_eq!(intra_refresh_slice_count(u32::MAX, 1), u32::MAX);
        assert_eq!(intra_refresh_slice_count(1, u32::MAX), 1);
    }

    #[test]
    fn prefer_intra_refresh_nan() {
        // NaN is not < 0.05, so not preferred.
        assert!(!prefer_intra_refresh(f32::NAN));
    }
}
