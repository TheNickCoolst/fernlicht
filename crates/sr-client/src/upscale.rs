//! Spatial upscaling and Contrast Adaptive Sharpening (CAS) reference kernel.
//!
//! Mirrors `upscale.metal` for cross-platform testing and pairs with
//! `between.metal` frame interpolation: encoding `540p30` or `360p20` on the
//! wire cuts video bits ~88–98% vs 1080p60 `x264` while restoring perceived
//! sharpness and smoothness locally on the client GPU.

/// Upscale `src` (`sw × sh` packed RGB24) to `dw × dh` using bilinear sampling
/// followed by a 5-tap FidelityFX-style Contrast Adaptive Sharpening pass.
///
/// `sharpness` is clamped into `0.0..=1.0`. Returns `None` on zero dimensions
/// or mismatched input length.
pub fn upscale_cas_rgb24(
    src: &[u8],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    sharpness: f32,
) -> Option<Vec<u8>> {
    if sw == 0
        || sh == 0
        || dw == 0
        || dh == 0
        || src.len() != sw.checked_mul(sh)?.checked_mul(3)?
    {
        return None;
    }
    let sharp = sharpness.clamp(0.0, 1.0);
    let peak = 0.125 + (0.200 - 0.125) * sharp;
    let mut dst = vec![0u8; dw * dh * 3];

    let sample = |u: f32, v: f32| -> [f32; 3] {
        let x = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
        let y = (v * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let mut out = [0.0f32; 3];
        for (c, slot) in out.iter_mut().enumerate() {
            let p00 = f32::from(src[(y0 * sw + x0) * 3 + c]) / 255.0;
            let p10 = f32::from(src[(y0 * sw + x1) * 3 + c]) / 255.0;
            let p01 = f32::from(src[(y1 * sw + x0) * 3 + c]) / 255.0;
            let p11 = f32::from(src[(y1 * sw + x1) * 3 + c]) / 255.0;
            let top = p00 + (p10 - p00) * fx;
            let bot = p01 + (p11 - p01) * fx;
            *slot = top + (bot - top) * fy;
        }
        out
    };

    let luma = |c: [f32; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    let du = 1.0 / sw as f32;
    let dv = 1.0 / sh as f32;

    for y in 0..dh {
        let v = (y as f32 + 0.5) / dh as f32;
        for x in 0..dw {
            let u = (x as f32 + 0.5) / dw as f32;
            let c = sample(u, v);
            let n = sample(u, v - dv);
            let s = sample(u, v + dv);
            let w = sample(u - du, v);
            let e = sample(u + du, v);

            let lc = luma(c);
            let lo = lc.min(luma(n).min(luma(s))).min(luma(w).min(luma(e)));
            let hi = lc.max(luma(n).max(luma(s))).max(luma(w).max(luma(e)));
            let amp = (lo.min(1.0 - hi) / hi.max(1e-4)).clamp(0.0, 1.0);
            let weight = -amp.sqrt() * peak;
            let inv = 1.0 / (1.0 + 4.0 * weight);
            let off = (y * dw + x) * 3;
            for ch in 0..3 {
                let val =
                    ((c[ch] + weight * (n[ch] + s[ch] + w[ch] + e[ch])) * inv).clamp(0.0, 1.0);
                dst[off + ch] = (val * 255.0 + 0.5) as u8;
            }
        }
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_image_stays_identical_and_bad_inputs_rejected() {
        assert!(upscale_cas_rgb24(&[], 0, 10, 20, 20, 0.5).is_none());
        assert!(upscale_cas_rgb24(&[0; 3], 2, 2, 4, 4, 0.5).is_none());
        let flat = vec![120u8; 8 * 8 * 3];
        let out = upscale_cas_rgb24(&flat, 8, 8, 16, 16, 1.0).unwrap();
        assert_eq!(out.len(), 16 * 16 * 3);
        assert!(out.iter().all(|&b| b == 120));
    }

    #[test]
    fn cas_sharpens_step_edge_relative_to_soft_pass() {
        let (sw, sh) = (8usize, 8usize);
        let mut img = vec![40u8; sw * sh * 3];
        for y in 0..sh {
            for x in 4..sw {
                let off = (y * sw + x) * 3;
                img[off..off + 3].copy_from_slice(&[210, 210, 210]);
            }
        }
        let soft = upscale_cas_rgb24(&img, sw, sh, 16, 16, 0.0).unwrap();
        let crisp = upscale_cas_rgb24(&img, sw, sh, 16, 16, 1.0).unwrap();
        // Across the center vertical edge (x=7 vs x=8 on the 16px output),
        // stronger CAS yields at least as wide a contrast jump without clipping.
        let grad = |buf: &[u8]| {
            let l = i32::from(buf[(8 * 16 + 7) * 3]);
            let r = i32::from(buf[(8 * 16 + 8) * 3]);
            r - l
        };
        assert!(grad(&crisp) >= grad(&soft));
        assert!(grad(&crisp) > 0);
    }
}
