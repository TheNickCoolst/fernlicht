//! Frame-id / timestamp watermark: white/black blocks in the top-left corner
//! of a BGRA8 frame. The fake encoder is a pass-through, so the decoder reads
//! the blocks back and computes frame drop counts and pipeline latency.
//!
//! Layout: 48 bits = 16-bit frame id (high bits of the packed value) + 32-bit
//! tag such as `pts_us / 100`. Bit `i` (LSB first) occupies cell
//! `(i % 12, i / 12)`; each cell is [`CELL`] x [`CELL`] pixels. Total watermark
//! area is 96 x 32 pixels at `CELL = 8`.

use sr_core::{Error, Result};

/// Side length of one cell in pixels.
pub const CELL: u32 = 8;
/// Number of cells in one row.
pub const COLS: u32 = 12;
/// Number of cell rows.
pub const ROWS: u32 = 4;
/// Number of bits in the watermark.
pub const BITS: u32 = 48;
/// Watermark width in pixels (`COLS * CELL`).
pub const WIDTH: u32 = COLS * CELL;
/// Watermark height in pixels (`ROWS * CELL`).
pub const HEIGHT: u32 = ROWS * CELL;

const BPP: usize = 4;

/// Pack a 16-bit frame id and a 32-bit tag into the 48-bit watermark value.
///
/// # Examples
///
/// ```
/// use sr_testkit::watermark;
/// let v = watermark::pack(7, 1234);
/// assert_eq!(watermark::unpack(v), (7, 1234));
/// ```
pub fn pack(frame_id: u32, tag32: u32) -> u64 {
    (((frame_id & 0xffff) as u64) << 32) | tag32 as u64
}

/// Split a watermark value into `(frame_id, tag32)`.
pub fn unpack(v: u64) -> (u32, u32) {
    (((v >> 32) & 0xffff) as u32, (v & 0xffff_ffff) as u32)
}

fn check_layout(len: usize, stride: usize) -> Result<()> {
    let min_stride = WIDTH as usize * BPP;
    if stride < min_stride {
        return Err(Error::invalid_argument(format!(
            "stride {stride} is smaller than watermark row width {min_stride}"
        )));
    }
    let need = stride
        .checked_mul(HEIGHT as usize)
        .ok_or_else(|| Error::invalid_argument("stride overflow"))?;
    if len < need {
        return Err(Error::invalid_argument(format!(
            "buffer of {len} bytes is too small for watermark ({need} bytes needed)"
        )));
    }
    Ok(())
}

/// Draw the 48 watermark bits into `buf` (BGRA8, `stride` bytes per row).
///
/// # Examples
///
/// ```
/// use sr_testkit::watermark;
/// let mut buf = vec![0u8; (watermark::WIDTH as usize) * (watermark::HEIGHT as usize) * 4];
/// watermark::draw(&mut buf, watermark::WIDTH as usize * 4, watermark::pack(1, 2)).unwrap();
/// assert_eq!(watermark::unpack(watermark::read(&buf, watermark::WIDTH as usize * 4).unwrap()), (1, 2));
/// ```
pub fn draw(buf: &mut [u8], stride: usize, bits: u64) -> Result<()> {
    check_layout(buf.len(), stride)?;
    let cell = CELL as usize;
    for i in 0..BITS {
        let bit = (bits >> i) & 1;
        let col = (i % COLS) as usize;
        let row = (i / COLS) as usize;
        let v: u8 = (bit as u8).wrapping_mul(255);
        for y in 0..cell {
            let base = (row * cell + y) * stride + col * cell * BPP;
            let end = base + cell * BPP;
            let mut p = base;
            while p < end {
                buf[p] = v;
                buf[p + 1] = v;
                buf[p + 2] = v;
                buf[p + 3] = 255;
                p += BPP;
            }
        }
    }
    Ok(())
}

/// Read the 48 watermark bits from `buf` (BGRA8, `stride` bytes per row).
///
/// Each cell is sampled at its inner pixels (the border is skipped so scaling
/// and edge bleed do not matter). A majority vote decides the bit. Returns
/// `Error::Other` when a cell has too little contrast (no clear white/black).
pub fn read(buf: &[u8], stride: usize) -> Result<u64> {
    check_layout(buf.len(), stride)?;
    let cell = CELL as usize;
    let inset = (CELL / 4) as usize; // 2
    let inner = cell - 2 * inset; // 4
    let total = (inner * inner) as u32;
    let mut bits = 0u64;
    for i in 0..BITS {
        let col = (i % COLS) as usize;
        let row = (i / COLS) as usize;
        let mut bright = 0u32;
        let mut dark = 0u32;
        for y in 0..inner {
            let base = (row * cell + inset + y) * stride + (col * cell + inset) * BPP;
            for x in 0..inner {
                let p = base + x * BPP;
                let sum = buf[p] as u32 + buf[p + 1] as u32 + buf[p + 2] as u32;
                if sum >= 480 {
                    bright += 1;
                } else if sum <= 288 {
                    dark += 1;
                }
            }
        }
        // Low contrast: fewer than 80 % of the sampled pixels are clearly
        // white or clearly black.
        if (bright + dark) * 100 < total * 80 {
            return Err(Error::other(format!(
                "watermark cell {i} at col {col}, row {row} has low contrast"
            )));
        }
        if bright == dark {
            return Err(Error::other(format!(
                "watermark cell {i} at col {col}, row {row} is ambiguous"
            )));
        }
        if bright > dark {
            bits |= 1u64 << i;
        }
    }
    Ok(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: usize, h: usize) -> (Vec<u8>, usize) {
        let stride = w * 4;
        (vec![0u8; stride * h], stride)
    }

    #[test]
    fn pack_unpack_roundtrip() {
        for (id, tag) in [
            (0u32, 0u32),
            (1, 2),
            (0xffff, 0xffff_ffff),
            (0x1234, 0xdead_beef),
        ] {
            let p = pack(id, tag);
            assert!(p < (1u64 << 48), "packed value must fit in 48 bits");
            assert_eq!(unpack(p), (id, tag));
        }
    }

    #[test]
    fn draw_read_roundtrip_many_ids() {
        let (mut buf, stride) = frame(128, 64);
        let values: Vec<u64> = (0..64u64)
            .map(|i| {
                pack(
                    i as u32 * 37 % 0x10000,
                    (i as u32).wrapping_mul(0x9e37_79b9),
                )
            })
            .chain([0u64, u64::MAX >> 16, pack(0xffff, 0xffff_ffff)])
            .collect();
        for v in values {
            // Fill the rest of the frame with mid-tone pixels to prove the
            // watermark area alone decides the result.
            for b in buf.iter_mut() {
                *b = 128;
            }
            let bits = v & ((1u64 << 48) - 1);
            draw(&mut buf, stride, bits).unwrap();
            let got = read(&buf, stride).unwrap();
            assert_eq!(got, bits, "roundtrip for {bits:#x}");
            assert_eq!(unpack(got), unpack(bits));
        }
    }

    #[test]
    fn read_tolerates_noise_and_rescales() {
        let (mut buf, stride) = frame(128, 64);
        let bits = pack(0xabcd, 0x1234_5678);
        for b in buf.iter_mut() {
            *b = 255;
        }
        draw(&mut buf, stride, bits).unwrap();
        // Flip 1 pixel in 8 in every cell: majority vote fixes it.
        let mut n = 0u32;
        for y in 0..HEIGHT as usize {
            for x in 0..WIDTH as usize {
                n = n.wrapping_mul(1664525).wrapping_add(1013904223);
                if n.is_multiple_of(8) {
                    let p = y * stride + x * BPP;
                    buf[p] = 255 - buf[p];
                    buf[p + 1] = 255 - buf[p + 1];
                    buf[p + 2] = 255 - buf[p + 2];
                }
            }
        }
        assert_eq!(read(&buf, stride).unwrap(), bits);
    }

    #[test]
    fn low_contrast_rejected() {
        // All mid-gray frame: no cell has white or black pixels.
        let (buf, stride) = frame(128, 64);
        let mut gray = buf.clone();
        for b in gray.iter_mut() {
            *b = 128;
        }
        assert!(read(&gray, stride).is_err());

        // Only one cell is erased to gray: still rejected.
        let bits = pack(7, 99);
        let mut buf2 = buf;
        for b in buf2.iter_mut() {
            *b = 0;
        }
        draw(&mut buf2, stride, bits).unwrap();
        for y in 0..CELL as usize {
            for x in 0..CELL as usize {
                let p = y * stride + x * BPP;
                buf2[p] = 128;
                buf2[p + 1] = 128;
                buf2[p + 2] = 128;
            }
        }
        assert!(read(&buf2, stride).is_err());
    }

    #[test]
    fn small_buffers_rejected() {
        let mut buf = vec![0u8; 16];
        assert!(draw(&mut buf, 16, 0).is_err());
        assert!(read(&buf, 16).is_err());
        // Stride big enough but not enough rows.
        let buf = vec![0u8; WIDTH as usize * 4 * (HEIGHT as usize - 1)];
        assert!(read(&buf, WIDTH as usize * 4).is_err());
    }

    #[test]
    fn empty_buffers_rejected() {
        let mut buf: Vec<u8> = Vec::new();
        assert!(draw(&mut buf, 0, 0).is_err());
        assert!(read(&buf, 0).is_err());
        assert!(draw(&mut buf, WIDTH as usize * 4, 0).is_err());
    }

    #[test]
    fn exact_minimal_buffer_roundtrips() {
        let w = WIDTH as usize;
        let h = HEIGHT as usize;
        let stride = w * BPP;
        let mut buf = vec![0u8; stride * h];
        let bits = pack(0x1234, 0x5678_9abc);
        draw(&mut buf, stride, bits).unwrap();
        assert_eq!(read(&buf, stride).unwrap(), bits);
    }

    #[test]
    fn padded_stride_roundtrips() {
        let stride = WIDTH as usize * BPP + 16; // extra padding per row
        let mut buf = vec![0u8; stride * HEIGHT as usize];
        let bits = pack(u16::MAX as u32, u32::MAX);
        draw(&mut buf, stride, bits).unwrap();
        assert_eq!(read(&buf, stride).unwrap(), bits);
        assert_eq!(unpack(bits), (u16::MAX as u32, u32::MAX));
    }

    #[test]
    fn pack_unpack_wraparound() {
        for (id, tag) in [(u32::MAX, u32::MAX), (0, u32::MAX), (u32::MAX, 0)] {
            let p = pack(id, tag);
            assert_eq!(unpack(p), (id & 0xffff, tag));
        }
    }

    #[test]
    fn read_rejects_truncated_last_row() {
        let stride = WIDTH as usize * BPP;
        let buf = vec![0u8; stride * HEIGHT as usize - 1];
        assert!(read(&buf, stride).is_err());
    }

    #[test]
    #[ignore]
    fn bench_watermark_draw_read() {
        let stride = 1920 * BPP;
        let mut buf = vec![0u8; stride * 1080];
        let bits = pack(1234, 567890);
        let iters = 10_000u32;
        let t = std::time::Instant::now();
        for i in 0..iters {
            draw(&mut buf, stride, bits.wrapping_add(i as u64)).unwrap();
            let _ = read(&buf, stride).unwrap();
        }
        let us = t.elapsed().as_micros();
        println!(
            "watermark draw+read: {} iters in {} us = {:.2} us/op",
            iters,
            us,
            us as f64 / iters as f64
        );
    }
}
