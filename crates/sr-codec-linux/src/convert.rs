//! CPU pixel conversion helpers.
//!
//! The hot path on Linux is zero-copy DMA-BUF, so these helpers are used only
//! for the CPU fallback (`NativeSurface::Cpu`) and for tests. The integer math
//! is BT.709 limited range (Y 16..=235, Cb/Cr 16..=240), which is what H.264
//! and HEVC NV12 streams expect by default.

/// Maximum supported image dimension for CPU conversion (DoS guard).
const MAX_DIM: usize = 8192;

/// Clamp to the 8-bit range.
#[inline]
fn clamp_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

/// Convert one BGRA pixel to limited-range BT.709 `(Y, Cb, Cr)`.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::convert::bgra_to_yuv;
/// assert_eq!(bgra_to_yuv(0, 0, 0), (16, 128, 128));
/// ```
#[inline]
pub fn bgra_to_yuv(b: u8, g: u8, r: u8) -> (u8, u8, u8) {
    let y = ((47 * r as i32 + 157 * g as i32 + 16 * b as i32 + 128) >> 8) + 16;
    let cb = (-26 * r as i32 - 87 * g as i32 + 113 * b as i32 + 128) >> 8;
    let cr = (113 * r as i32 - 102 * g as i32 - 11 * b as i32 + 128) >> 8;
    (clamp_u8(y), clamp_u8(128 + cb), clamp_u8(128 + cr))
}

/// Convert a packed BGRA8 image to NV12 (two planes: Y and interleaved UV).
///
/// * `src` has `src_stride` bytes per row and `height` rows.
/// * `y_out` has `y_stride` bytes per row and `height` rows.
/// * `uv_out` has `uv_stride` bytes per row and `height / 2` rows
///   (`height` must be even; odd rows are treated as if padded).
///
/// Chroma is the average of each 2x2 block. Works in place of any per-frame
/// allocation: the caller provides the output slices.
#[allow(clippy::too_many_arguments)]
pub fn bgra_to_nv12(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    y_out: &mut [u8],
    y_stride: usize,
    uv_out: &mut [u8],
    uv_stride: usize,
) {
    // Cap dimensions to avoid denial-of-service via huge inputs (peer-driven).
    if width > MAX_DIM || height > MAX_DIM {
        return;
    }
    let height = height & !1;
    let width = width & !1;
    if width == 0 || height == 0 {
        return;
    }
    // Guard against undersized caller-provided buffers: never panic on bad input.
    // Strides must be wide enough for the (even) image dimensions; otherwise
    // the unchecked indexing below could read past a row or out of bounds.
    if src_stride < width.saturating_mul(4) {
        return;
    }
    if y_stride < width {
        return;
    }
    if uv_stride < width {
        return;
    }
    if src.len() < src_stride.saturating_mul(height) {
        return;
    }
    if y_out.len() < y_stride.saturating_mul(height) {
        return;
    }
    if uv_out.len() < uv_stride.saturating_mul(height / 2) {
        return;
    }
    // SAFETY: buffer sizes were validated above, so all indices below are in
    // bounds for the full image.
    for row in 0..height {
        let sbase = row * src_stride;
        let ybase = row * y_stride;
        for x in 0..width {
            let off = sbase + x * 4;
            let (y, _, _) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off + 2)
                },
            );
            unsafe {
                /* SAFETY: buffer sizes and strides validated above */
                *y_out.get_unchecked_mut(ybase + x) = y
            };
        }
    }
    for row in (0..height).step_by(2) {
        let r0 = row * src_stride;
        let r1 = (row + 1) * src_stride;
        let uvbase = (row / 2) * uv_stride;
        for cx in 0..width / 2 {
            let o0 = r0 + cx * 8;
            let o1 = r0 + cx * 8 + 4;
            let o2 = r1 + cx * 8;
            let o3 = r1 + cx * 8 + 4;
            let mut sum_cb = 0i32;
            let mut sum_cr = 0i32;
            // Sample 0.
            let (_, cb, cr) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o0)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o0 + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o0 + 2)
                },
            );
            sum_cb += cb as i32;
            sum_cr += cr as i32;
            // Sample 1.
            let (_, cb, cr) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o1 + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o1 + 2)
                },
            );
            sum_cb += cb as i32;
            sum_cr += cr as i32;
            // Sample 2.
            let (_, cb, cr) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o2)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o2 + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o2 + 2)
                },
            );
            sum_cb += cb as i32;
            sum_cr += cr as i32;
            // Sample 3.
            let (_, cb, cr) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o3)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o3 + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(o3 + 2)
                },
            );
            sum_cb += cb as i32;
            sum_cr += cr as i32;
            unsafe {
                /* SAFETY: buffer sizes and strides validated above */
                *uv_out.get_unchecked_mut(uvbase + cx * 2) = ((sum_cb + 2) / 4) as u8
            };
            unsafe {
                /* SAFETY: buffer sizes and strides validated above */
                *uv_out.get_unchecked_mut(uvbase + cx * 2 + 1) = ((sum_cr + 2) / 4) as u8
            };
        }
    }
}

/// Convert a packed BGRA8 image to P010 (10-bit semi-planar YUV 4:2:0).
///
/// * `src` has `src_stride` bytes per row and `height` rows.
/// * `y_out` has `y_stride` bytes per row and `height` rows (16-bit LE words).
/// * `uv_out` has `uv_stride` bytes per row and `height / 2` rows.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::convert::bgra_to_p010;
/// let w = 4; let h = 4;
/// let src = vec![0u8; w * h * 4];
/// let mut y = vec![0u8; w * h * 2];
/// let mut uv = vec![0u8; w * (h / 2) * 2];
/// bgra_to_p010(&src, w * 4, w, h, &mut y, w * 2, &mut uv, w * 2);
/// ```
#[allow(clippy::too_many_arguments)]
pub fn bgra_to_p010(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    y_out: &mut [u8],
    y_stride: usize,
    uv_out: &mut [u8],
    uv_stride: usize,
) {
    // Cap dimensions to avoid denial-of-service via huge inputs (peer-driven).
    if width > MAX_DIM || height > MAX_DIM {
        return;
    }
    let height = height & !1;
    let width = width & !1;
    if width == 0 || height == 0 {
        return;
    }
    if src_stride < width.saturating_mul(4) {
        return;
    }
    if y_stride < width.saturating_mul(2) {
        return;
    }
    if uv_stride < width.saturating_mul(2) {
        return;
    }
    if src.len() < src_stride.saturating_mul(height) {
        return;
    }
    if y_out.len() < y_stride.saturating_mul(height) {
        return;
    }
    if uv_out.len() < uv_stride.saturating_mul(height / 2) {
        return;
    }
    // Y plane.
    for row in 0..height {
        let sbase = row * src_stride;
        let ybase = row * y_stride;
        for x in 0..width {
            let off = sbase + x * 4;
            let (y, _, _) = bgra_to_yuv(
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off + 1)
                },
                unsafe {
                    /* SAFETY: buffer sizes and strides validated above */
                    *src.get_unchecked(off + 2)
                },
            );
            let v = (y as u16) << 2;
            let idx = ybase + x * 2;
            unsafe {
                /* SAFETY: buffer sizes and strides validated above */
                *y_out.get_unchecked_mut(idx) = (v & 0xFF) as u8;
                *y_out.get_unchecked_mut(idx + 1) = (v >> 8) as u8;
            }
        }
    }
    // UV plane.
    for row in (0..height).step_by(2) {
        let r0 = row * src_stride;
        let r1 = (row + 1) * src_stride;
        let uvbase = (row / 2) * uv_stride;
        for cx in 0..width / 2 {
            let o0 = r0 + cx * 8;
            let o1 = r0 + cx * 8 + 4;
            let o2 = r1 + cx * 8;
            let o3 = r1 + cx * 8 + 4;
            let mut sum_cb = 0i32;
            let mut sum_cr = 0i32;
            for &o in &[o0, o1, o2, o3] {
                let (_, cb, cr) = bgra_to_yuv(
                    unsafe {
                        /* SAFETY: buffer sizes and strides validated above */
                        *src.get_unchecked(o)
                    },
                    unsafe {
                        /* SAFETY: buffer sizes and strides validated above */
                        *src.get_unchecked(o + 1)
                    },
                    unsafe {
                        /* SAFETY: buffer sizes and strides validated above */
                        *src.get_unchecked(o + 2)
                    },
                );
                sum_cb += cb as i32;
                sum_cr += cr as i32;
            }
            let cb = (((sum_cb + 2) / 4) as u16) << 2;
            let cr = (((sum_cr + 2) / 4) as u16) << 2;
            let idx = uvbase + cx * 4;
            unsafe {
                /* SAFETY: buffer sizes and strides validated above */
                *uv_out.get_unchecked_mut(idx) = (cb & 0xFF) as u8;
                *uv_out.get_unchecked_mut(idx + 1) = (cb >> 8) as u8;
                *uv_out.get_unchecked_mut(idx + 2) = (cr & 0xFF) as u8;
                *uv_out.get_unchecked_mut(idx + 3) = (cr >> 8) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray_pixels(w: usize, h: usize, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            v.extend_from_slice(&[b, g, r, 255]);
        }
        v
    }

    #[test]
    fn black_and_white_limited_range() {
        let w = 4;
        let h = 4;
        let black = gray_pixels(w, h, 0, 0, 0);
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; w * (h / 2)];
        bgra_to_nv12(&black, w * 4, w, h, &mut y, w, &mut uv, w);
        assert!(y.iter().all(|&v| v == 16));
        assert!(uv.iter().all(|&v| v == 128));

        let white = gray_pixels(w, h, 255, 255, 255);
        bgra_to_nv12(&white, w * 4, w, h, &mut y, w, &mut uv, w);
        assert!(y.iter().all(|&v| v == 235));
        assert!(uv.iter().all(|&v| v == 128));
    }

    #[test]
    fn pure_red_primaries() {
        let (yy, cb, cr) = bgra_to_yuv(0, 0, 255);
        assert!((62..=64).contains(&yy), "Y={yy}");
        assert!((101..=103).contains(&cb), "Cb={cb}");
        assert!((239..=241).contains(&cr), "Cr={cr}");
    }

    #[test]
    fn chroma_is_averaged_over_2x2() {
        let w = 2;
        let h = 2;
        // Top row red, bottom row blue.
        let src = [
            0, 0, 255, 255, 0, 0, 255, 255, // B G R A
            255, 0, 0, 255, 255, 0, 0, 255,
        ];
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; w * (h / 2)];
        bgra_to_nv12(&src, w * 4, w, h, &mut y, w, &mut uv, w);
        let (_, cb_r, cr_r) = bgra_to_yuv(0, 0, 255);
        let (_, cb_b, cr_b) = bgra_to_yuv(255, 0, 0);
        let avg_cb = ((cb_r as i32 + cb_b as i32) / 2) as u8;
        let avg_cr = ((cr_r as i32 + cr_b as i32) / 2) as u8;
        assert!((uv[0] as i32 - avg_cb as i32).abs() <= 1);
        assert!((uv[1] as i32 - avg_cr as i32).abs() <= 1);
    }

    #[test]
    fn honors_row_strides() {
        let w = 2;
        let h = 2;
        let src_stride = 12; // 2 pixels + 1 padding pixel
        let mut src = vec![0u8; src_stride * h];
        for row in 0..h {
            for x in 0..w * 4 {
                src[row * src_stride + x] = 255;
            }
        }
        let mut y = vec![0u8; 4 * h];
        let mut uv = vec![0u8; 4];
        bgra_to_nv12(&src, src_stride, w, h, &mut y, 4, &mut uv, 4);
        for row in 0..h {
            assert_eq!(y[row * 4], 235);
            assert_eq!(y[row * 4 + 1], 235);
        }
    }

    #[test]
    fn bgra_to_yuv_edge_values() {
        // Pure black and pure white.
        assert_eq!(bgra_to_yuv(0, 0, 0), (16, 128, 128));
        assert_eq!(bgra_to_yuv(255, 255, 255), (235, 128, 128));
        // Must not panic on any u8 input.
        for b in [0u8, 1, 127, 128, 254, 255] {
            for g in [0u8, 1, 127, 128, 254, 255] {
                for r in [0u8, 1, 127, 128, 254, 255] {
                    let (y, cb, cr) = bgra_to_yuv(b, g, r);
                    let _ = (y, cb, cr);
                }
            }
        }
    }

    #[test]
    fn bgra_to_nv12_zero_and_odd_dimensions() {
        let mut y = vec![0u8; 16];
        let mut uv = vec![0u8; 16];
        // Zero width/height does nothing, no panic.
        bgra_to_nv12(&[], 0, 0, 0, &mut y, 4, &mut uv, 4);
        bgra_to_nv12(&[], 0, 4, 0, &mut y, 4, &mut uv, 4);
        bgra_to_nv12(&[], 0, 0, 4, &mut y, 4, &mut uv, 4);
        // Odd dimensions are rounded down; 1x1 becomes 0x0 -> no work.
        let src = vec![10u8; 4];
        bgra_to_nv12(&src, 4, 1, 1, &mut y, 4, &mut uv, 4);
    }

    #[test]
    fn bgra_to_nv12_rejects_bad_strides() {
        // A stride smaller than the image width must not read out of bounds.
        let src = vec![0u8; 16 * 4];
        let mut y = vec![0u8; 16];
        let mut uv = vec![0u8; 8];
        // src_stride too small.
        bgra_to_nv12(&src, 4, 4, 4, &mut y, 4, &mut uv, 4);
        assert!(y.iter().all(|&v| v == 0));
        // y_stride too small.
        bgra_to_nv12(&src, 16, 4, 4, &mut y, 2, &mut uv, 4);
        // uv_stride too small.
        bgra_to_nv12(&src, 16, 4, 4, &mut y, 4, &mut uv, 2);
    }

    #[test]
    fn bgra_to_p010_undersized_buffers_no_panic() {
        let src = vec![0u8; 4 * 4 * 4];
        let mut y = vec![0u8; 1];
        let mut uv = vec![0u8; 1];
        bgra_to_p010(&src, 16, 4, 4, &mut y, 8, &mut uv, 8);
        let mut y2 = vec![0u8; 16 * 4 * 2];
        let mut uv2 = vec![0u8; 8 * 4 * 2];
        bgra_to_p010(&[0u8; 4], 16, 4, 4, &mut y2, 8, &mut uv2, 8);
    }

    #[test]
    fn bgra_to_nv12_huge_dimensions_no_panic() {
        // Oversized dimensions must be rejected, not allocate/loop forever.
        let src = vec![0u8; 16];
        let mut y = vec![0u8; 16];
        let mut uv = vec![0u8; 8];
        bgra_to_nv12(&src, 16, 100_000, 100_000, &mut y, 4, &mut uv, 4);
        bgra_to_p010(&src, 16, 100_000, 100_000, &mut y, 8, &mut uv, 8);
    }

    #[test]
    fn bgra_to_nv12_undersized_buffers_no_panic() {
        // Buffers too small: must return without panic.
        let src = vec![0u8; 4 * 4 * 4];
        let mut y = vec![0u8; 1]; // too small
        let mut uv = vec![0u8; 1];
        bgra_to_nv12(&src, 16, 4, 4, &mut y, 4, &mut uv, 4);
        // src too small.
        let mut y2 = vec![0u8; 16];
        let mut uv2 = vec![0u8; 8];
        bgra_to_nv12(&[0u8; 4], 16, 4, 4, &mut y2, 4, &mut uv2, 4);
    }
}
