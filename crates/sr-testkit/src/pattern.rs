//! Deterministic test pattern generator with damage rectangles.
//!
//! `TestPattern` draws into a caller-provided BGRA8 buffer so the caller can
//! reuse one buffer across frames. The same inputs always produce the same
//! pixels, which makes encoder/decoder and latency tests reproducible.

use smallvec::SmallVec;
use sr_core::{Error, Rect, Resolution, Result};

use crate::watermark;

/// How the pattern animates between frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    /// Static picture: identical pixels every frame, empty damage.
    None,
    /// A bouncing box that moves by `step` pixels per frame. Damage is the old
    /// and new box rectangle.
    Box {
        /// Pixels moved per frame in each axis.
        step: u32,
    },
    /// Colour bars scrolling by `speed` pixels per frame. Damage is the full
    /// frame.
    Bars {
        /// Pixels scrolled per frame.
        speed: u32,
    },
}

/// Deterministic pattern state. Create one per capturer / test.
#[derive(Debug, Clone)]
pub struct TestPattern {
    width: u32,
    height: u32,
    motion: Motion,
    watermark: bool,
    box_size: u32,
    box_x: i32,
    box_y: i32,
    box_dx: i32,
    box_dy: i32,
    bars_offset: u32,
    frame: u32,
    initialized: bool,
}

impl TestPattern {
    /// Create a pattern for `width` x `height` BGRA8 output.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_testkit::pattern::{Motion, TestPattern};
    /// let mut p = TestPattern::new(8, 8, Motion::None);
    /// let mut buf = vec![0u8; 8 * 8 * 4];
    /// let damage = p.draw_frame(&mut buf, 8 * 4, 0, 0).unwrap();
    /// assert!(damage.is_empty());
    /// ```
    pub fn new(width: u32, height: u32, motion: Motion) -> Self {
        let min_dim = width.min(height).max(1);
        let box_size = (min_dim / 4)
            .clamp(4, 128)
            .min(width.max(1))
            .min(height.max(1));
        let step = match motion {
            Motion::Box { step } => step as i32,
            _ => 0,
        };
        TestPattern {
            width,
            height,
            motion,
            watermark: false,
            box_size,
            box_x: 0,
            box_y: 0,
            box_dx: step.max(1),
            box_dy: step.max(1),
            bars_offset: 0,
            frame: 0,
            initialized: false,
        }
    }

    /// Enable or disable the frame-id watermark stamp.
    pub fn with_watermark(mut self, on: bool) -> Self {
        self.watermark = on;
        self
    }

    /// Override the box size for [`Motion::Box`] (clamped to the frame).
    pub fn with_box_size(mut self, size: u32) -> Self {
        self.box_size = size.max(1).min(self.width.max(1)).min(self.height.max(1));
        self
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Size in pixels.
    pub fn resolution(&self) -> Resolution {
        Resolution::new(self.width, self.height)
    }

    /// Current motion mode.
    pub fn motion(&self) -> Motion {
        self.motion
    }

    /// True when the watermark is stamped on every frame.
    pub fn watermark_enabled(&self) -> bool {
        self.watermark
    }

    /// Change the motion mode; resets all animation state.
    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
        let step = match motion {
            Motion::Box { step } => step as i32,
            _ => 0,
        };
        self.box_x = 0;
        self.box_y = 0;
        self.box_dx = step.max(1);
        self.box_dy = step.max(1);
        self.bars_offset = 0;
        self.frame = 0;
        self.initialized = false;
    }

    /// Reset animation state to the first frame.
    pub fn reset(&mut self) {
        let m = self.motion;
        self.set_motion(m);
    }

    /// Number of frames drawn so far.
    pub fn frame_count(&self) -> u32 {
        self.frame
    }

    /// Draw the next frame into `buf` (BGRA8, `stride` bytes per row) and
    /// return the damage rectangles for this frame.
    ///
    /// The first frame always has empty damage (empty means "whole frame /
    /// unknown", per `sr-core`). Later frames report the motion damage:
    /// [`Motion::None`] → empty, [`Motion::Box`] → old and new box,
    /// [`Motion::Bars`] → full frame.
    pub fn draw_frame(
        &mut self,
        buf: &mut [u8],
        stride: usize,
        frame_id: u32,
        tag32: u32,
    ) -> Result<SmallVec<[Rect; 4]>> {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return Err(Error::invalid_argument("pattern size must be non-zero"));
        }
        if stride < w * 4 {
            return Err(Error::invalid_argument(format!(
                "stride {stride} is smaller than row width {}",
                w * 4
            )));
        }
        if buf.len() < stride * h {
            return Err(Error::invalid_argument("pattern buffer is too small"));
        }

        let first = !self.initialized;
        let mut damage: SmallVec<[Rect; 4]> = SmallVec::new();

        match self.motion {
            Motion::None => {
                draw_background(buf, stride, w, h);
            }
            Motion::Box { .. } => {
                let old = self.box_rect();
                if !first {
                    self.advance_box();
                }
                let new = self.box_rect();
                draw_background(buf, stride, w, h);
                draw_box(buf, stride, w, h, &new);
                if !first {
                    if old != new {
                        damage.push(old);
                    }
                    damage.push(new);
                }
            }
            Motion::Bars { speed } => {
                if !first {
                    self.bars_offset = self.bars_offset.wrapping_add(speed);
                }
                draw_bars(buf, stride, w, h, self.bars_offset);
                if !first {
                    damage.push(Rect::new(0, 0, self.width, self.height));
                }
            }
        }

        if self.watermark {
            watermark::draw(buf, stride, watermark::pack(frame_id, tag32))?;
        }

        self.initialized = true;
        self.frame = self.frame.wrapping_add(1);
        Ok(damage)
    }

    fn box_rect(&self) -> Rect {
        let size = self.box_size.min(self.width).min(self.height);
        let x = self
            .box_x
            .clamp(0, (self.width as i32 - size as i32).max(0)) as u32;
        let y = self
            .box_y
            .clamp(0, (self.height as i32 - size as i32).max(0)) as u32;
        Rect::new(x, y, size, size)
    }

    fn advance_box(&mut self) {
        let max_x = (self.width as i32 - self.box_size as i32).max(0);
        let max_y = (self.height as i32 - self.box_size as i32).max(0);
        self.box_x += self.box_dx;
        self.box_y += self.box_dy;
        if self.box_x < 0 {
            self.box_x = 0;
            self.box_dx = self.box_dx.abs();
        } else if self.box_x > max_x {
            self.box_x = max_x;
            self.box_dx = -self.box_dx.abs();
        }
        if self.box_y < 0 {
            self.box_y = 0;
            self.box_dy = self.box_dy.abs();
        } else if self.box_y > max_y {
            self.box_y = max_y;
            self.box_dy = -self.box_dy.abs();
        }
    }
}

fn draw_background(buf: &mut [u8], stride: usize, w: usize, h: usize) {
    // Inline per-column colour to avoid a per-frame heap allocation.
    for y in 0..h {
        let row = &mut buf[y * stride..y * stride + w * 4];
        let gy = (y * 200 / h) as u8;
        let g1 = 16u8.wrapping_add(gy);
        for x in 0..w {
            let p = x * 4;
            row[p] = 24u8.wrapping_add((x * 100 / w) as u8);
            row[p + 1] = g1;
            row[p + 2] = 40;
            row[p + 3] = 255;
        }
    }
}

fn draw_box(buf: &mut [u8], stride: usize, w: usize, h: usize, r: &Rect) {
    let x0 = (r.x as usize).min(w);
    let y0 = (r.y as usize).min(h);
    let x1 = ((r.x + r.width) as usize).min(w);
    let y1 = ((r.y + r.height) as usize).min(h);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = y * stride + x * 4;
            buf[p] = 30;
            buf[p + 1] = 160;
            buf[p + 2] = 250;
            buf[p + 3] = 255;
        }
    }
}

const BAR_PALETTE: [[u8; 3]; 8] = [
    [255, 255, 255],
    [0, 255, 255],
    [255, 255, 0],
    [0, 255, 0],
    [255, 0, 255],
    [0, 0, 255],
    [255, 0, 0],
    [16, 16, 16],
];

fn draw_bars(buf: &mut [u8], stride: usize, w: usize, h: usize, offset: u32) {
    let bar_width = (w / 8).max(1);
    // Build one row template so the per-pixel division happens once per column
    // instead of once per pixel-row.
    let mut template = vec![0u8; w * 4];
    for x in 0..w {
        let idx = ((x + offset as usize) / bar_width) % BAR_PALETTE.len();
        let c = BAR_PALETTE[idx];
        let p = x * 4;
        template[p] = c[2];
        template[p + 1] = c[1];
        template[p + 2] = c[0];
        template[p + 3] = 255;
    }
    for y in 0..h {
        let row = &mut buf[y * stride..y * stride + w * 4];
        row.copy_from_slice(&template);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watermark;

    fn draw_into(
        p: &mut TestPattern,
        buf: &mut [u8],
        stride: usize,
        id: u32,
    ) -> SmallVec<[Rect; 4]> {
        p.draw_frame(buf, stride, id, id * 10).unwrap()
    }

    #[test]
    fn static_pattern_empty_damage_and_identical_pixels() {
        let mut p = TestPattern::new(64, 48, Motion::None);
        let stride = 64 * 4;
        let mut a = vec![0u8; stride * 48];
        let mut b = vec![1u8; stride * 48];
        assert!(draw_into(&mut p, &mut a, stride, 0).is_empty());
        assert!(draw_into(&mut p, &mut b, stride, 1).is_empty());
        assert_eq!(a, b, "static pattern must produce identical pixels");
    }

    #[test]
    fn static_with_watermark_still_empty_damage() {
        let mut p = TestPattern::new(128, 64, Motion::None).with_watermark(true);
        let stride = 128 * 4;
        let mut a = vec![0u8; stride * 64];
        let mut b = vec![0u8; stride * 64];
        assert!(draw_into(&mut p, &mut a, stride, 5).is_empty());
        assert!(draw_into(&mut p, &mut b, stride, 6).is_empty());
        assert_eq!(watermark::read(&a, stride).unwrap(), watermark::pack(5, 50));
        assert_eq!(watermark::read(&b, stride).unwrap(), watermark::pack(6, 60));
    }

    #[test]
    fn box_damage_matches_old_and_new_region() {
        let mut p = TestPattern::new(128, 96, Motion::Box { step: 8 }).with_box_size(16);
        let stride = 128 * 4;
        let mut buf = vec![0u8; stride * 96];
        // First frame: no damage, box at (0, 0).
        assert!(draw_into(&mut p, &mut buf, stride, 0).is_empty());
        let d = draw_into(&mut p, &mut buf, stride, 1);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0], Rect::new(0, 0, 16, 16));
        assert_eq!(d[1], Rect::new(8, 8, 16, 16));
        // The moved box is visible at its new location and the old top-left
        // pixel is background again.
        let at = |x: usize, y: usize| {
            let off = y * stride + x * 4;
            [buf[off], buf[off + 1], buf[off + 2]]
        };
        assert_eq!(at(10, 10), [30, 160, 250]);
        assert_ne!(at(1, 1), [30, 160, 250]);
    }

    #[test]
    fn box_bounces_inside_frame() {
        let mut p = TestPattern::new(64, 64, Motion::Box { step: 30 }).with_box_size(16);
        let stride = 64 * 4;
        let mut buf = vec![0u8; stride * 64];
        for i in 0..40 {
            let d = draw_into(&mut p, &mut buf, stride, i);
            for r in &d {
                assert!(
                    r.x + r.width <= 64 && r.y + r.height <= 64,
                    "out of frame: {r:?}"
                );
            }
        }
    }

    #[test]
    fn bars_full_frame_damage() {
        let mut p = TestPattern::new(96, 64, Motion::Bars { speed: 4 });
        let stride = 96 * 4;
        let mut buf = vec![0u8; stride * 64];
        assert!(draw_into(&mut p, &mut buf, stride, 0).is_empty());
        let d = draw_into(&mut p, &mut buf, stride, 1);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0], Rect::new(0, 0, 96, 64));
        let first: Vec<u8> = buf[..48].to_vec();
        let d2 = draw_into(&mut p, &mut buf, stride, 2);
        assert_eq!(d2[0], Rect::new(0, 0, 96, 64));
        assert_ne!(first, buf[..48].to_vec(), "bars must scroll");
    }

    #[test]
    fn watermark_stamp_in_motion_pattern() {
        let mut p = TestPattern::new(160, 96, Motion::Box { step: 4 }).with_watermark(true);
        let stride = 160 * 4;
        let mut buf = vec![0u8; stride * 96];
        for i in 0..5u32 {
            draw_into(&mut p, &mut buf, stride, i);
            let got = watermark::read(&buf, stride).unwrap();
            assert_eq!(watermark::unpack(got), (i, i * 10));
        }
    }

    #[test]
    fn bad_buffers_rejected() {
        let mut p = TestPattern::new(64, 64, Motion::None);
        let mut small = vec![0u8; 16];
        assert!(p.draw_frame(&mut small, 64 * 4, 0, 0).is_err());
        let mut buf = vec![0u8; 64 * 4 * 64];
        assert!(p.draw_frame(&mut buf, 8, 0, 0).is_err());
    }

    #[test]
    fn zero_size_pattern_rejected() {
        let mut p = TestPattern::new(0, 64, Motion::None);
        let mut buf = vec![0u8; 64 * 4 * 64];
        assert!(p.draw_frame(&mut buf, 64 * 4, 0, 0).is_err());
        let mut p = TestPattern::new(64, 0, Motion::None);
        assert!(p.draw_frame(&mut buf, 64 * 4, 0, 0).is_err());
    }

    #[test]
    fn box_size_clamped_to_frame() {
        let p = TestPattern::new(32, 24, Motion::Box { step: 1 }).with_box_size(1000);
        assert!(p.box_size <= 24);
        let p = TestPattern::new(32, 24, Motion::Box { step: 1 }).with_box_size(0);
        assert_eq!(p.box_size, 1);
    }

    #[test]
    fn set_motion_and_reset_clear_state() {
        let mut p = TestPattern::new(64, 64, Motion::Box { step: 4 }).with_box_size(8);
        let stride = 64 * 4;
        let mut buf = vec![0u8; stride * 64];
        for _ in 0..5 {
            let _ = p.draw_frame(&mut buf, stride, 0, 0).unwrap();
        }
        assert_eq!(p.frame_count(), 5);
        p.set_motion(Motion::Bars { speed: 2 });
        assert_eq!(p.frame_count(), 0);
        assert_eq!(p.motion(), Motion::Bars { speed: 2 });
        p.reset();
        assert_eq!(p.frame_count(), 0);
    }

    #[test]
    fn frame_count_wraps() {
        let mut p = TestPattern::new(8, 8, Motion::None);
        p.frame = u32::MAX;
        let stride = 8 * 4;
        let mut buf = vec![0u8; stride * 8];
        p.draw_frame(&mut buf, stride, 0, 0).unwrap();
        assert_eq!(p.frame_count(), 0);
    }

    #[test]
    fn accessors_report_config() {
        let p = TestPattern::new(10, 20, Motion::Bars { speed: 3 }).with_watermark(true);
        assert_eq!(p.width(), 10);
        assert_eq!(p.height(), 20);
        assert_eq!(p.resolution(), Resolution::new(10, 20));
        assert!(p.watermark_enabled());
    }

    #[test]
    fn empty_input_damage_for_static() {
        let mut p = TestPattern::new(16, 16, Motion::None);
        let stride = 16 * 4;
        let mut buf = vec![0u8; stride * 16];
        assert!(p.draw_frame(&mut buf, stride, 0, 0).unwrap().is_empty());
        assert!(p.draw_frame(&mut buf, stride, 1, 1).unwrap().is_empty());
    }

    #[test]
    #[ignore]
    fn bench_pattern_draw() {
        let (w, h) = (1920u32, 1080u32);
        let stride = w as usize * 4;
        let mut buf = vec![0u8; stride * h as usize];
        let mut p = TestPattern::new(w, h, Motion::Bars { speed: 4 }).with_watermark(true);
        let iters = 100u32;
        let t = std::time::Instant::now();
        for i in 0..iters {
            let _ = p.draw_frame(&mut buf, stride, i, i * 10).unwrap();
        }
        let us = t.elapsed().as_micros();
        println!(
            "pattern bars+watermark draw: {} iters in {} us = {:.2} us/op",
            iters,
            us,
            us as f64 / iters as f64
        );

        let mut p = TestPattern::new(w, h, Motion::Box { step: 8 }).with_box_size(64);
        let t = std::time::Instant::now();
        for i in 0..iters {
            let _ = p.draw_frame(&mut buf, stride, i, i * 10).unwrap();
        }
        let us = t.elapsed().as_micros();
        println!(
            "pattern box draw: {} iters in {} us = {:.2} us/op",
            iters,
            us,
            us as f64 / iters as f64
        );
    }
}
