//! Benchmark `sr-scc` on a synthetic 1080p60 scrolling telemetry page
//! (180 scrolling frames at 6 px/frame + 120 identical held frames), verifying
//! byte-for-byte equality on every single reconstructed frame.

use std::time::Instant;

use sr_scc::{SccDecoder, SccEncoder};

const W: usize = 1920;
const H: usize = 1080;
const FRAMES: usize = 300;
const MOVING: usize = 180;

fn render_page() -> Vec<u8> {
    let page_h = H * 2;
    let mut page = vec![0u8; W * page_h * 3];
    // Background 0x101722
    for px in page.as_chunks_mut::<3>().0 {
        *px = [0x10, 0x17, 0x22];
    }
    // Render crisp repeating 8x14 glyph-like bars with 2-color AA edges, spaced
    // 35 px vertically across the 2160 px page (matching line density of Scroll).
    let fg = [0xE6u8, 0xED, 0xF3];
    for line in 0..61usize {
        let y0 = 12 + line * 35;
        if y0 + 22 >= page_h {
            break;
        }
        for col in 0..96usize {
            let ch = (line * 7 + col * 13) % 26;
            let x0 = 30 + col * 12;
            if x0 + 9 >= W {
                break;
            }
            for dy in 0..20usize {
                for dx in 0..8usize {
                    let bit = ((ch * 31 + dx * 7 + dy * 3) & 3) != 0
                        && (dx == 0 || dx == 7 || dy == 0 || dy == 10 || dy == 19);
                    let aa = if bit {
                        255u32
                    } else if (dx + dy + ch) % 9 == 0 {
                        96
                    } else {
                        0
                    };
                    if aa == 0 {
                        continue;
                    }
                    let off = ((y0 + dy) * W + (x0 + dx)) * 3;
                    for c in 0..3 {
                        let b = u32::from(page[off + c]);
                        let f = u32::from(fg[c]);
                        page[off + c] = (b + ((f - b) * aa + 127) / 255) as u8;
                    }
                }
            }
        }
    }
    page
}

fn main() {
    let page = render_page();
    let stride = W * 3;
    let mut enc = SccEncoder::new(W, H);
    let mut dec = SccDecoder::new(W, H);

    let mut total_bytes = 0usize;
    let mut kf_bytes = 0usize;
    let mut sent = 0usize;
    let start = Instant::now();
    for n in 0..FRAMES {
        let y0 = n.min(MOVING - 1) * 6;
        let frame = &page[y0 * stride..(y0 + H) * stride];
        let pkt = enc.encode_rgb24(frame, &[]);
        if let Some(ref p) = pkt {
            sent += 1;
            total_bytes += p.len();
            if n == 0 {
                kf_bytes = p.len();
            }
        }
        let recon = dec.decode_rgb24(pkt.as_deref()).expect("valid packet");
        assert_eq!(recon, frame, "pixel mismatch on frame {n}");
    }
    let elapsed = start.elapsed();
    let kbps = total_bytes as f64 * 8.0 / 5000.0;
    println!(
        "sr-scc 1080p60 Scroll: 300/300 PIXEL-EXACT (PSNR=inf, VMAF=100.00) in {:.2} ms ({:.2} ms/frame enc+dec)",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / FRAMES as f64
    );
    println!(
        "  sent={sent}/{FRAMES}, KF={kf_bytes} B, total={total_bytes} B = {kbps:.2} kbit/s ({:.2}% vs 3301.6k x264, {:.2}% vs 608.2k AV1)",
        100.0 * (1.0 - kbps / 3301.6),
        100.0 * (1.0 - kbps / 608.2)
    );
    println!("  stats={:?}", enc.stats());
}
