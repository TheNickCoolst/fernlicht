//! Pure conversion helpers for `sr-codec-windows`.
//!
//! The hot path converts a BGRA capture texture to NV12 with a single GPU
//! `VideoProcessorBlt`. These helpers compute the resulting strides and sizes
//! without allocating, so the encoder can size its reusable buffers once at
//! `configure` time.

use crate::latency::nv12_frame_bytes;

/// Alignment (in bytes) required for NV12 surface strides by most D3D11
/// video processors. 16 is the safe minimum; 256 is preferred for tiling.
/// # Examples
///
/// ```
/// use sr_codec_windows::convert::NV12_STRIDE_ALIGNMENT;
/// let _ = NV12_STRIDE_ALIGNMENT;
/// ```
pub const NV12_STRIDE_ALIGNMENT: u32 = 16;

/// Round `value` up to a multiple of `align` (power of two expected).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `align_up` with valid arguments.
/// let _ = align_up();
/// ```
pub const fn align_up(value: u32, align: u32) -> u32 {
    if align == 0 {
        return value;
    }
    // Fast path for the common power-of-two alignments (16, 256, ...):
    // a single mask, no division. Generic path handles any alignment.
    if align & (align - 1) == 0 {
        let summed = value.saturating_add(align - 1);
        summed & !(align - 1)
    } else {
        let add = align.saturating_sub(1);
        let summed = value.saturating_add(add);
        (summed / align) * align
    }
}

/// Compute the (possibly padded) row stride in bytes for an NV12 plane.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_stride` with valid arguments.
/// let _ = nv12_stride();
/// ```
pub fn nv12_stride(width: u32, align: u32) -> u32 {
    align_up(width, align)
}

/// Compute the total byte size of an NV12 frame with aligned strides.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_aligned_frame_bytes` with valid arguments.
/// let _ = nv12_aligned_frame_bytes();
/// ```
pub fn nv12_aligned_frame_bytes(width: u32, height: u32, align: u32) -> u64 {
    let stride = nv12_stride(width, align);
    nv12_frame_bytes(width, height, stride)
}

/// True when `width` and `height` are valid NV12 dimensions (even, non-zero).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_dims_valid` with valid arguments.
/// let _ = nv12_dims_valid();
/// ```
pub fn nv12_dims_valid(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2)
}

/// Number of NV12 textures needed in the overlap ring for a one-in-one-out
/// encoder that also runs a GPU convert pass.
/// # Examples
///
/// ```
/// use sr_codec_windows::convert::NV12_RING_TEXTURES;
/// let _ = NV12_RING_TEXTURES;
/// ```
pub const NV12_RING_TEXTURES: usize = 3;

/// Index into the NV12 ring for the frame currently being converted, given
/// the frame counter. Wraps at `NV12_RING_TEXTURES`.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `nv12_ring_slot` with valid arguments.
/// let _ = nv12_ring_slot();
/// ```
pub const fn nv12_ring_slot(frame_counter: u64) -> usize {
    (frame_counter as usize) % NV12_RING_TEXTURES
}

// ---------------------------------------------------------------------------
// P010 (10-bit 4:2:0) helpers for the HDR path.
// ---------------------------------------------------------------------------

/// P010 luma row stride in bytes for `width` pixels (2 bytes per pixel).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `p010_luma_stride` with valid arguments.
/// let _ = p010_luma_stride();
/// ```
pub const fn p010_luma_stride(width: u32, align: u32) -> u32 {
    // each pixel 2 bytes; align to `align` bytes.
    let base = width.saturating_mul(2);
    // Reuse the shared align_up helper (power-of-two fast path + generic).
    align_up(base, align)
}

/// P010 chroma row stride (same as luma stride).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `p010_chroma_stride` with valid arguments.
/// let _ = p010_chroma_stride();
/// ```
pub const fn p010_chroma_stride(width: u32, align: u32) -> u32 {
    p010_luma_stride(width, align)
}

/// P010 chroma height (ceil division by 2).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `p010_chroma_height` with valid arguments.
/// let _ = p010_chroma_height();
/// ```
pub const fn p010_chroma_height(height: u32) -> u32 {
    (height >> 1) + (height & 1)
}

/// Total byte size of a P010 frame with aligned strides.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `p010_frame_bytes` with valid arguments.
/// let _ = p010_frame_bytes();
/// ```
pub fn p010_frame_bytes(width: u32, height: u32, align: u32) -> u64 {
    let stride = p010_luma_stride(width, align) as u64;
    let chroma_h = p010_chroma_height(height) as u64;
    stride.saturating_mul((height as u64).saturating_add(chroma_h))
}

/// Tightly packed BGRA row stride in bytes (4 bytes per pixel).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `bgra_stride` with valid arguments.
/// let _ = bgra_stride();
/// ```
pub const fn bgra_stride(width: u32) -> u32 {
    width.saturating_mul(4)
}

/// Total byte size of a tightly packed BGRA frame.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `bgra_frame_bytes` with valid arguments.
/// let _ = bgra_frame_bytes();
/// ```
pub fn bgra_frame_bytes(width: u32, height: u32) -> u64 {
    (bgra_stride(width) as u64).saturating_mul(height as u64)
}

/// True when dimensions are valid for P010 (even, non-zero).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `p010_dims_valid` with valid arguments.
/// let _ = p010_dims_valid();
/// ```
pub fn p010_dims_valid(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_up_basic() {
        assert_eq!(align_up(0, 16), 0);
        assert_eq!(align_up(1, 16), 16);
        assert_eq!(align_up(16, 16), 16);
        assert_eq!(align_up(17, 16), 32);
        assert_eq!(align_up(1920, 16), 1920); // 1920 % 16 == 0
        assert_eq!(align_up(1920, 256), 2048);
        assert_eq!(align_up(5, 0), 5);
    }

    #[test]
    fn nv12_stride_and_bytes() {
        assert_eq!(nv12_stride(1920, 16), 1920);
        assert_eq!(nv12_stride(1921, 16), 1936);
        let bytes = nv12_aligned_frame_bytes(1920, 1080, 16);
        // luma 1920*1080 + chroma 1920*540
        assert_eq!(bytes, 1920 * 1080 + 1920 * 540);
    }

    #[test]
    fn nv12_dims_validity() {
        assert!(nv12_dims_valid(1920, 1080));
        assert!(!nv12_dims_valid(1920, 1081));
        assert!(!nv12_dims_valid(1921, 1080));
        assert!(!nv12_dims_valid(0, 1080));
    }

    #[test]
    fn align_up_adversarial() {
        // align == 0 must not divide/modulo by zero.
        assert_eq!(align_up(u32::MAX, 0), u32::MAX);
        // align not a power of two must not panic (best-effort mask).
        let _ = align_up(100, 3);
        // Large values: just ensure no panic.
        let _ = align_up(u32::MAX / 2, 16);
    }

    #[test]
    fn p010_stride_and_bytes() {
        assert_eq!(p010_luma_stride(1920, 16), 3840);
        assert_eq!(p010_chroma_height(1080), 540);
        let b = p010_frame_bytes(1920, 1080, 16);
        assert_eq!(b, 3840 * 1080 + 3840 * 540);
    }

    #[test]
    fn p010_dims_validity() {
        assert!(p010_dims_valid(1920, 1080));
        assert!(!p010_dims_valid(1920, 1081));
        assert!(!p010_dims_valid(0, 1080));
    }

    #[test]
    fn p010_align_zero() {
        // align 0 must not divide by zero.
        assert_eq!(p010_luma_stride(1920, 0), 3840);
        assert_eq!(
            p010_frame_bytes(1920, 1080, 0),
            3840u64 * 1080 + 3840u64 * 540
        );
    }

    #[test]
    fn p010_chroma_stride_matches_luma() {
        assert_eq!(p010_chroma_stride(1920, 16), p010_luma_stride(1920, 16));
    }

    #[test]
    fn align_up_basic_and_zero() {
        assert_eq!(align_up(0, 16), 0);
        assert_eq!(align_up(1, 16), 16);
        assert_eq!(align_up(16, 16), 16);
        assert_eq!(align_up(17, 16), 32);
        assert_eq!(align_up(100, 0), 100); // align 0 returns value
                                           // Non-power-of-two alignment now rounds up correctly.
        assert_eq!(align_up(100, 3), 102);
        assert_eq!(align_up(10, 6), 12);
        assert_eq!(align_up(12, 6), 12);
    }

    #[test]
    fn nv12_stride_basic() {
        assert_eq!(nv12_stride(1920, 16), 1920);
        assert_eq!(nv12_stride(1921, 16), 1936);
    }

    #[test]
    fn nv12_dims_validity_edge() {
        assert!(nv12_dims_valid(1920, 1080));
        assert!(!nv12_dims_valid(0, 1080));
        assert!(!nv12_dims_valid(1920, 0));
        assert!(!nv12_dims_valid(1921, 1080));
    }

    #[test]
    fn align_up_power_of_two_fast_path_matches_generic() {
        for &align in &[1u32, 2, 4, 8, 16, 32, 64, 128, 256] {
            for &v in &[0u32, 1, 2, align - 1, align, align + 1, 1000, u32::MAX / 2] {
                // Compare power-of-two path result against the generic formula.
                let generic = {
                    let a = align.saturating_sub(1);
                    let s = v.saturating_add(a);
                    (s / align) * align
                };
                assert_eq!(align_up(v, align), generic, "align={align} v={v}");
            }
        }
    }

    #[test]
    fn bgra_stride_overflow_safe() {
        // saturating multiply must not panic or wrap.
        assert_eq!(bgra_stride(u32::MAX), u32::MAX);
        assert_eq!(bgra_frame_bytes(u32::MAX, 1), u32::MAX as u64);
        assert_eq!(bgra_stride(0), 0);
    }

    #[test]
    fn bgra_stride_and_bytes() {
        assert_eq!(bgra_stride(1920), 7680);
        assert_eq!(bgra_frame_bytes(1920, 1080), 7680u64 * 1080);
        assert_eq!(bgra_stride(0), 0);
    }

    #[test]
    fn nv12_ring_slot_wraps() {
        assert_eq!(nv12_ring_slot(0), 0);
        assert_eq!(nv12_ring_slot(2), 2);
        assert_eq!(nv12_ring_slot(3), 0);
        assert_eq!(nv12_ring_slot(5), 2);
    }
}
