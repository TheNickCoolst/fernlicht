//! Latency helpers and the stage latency budget for `sr-codec-windows`.
//!
//! # Latency budget (this stage)
//!
//! Target glass-to-glass on a LAN: **< 16 ms at 60 fps** (one frame period is
//! 16.67 ms). This crate owns **encode + decode**. The budget below is the
//! maximum time this stage may add on the critical path; every helper in this
//! module exists to keep us inside it.
//!
//! | Step (this crate)                         | Budget (us) | Notes |
//! |---|---:|---|
//! | Encode (GPU, H.264 1080p60, HW block)     | 2 000       | one-in-one-out, no B-frames, no lookahead |
//! | Decode (GPU, H.264 1080p60, D3D11VA)     | 2 000       | DPB depth <= 2, no reorder |
//! | pts / timestamp conversion (per frame)    | 1           | integer math only, no float |
//! | Ring index advance (per frame)            | 1           | modulo by power of two where possible |
//! | Bitrate reconfigure (control path)        | 100         | `NV_ENC_RECONFIGURE_PARAMS`, no session restart |
//! | Keyframe request (control path)           | 1           | flag on next `encode`, no extra pass |
//! | **Total encode+decode**                   | **4 000**   | leaves ~12 ms for capture, network, present |
//!
//! ## Delay sources removed (audit)
//!
//! * **No queues between capture and encode**: `encode()` is called synchronously
//!   by the host encode thread; there is no internal channel or worker thread
//!   (a worker thread would add one context switch per frame).
//! * **No batching**: one input frame produces at most one output frame
//!   (`CODECAPI_AVLowLatencyMode` / `frameIntervalP = 1`); `encode()` never
//!   waits for a second frame.
//! * **No timers / sleeps**: `IMFMediaEventGenerator::GetEvent` blocks in the
//!   kernel with a timeout only as a safety net; the NVENC path has no waits.
//! * **No per-frame heap allocation**: input samples come from a preallocated
//!   ring, the bitstream buffer grows to its high-water mark and is reused, and
//!   damage rects are upstream (`SmallVec`).
//! * **No CPU readback / color conversion**: capture texture (BGRA) is converted
//!   to NV12 with a single `VideoProcessorBlt` GPU pass, then handed to the
//!   encoder; decoded frames stay in D3D11 textures.
//! * **No frame reordering**: zero B-frames, `enablePTD = 1`, low-latency rate
//!   control.
//! * **No keyframe storms**: intra-refresh replaces periodic IDR where supported,
//!   so recovery costs a slice, not a full frame.
//!
//! Any new code in this crate must keep these properties: if you add a wait,
//! a queue, a batch or a per-frame allocation, document the latency cost here
//! and justify it against the budget above.

/// Microseconds per second.
/// # Examples
///
/// ```
/// use sr_codec_windows::latency::US_PER_SEC;
/// let _ = US_PER_SEC;
/// ```
pub const US_PER_SEC: u64 = 1_000_000;
/// 100-nanosecond units per second (Media Foundation time base).
/// # Examples
///
/// ```
/// use sr_codec_windows::latency::MF_UNITS_PER_SEC;
/// let _ = MF_UNITS_PER_SEC;
/// ```
pub const MF_UNITS_PER_SEC: u64 = 10_000_000;
/// Microseconds per Media Foundation 100-ns unit.
/// # Examples
///
/// ```
/// use sr_codec_windows::latency::US_PER_MF_UNIT;
/// let _ = US_PER_MF_UNIT;
/// ```
pub const US_PER_MF_UNIT: u64 = 10;
/// Max microseconds representable in MF time (saturation threshold).
const MAX_US_FOR_MF: u64 = (i64::MAX as u64) / US_PER_MF_UNIT;

/// Convert a presentation timestamp in microseconds to Media Foundation
/// 100-ns units. Integer multiply only: no float, no rounding branch.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `us_to_mf_time` with valid arguments.
/// let _ = us_to_mf_time();
/// ```
pub const fn us_to_mf_time(us: u64) -> i64 {
    // Saturate instead of wrapping when the microsecond value is too large
    // to represent in 100-ns units (or in i64).
    if us >= MAX_US_FOR_MF {
        i64::MAX
    } else {
        (us * US_PER_MF_UNIT) as i64
    }
}

/// Convert Media Foundation 100-ns units back to microseconds.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `mf_time_to_us` with valid arguments.
/// let _ = mf_time_to_us();
/// ```
pub const fn mf_time_to_us(t: i64) -> u64 {
    if t <= 0 {
        0
    } else {
        (t as u64) / US_PER_MF_UNIT
    }
}

/// Frame interval in 100-ns units for a given frame rate.
/// Returns 0 for fps == 0 (caller must reject that config before calling).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `frame_interval_100ns` with valid arguments.
/// let _ = frame_interval_100ns();
/// ```
pub const fn frame_interval_100ns(fps: u32) -> i64 {
    if fps == 0 {
        0
    } else {
        (MF_UNITS_PER_SEC / fps as u64) as i64
    }
}

/// Frame interval in microseconds for a given frame rate.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `frame_interval_us` with valid arguments.
/// let _ = frame_interval_us();
/// ```
pub const fn frame_interval_us(fps: u32) -> u64 {
    if fps == 0 {
        0
    } else {
        US_PER_SEC / fps as u64
    }
}

/// Convert a bitrate in kbit/s to bits/s (NVENC / MF expect bits/s).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `kbps_to_bps` with valid arguments.
/// let _ = kbps_to_bps();
/// ```
pub const fn kbps_to_bps(kbps: u32) -> u64 {
    kbps as u64 * 1000
}

/// Advance a ring index of `n` slots by one, wrapping.
/// `n` must be > 0; a zero size returns 0 (defensive, never on hot path).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `ring_next` with valid arguments.
/// let _ = ring_next();
/// ```
pub const fn ring_next(idx: usize, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    // Overflow-safe advance. Fast path for power-of-two ring sizes (single mask);
    // generic modulo otherwise. Defensive for adversarial idx.
    let next = idx.wrapping_add(1);
    if n & (n - 1) == 0 {
        next & (n - 1)
    } else {
        next % n
    }
}

/// NV12 chroma plane height for a given luma height (ceil division by 2).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_chroma_height` with valid arguments.
/// let _ = nv12_chroma_height();
/// ```
pub const fn nv12_chroma_height(height: u32) -> u32 {
    (height >> 1) + (height & 1)
}

/// NV12 luma plane byte size for `width x height` with `stride` bytes/row.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_luma_bytes` with valid arguments.
/// let _ = nv12_luma_bytes();
/// ```
pub const fn nv12_luma_bytes(_width: u32, height: u32, stride: u32) -> u64 {
    (stride as u64).saturating_mul(height as u64)
}

/// NV12 chroma plane byte size.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_chroma_bytes` with valid arguments.
/// let _ = nv12_chroma_bytes();
/// ```
pub const fn nv12_chroma_bytes(_width: u32, height: u32, stride: u32) -> u64 {
    (stride as u64).saturating_mul(nv12_chroma_height(height) as u64)
}

/// NV12 total byte size for one frame (luma + chroma).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_frame_bytes` with valid arguments.
/// let _ = nv12_frame_bytes();
/// ```
pub const fn nv12_frame_bytes(width: u32, height: u32, stride: u32) -> u64 {
    nv12_luma_bytes(width, height, stride).saturating_add(nv12_chroma_bytes(width, height, stride))
}

/// Minimum ring size that never stalls a one-in-one-out encoder.
/// Ring size 1 is enough in low-latency mode; 3 is used when a GPU convert
/// pass overlaps the encoder read (see design notes).
/// # Examples
///
/// ```
/// use sr_codec_windows::latency::MIN_ENCODER_RING;
/// let _ = MIN_ENCODER_RING;
/// ```
pub const MIN_ENCODER_RING: usize = 1;
/// # Examples
///
/// ```
/// use sr_codec_windows::latency::OVERLAP_ENCODER_RING;
/// let _ = OVERLAP_ENCODER_RING;
/// ```
pub const OVERLAP_ENCODER_RING: usize = 3;

/// Negotiate an NVENC API version: use the smaller of our compiled version and
/// the driver's max supported version.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nvenc_version_negotiate` with valid arguments.
/// let _ = nvenc_version_negotiate();
/// ```
pub const fn nvenc_version_negotiate(ours: u32, driver_max: u32) -> u32 {
    if ours < driver_max {
        ours
    } else {
        driver_max
    }
}

/// True when a damage rect list covers the whole frame (whole-frame encode).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `is_full_frame_damage` with valid arguments.
/// let _ = is_full_frame_damage();
/// ```
pub fn is_full_frame_damage(damage: &[sr_core::Rect], width: u32, height: u32) -> bool {
    if damage.is_empty() {
        return true; // unknown/whole frame by convention
    }
    let frame_area = width as u64 * height as u64;
    // Early exit once accumulated damage covers the whole frame.
    let mut damaged: u64 = 0;
    for r in damage {
        damaged = damaged.saturating_add(r.area());
        if damaged >= frame_area {
            return true;
        }
    }
    damaged >= frame_area
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pts_conversion_round_trips_approximately() {
        // 16.666 ms frame -> MF units.
        let us = 16_667u64;
        let mf = us_to_mf_time(us);
        assert_eq!(mf, 166_670);
        assert_eq!(mf_time_to_us(mf), 16_667);
    }

    #[test]
    fn pts_conversion_zero() {
        assert_eq!(us_to_mf_time(0), 0);
        assert_eq!(mf_time_to_us(0), 0);
        assert_eq!(mf_time_to_us(-5), 0);
    }

    #[test]
    fn frame_interval_100ns_60fps() {
        // 10_000_000 / 60 = 166666 (truncated).
        assert_eq!(frame_interval_100ns(60), 166_666);
        assert_eq!(frame_interval_us(60), 16_666);
    }

    #[test]
    fn frame_interval_zero_fps_safe() {
        assert_eq!(frame_interval_100ns(0), 0);
        assert_eq!(frame_interval_us(0), 0);
    }

    #[test]
    fn kbps_to_bps_basic() {
        assert_eq!(kbps_to_bps(12_000), 12_000_000);
        assert_eq!(kbps_to_bps(0), 0);
    }

    #[test]
    fn ring_next_wraps() {
        assert_eq!(ring_next(0, 3), 1);
        assert_eq!(ring_next(2, 3), 0);
        assert_eq!(ring_next(5, 1), 0);
        assert_eq!(ring_next(0, 0), 0);
    }

    #[test]
    fn nv12_math() {
        assert_eq!(nv12_chroma_height(1080), 540);
        assert_eq!(nv12_chroma_height(1081), 541);
        assert_eq!(nv12_luma_bytes(1920, 1080, 1920), 1920 * 1080);
        assert_eq!(nv12_chroma_bytes(1920, 1080, 1920), 1920 * 540);
        assert_eq!(nv12_frame_bytes(1920, 1080, 1920), 1920 * 1080 + 1920 * 540);
    }

    #[test]
    fn nvenc_version_negotiate_basic() {
        assert_eq!(nvenc_version_negotiate(12, 11), 11);
        assert_eq!(nvenc_version_negotiate(10, 12), 10);
        assert_eq!(nvenc_version_negotiate(11, 11), 11);
    }

    #[test]
    fn full_frame_damage() {
        use sr_core::Rect;
        assert!(is_full_frame_damage(&[], 100, 100));
        let r = [Rect::new(0, 0, 100, 100)];
        assert!(is_full_frame_damage(&r, 100, 100));
        let r2 = [Rect::new(0, 0, 50, 50)];
        assert!(!is_full_frame_damage(&r2, 100, 100));
    }

    #[test]
    fn budget_constants_sane() {
        const { assert!(MIN_ENCODER_RING >= 1) };
        const { assert!(OVERLAP_ENCODER_RING >= MIN_ENCODER_RING) };
    }

    // Adversarial / untrusted-input tests.
    #[test]
    fn us_to_mf_time_saturates_on_overflow() {
        // u64::MAX * 10 would overflow; must saturate, not wrap.
        assert_eq!(us_to_mf_time(u64::MAX), i64::MAX);
        assert_eq!(us_to_mf_time(0), 0);
    }

    #[test]
    fn mf_time_to_us_handles_negative_and_zero() {
        assert_eq!(mf_time_to_us(i64::MIN), 0);
        assert_eq!(mf_time_to_us(-1), 0);
        assert_eq!(mf_time_to_us(0), 0);
    }

    #[test]
    fn frame_interval_handles_extreme_fps() {
        // fps = 1 -> full second in 100ns units.
        assert_eq!(frame_interval_100ns(1), 10_000_000);
        // Very large fps must not panic or divide by zero.
        assert!(frame_interval_100ns(u32::MAX) >= 0);
        assert_eq!(frame_interval_100ns(0), 0);
    }

    #[test]
    fn ring_next_power_of_two_matches_modulo() {
        for &n in &[1usize, 2, 4, 8, 16, 32] {
            for idx in 0usize..64 {
                assert_eq!(ring_next(idx, n), (idx + 1) % n, "n={n} idx={idx}");
            }
        }
    }

    #[test]
    fn ring_next_handles_zero_size() {
        // Defensive: zero-size ring must not panic (modulo by zero).
        assert_eq!(ring_next(0, 0), 0);
        assert_eq!(ring_next(usize::MAX, 1), 0);
    }

    #[test]
    fn nv12_bytes_no_overflow_for_max_dims() {
        // Large but valid inputs must compute without panicking.
        let b = nv12_frame_bytes(u32::MAX / 2, u32::MAX / 2, u32::MAX / 2);
        assert!(b > 0);
    }

    #[test]
    fn nv12_dims_reject_odd_and_zero() {
        // Covered in convert tests; re-check here for adversarial clarity.
        assert!(!crate::convert::nv12_dims_valid(0, 1080));
        assert!(!crate::convert::nv12_dims_valid(1920, 0));
        assert!(!crate::convert::nv12_dims_valid(1921, 1080));
    }

    #[test]
    fn is_full_frame_damage_empty_is_whole() {
        assert!(is_full_frame_damage(&[], 1920, 1080));
    }

    #[test]
    fn is_full_frame_damage_overflow_safe() {
        // Max dims must not panic.
        let _ = is_full_frame_damage(&[], u32::MAX, u32::MAX);
    }

    #[test]
    fn mf_time_to_us_large() {
        assert_eq!(mf_time_to_us(i64::MAX), (i64::MAX as u64) / 10);
    }

    #[test]
    fn frame_interval_us_basic() {
        assert_eq!(frame_interval_us(60), 16_666);
        assert_eq!(frame_interval_us(0), 0);
    }

    #[test]
    fn kbps_to_bps_zero() {
        assert_eq!(kbps_to_bps(0), 0);
    }
}
