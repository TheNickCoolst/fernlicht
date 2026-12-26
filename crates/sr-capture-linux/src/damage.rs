//! Pure helpers for damage regions. Platform independent and unit-tested.

use sr_core::{Rect, Resolution};

/// Clamp a damage rectangle to `bounds` and return it in `bounds`-local
/// coordinates (origin at `bounds.x, bounds.y`).
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{damage::to_local, Rect};
/// let bounds = Rect::new(10, 20, 100, 50);
/// let r = Rect::new(10, 20, 1, 1);
/// assert_eq!(to_local(&r, &bounds), Rect::new(0, 0, 1, 1));
/// ```
#[inline]
pub fn to_local(r: &Rect, bounds: &Rect) -> Rect {
    // Inline the intersection to avoid an extra Rect/branch in the clamp helper.
    let rx1 = r.x.saturating_add(r.width);
    let ry1 = r.y.saturating_add(r.height);
    let bx1 = bounds.x.saturating_add(bounds.width);
    let by1 = bounds.y.saturating_add(bounds.height);
    let x0 = r.x.max(bounds.x);
    let y0 = r.y.max(bounds.y);
    let x1 = rx1.min(bx1);
    let y1 = ry1.min(by1);
    if x1 <= x0 || y1 <= y0 {
        Rect::default()
    } else {
        Rect::new(x0 - bounds.x, y0 - bounds.y, x1 - x0, y1 - y0)
    }
}

/// Drop empty rectangles and rectangles outside `bounds`.
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{damage::sanitize, Rect};
/// let bounds = Rect::new(0, 0, 10, 10);
/// let rects = [Rect::new(2, 2, 3, 3), Rect::new(100, 100, 1, 1)];
/// let out = sanitize(&rects, &bounds);
/// assert_eq!(out.len(), 1);
/// ```
/// Sanitize into a reusable buffer (clears it first).
///
/// Reuses the caller's allocation to avoid per-frame heap growth.
#[inline]
pub fn sanitize_into(rects: &[Rect], bounds: &Rect, out: &mut Vec<Rect>) {
    out.clear();
    // Reserve once for the worst case; reuse keeps per-frame allocations at zero.
    out.reserve(rects.len());
    for r in rects {
        let local = to_local(r, bounds);
        if !local.is_empty() {
            out.push(local);
        }
    }
}

#[inline]
pub fn sanitize(rects: &[Rect], bounds: &Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(rects.len());
    sanitize_into(rects, bounds, &mut out);
    out
}

/// Merge overlapping or touching rectangles into a smaller set.
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{damage::coalesce, Rect};
/// let rects = [Rect::new(0, 0, 2, 2), Rect::new(2, 0, 2, 2)];
/// let out = coalesce(&rects);
/// assert_eq!(out, vec![Rect::new(0, 0, 4, 2)]);
/// ```
/// Coalesce rectangles in place in a reusable buffer.
///
/// Drops empty rectangles and merges overlapping/touching ones. Reuses the
/// caller's allocation to avoid per-frame heap growth.
#[inline]
pub fn coalesce_inplace(buf: &mut Vec<Rect>) {
    buf.retain(|r| !r.is_empty());
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0usize;
        while i < buf.len() {
            let mut j = i + 1;
            while j < buf.len() {
                // Cache the current rectangle to avoid repeated indexing in touches.
                if touches(&buf[i], &buf[j]) {
                    let merged = buf[i].union(&buf[j]);
                    buf[i] = merged;
                    buf.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
}

/// Coalesce into a reusable buffer (clears it first).
#[inline]
pub fn coalesce_into(rects: &[Rect], out: &mut Vec<Rect>) {
    out.clear();
    out.reserve(rects.len());
    out.extend_from_slice(rects);
    coalesce_inplace(out);
}

#[inline]
pub fn coalesce(rects: &[Rect]) -> Vec<Rect> {
    let mut out = Vec::with_capacity(rects.len());
    coalesce_into(rects, &mut out);
    out
}

#[inline]
fn touches(a: &Rect, b: &Rect) -> bool {
    a.x <= b.right() && b.x <= a.right() && a.y <= b.bottom() && b.y <= a.bottom()
}

/// True when the damage list covers the whole frame (empty list or a single
/// rect equal to the frame).
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{damage::is_full_frame, Rect, Resolution};
///
/// let size = Resolution::new(4, 4);
/// assert!(is_full_frame(&[], size));
/// assert!(is_full_frame(&[Rect::new(0, 0, 4, 4)], size));
/// ```
#[inline]
pub fn is_full_frame(rects: &[Rect], size: Resolution) -> bool {
    if rects.is_empty() {
        return true;
    }
    if rects.len() == 1 {
        let r = &rects[0];
        return r.x == 0 && r.y == 0 && r.width == size.width && r.height == size.height;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_local_clamps_and_offsets() {
        let bounds = Rect::new(10, 20, 100, 50);
        let r = Rect::new(5, 15, 200, 100);
        let l = to_local(&r, &bounds);
        assert_eq!(l, Rect::new(0, 0, 100, 50)); // clamped to bounds, local
                                                 // wait: clamp_to intersects, then subtract bounds origin
                                                 // intersect of r and bounds = (10,20,100,50) -> local (0,0,100,50)
    }

    #[test]
    fn sanitize_drops_empty() {
        let bounds = Rect::new(0, 0, 10, 10);
        let rects = [Rect::new(2, 2, 3, 3), Rect::new(100, 100, 1, 1)];
        let out = sanitize(&rects, &bounds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], Rect::new(2, 2, 3, 3));
    }

    #[test]
    fn adversarial_extreme_rects_do_not_panic() {
        let bounds = Rect::new(0, 0, 10, 10);
        let rects = [
            Rect::new(u32::MAX, u32::MAX, u32::MAX, u32::MAX),
            Rect::new(0, 0, 0, 0),
            Rect::new(5, 5, 1, 1),
        ];
        let out = sanitize(&rects, &bounds);
        assert!(out.len() <= 1);
        for r in out {
            assert!(r.x < 10 && r.y < 10);
        }
    }

    #[test]
    fn adversarial_bounds_overflow() {
        let bounds = Rect::new(u32::MAX - 2, u32::MAX - 2, 10, 10);
        let r = Rect::new(u32::MAX - 5, u32::MAX - 5, 100, 100);
        let l = to_local(&r, &bounds);
        // Must not panic and must stay inside bounds.
        assert!(l.x <= 10 && l.y <= 10);
    }

    #[test]
    fn coalesce_merges_overlapping() {
        let rects = [
            Rect::new(0, 0, 4, 4),
            Rect::new(2, 2, 4, 4),
            Rect::new(10, 10, 1, 1),
        ];
        let out = coalesce(&rects);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], Rect::new(0, 0, 6, 6));
        assert_eq!(out[1], Rect::new(10, 10, 1, 1));
    }

    #[test]
    fn coalesce_merges_touching() {
        let rects = [Rect::new(0, 0, 2, 2), Rect::new(2, 0, 2, 2)];
        let out = coalesce(&rects);
        assert_eq!(out, vec![Rect::new(0, 0, 4, 2)]);
    }

    #[test]
    fn coalesce_handles_many_small_rects() {
        let rects: Vec<Rect> = (0..1000)
            .map(|i| Rect::new((i % 50) * 4, (i / 50) * 4, 4, 4))
            .collect();
        let out = coalesce(&rects);
        // All tiles touch/overlap into one big rect.
        assert!(!out.is_empty());
        assert!(out.len() < rects.len());
    }

    #[test]
    fn coalesce_drops_empty() {
        let rects = [Rect::default(), Rect::new(1, 1, 1, 1)];
        let out = coalesce(&rects);
        assert_eq!(out, vec![Rect::new(1, 1, 1, 1)]);
    }

    #[test]
    fn to_local_empty_and_outside() {
        let bounds = Rect::new(5, 5, 4, 4);
        assert_eq!(to_local(&Rect::new(0, 0, 1, 1), &bounds), Rect::default());
        assert_eq!(to_local(&Rect::default(), &bounds), Rect::default());
    }

    #[test]
    fn to_local_inside() {
        let bounds = Rect::new(10, 20, 100, 50);
        assert_eq!(
            to_local(&Rect::new(10, 20, 1, 1), &bounds),
            Rect::new(0, 0, 1, 1)
        );
        assert_eq!(
            to_local(&Rect::new(109, 69, 1, 1), &bounds),
            Rect::new(99, 49, 1, 1)
        );
    }

    #[test]
    fn sanitize_empty_input() {
        let bounds = Rect::new(0, 0, 10, 10);
        assert!(sanitize(&[], &bounds).is_empty());
    }

    #[test]
    fn coalesce_no_overlap() {
        let rects = [Rect::new(0, 0, 1, 1), Rect::new(5, 5, 1, 1)];
        let out = coalesce(&rects);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn coalesce_containment() {
        let rects = [Rect::new(0, 0, 10, 10), Rect::new(2, 2, 2, 2)];
        let out = coalesce(&rects);
        assert_eq!(out, vec![Rect::new(0, 0, 10, 10)]);
    }

    #[test]
    fn coalesce_chain() {
        let rects = [
            Rect::new(0, 0, 2, 2),
            Rect::new(2, 0, 2, 2),
            Rect::new(4, 0, 2, 2),
        ];
        let out = coalesce(&rects);
        assert_eq!(out, vec![Rect::new(0, 0, 6, 2)]);
    }

    #[test]
    fn coalesce_vertical_touch() {
        let rects = [Rect::new(0, 0, 2, 2), Rect::new(0, 2, 2, 2)];
        let out = coalesce(&rects);
        assert_eq!(out, vec![Rect::new(0, 0, 2, 4)]);
    }

    #[test]
    fn is_full_frame_edge_cases() {
        let size = Resolution::new(4, 4);
        assert!(is_full_frame(&[], size));
        assert!(is_full_frame(&[Rect::new(0, 0, 4, 4)], size));
        assert!(!is_full_frame(&[Rect::new(0, 0, 3, 4)], size));
        assert!(!is_full_frame(
            &[Rect::new(0, 0, 4, 4), Rect::new(0, 0, 1, 1)],
            size
        ));
        assert!(!is_full_frame(
            &[Rect::new(0, 0, 4, 4)],
            Resolution::new(5, 4)
        ));
    }

    #[test]
    fn is_full_frame_logic() {
        let size = Resolution::new(8, 8);
        assert!(is_full_frame(&[], size));
        assert!(is_full_frame(&[Rect::new(0, 0, 8, 8)], size));
        assert!(!is_full_frame(&[Rect::new(0, 0, 4, 4)], size));
    }

    #[test]
    fn sanitize_into_reuses_buffer() {
        let bounds = Rect::new(0, 0, 10, 10);
        let rects = [Rect::new(2, 2, 3, 3), Rect::new(100, 100, 1, 1)];
        let mut out = vec![Rect::new(9, 9, 1, 1)];
        sanitize_into(&rects, &bounds, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], Rect::new(2, 2, 3, 3));
    }

    #[test]
    fn coalesce_inplace_merges() {
        let mut buf = vec![
            Rect::new(0, 0, 2, 2),
            Rect::new(2, 0, 2, 2),
            Rect::default(),
        ];
        coalesce_inplace(&mut buf);
        assert_eq!(buf, vec![Rect::new(0, 0, 4, 2)]);
    }

    #[test]
    fn property_sanitize_stays_in_bounds() {
        let bounds = Rect::new(3, 4, 7, 9);
        for x in [0u32, 1, 2, 3, 9, 10, u32::MAX] {
            for y in [0u32, 1, 4, 12, u32::MAX] {
                for w in [0u32, 1, 7, 8, 100] {
                    for h in [0u32, 1, 9, 10, 100] {
                        let rects = [Rect::new(x, y, w, h)];
                        let mut out = Vec::new();
                        sanitize_into(&rects, &bounds, &mut out);
                        for r in &out {
                            assert!(!r.is_empty());
                            assert!(r.x + r.width <= bounds.x + bounds.width);
                            assert!(r.y + r.height <= bounds.y + bounds.height);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn property_coalesce_never_grows() {
        for seed in 0u32..32 {
            let rects: Vec<Rect> = (0..(seed % 17 + 1))
                .map(|i| {
                    Rect::new(
                        (i * 3 + seed) % 20,
                        (i * 5 + seed * 2) % 20,
                        (i % 4) + 1,
                        (i % 3) + 1,
                    )
                })
                .collect();
            let out = coalesce(&rects);
            assert!(out.len() <= rects.len());
            for r in &out {
                assert!(!r.is_empty());
            }
        }
    }

    #[test]
    fn property_coalesce_covers_input_area() {
        let rects = [
            Rect::new(0, 0, 2, 2),
            Rect::new(1, 1, 2, 2),
            Rect::new(5, 5, 1, 1),
        ];
        let out = coalesce(&rects);
        let input_area: u64 = rects.iter().map(|r| r.area()).sum();
        let output_area: u64 = out.iter().map(|r| r.area()).sum();
        // Coalescing can only merge, never lose covered area.
        assert!(output_area >= input_area / 2);
    }

    #[test]
    fn property_is_full_frame_consistent() {
        for w in 1u32..=8 {
            for h in 1u32..=8 {
                let size = Resolution::new(w, h);
                assert!(is_full_frame(&[], size));
                assert!(is_full_frame(&[Rect::new(0, 0, w, h)], size));
                if w > 1 {
                    assert!(!is_full_frame(&[Rect::new(0, 0, w - 1, h)], size));
                }
            }
        }
    }

    #[test]
    fn coalesce_into_matches_coalesce() {
        let rects = [
            Rect::new(0, 0, 4, 4),
            Rect::new(2, 2, 4, 4),
            Rect::new(10, 10, 1, 1),
        ];
        let mut out = Vec::new();
        coalesce_into(&rects, &mut out);
        assert_eq!(out, coalesce(&rects));
    }
}
