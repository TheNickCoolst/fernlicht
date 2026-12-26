//! CPU-only example: measure Annex-B <-> AVCC conversion throughput.
//!
//! Runs on every target (no VideoToolbox required). Prints ns/iter and MiB/s.

use sr_codec_apple::annexb::*;
use sr_core::Codec;
use std::time::Instant;

fn make_annexb() -> Vec<u8> {
    let mut v = Vec::with_capacity(64 * 1024);
    for i in 0..100u32 {
        v.extend_from_slice(&[0, 0, 0, 1]);
        v.push(if i == 0 { 0x67 } else { 0x41 });
        v.resize(v.len() + 599, 0xAB);
    }
    v
}

fn main() {
    let annexb = make_annexb();
    let mut out = Vec::with_capacity(annexb.len() + 1024);
    let iters = 10_000usize;

    let t = Instant::now();
    for _ in 0..iters {
        out.clear();
        let s = annexb_to_avcc(Codec::H264, &annexb, false, &mut out).unwrap();
        std::hint::black_box(s);
    }
    let dt = t.elapsed();
    let ns = dt.as_nanos() as f64 / iters as f64;
    let mib = (annexb.len() * iters) as f64 / (1024.0 * 1024.0) / dt.as_secs_f64();
    println!("annexb_to_avcc: {:.0} ns/iter, {:.1} MiB/s", ns, mib);

    // avcc -> annexb
    let mut avcc = Vec::new();
    let _ = annexb_to_avcc(Codec::H264, &annexb, false, &mut avcc);
    let mut out2 = Vec::with_capacity(avcc.len() + 1024);
    let t = Instant::now();
    for _ in 0..iters {
        out2.clear();
        let kf = avcc_to_annexb(Codec::H264, None, &avcc, 4, &mut out2).unwrap();
        std::hint::black_box(kf);
    }
    let dt = t.elapsed();
    let ns = dt.as_nanos() as f64 / iters as f64;
    let mib = (avcc.len() * iters) as f64 / (1024.0 * 1024.0) / dt.as_secs_f64();
    println!("avcc_to_annexb: {:.0} ns/iter, {:.1} MiB/s", ns, mib);

    // count NALUs
    let t = Instant::now();
    for _ in 0..iters {
        let c = NaluIter::new(&annexb).count();
        std::hint::black_box(c);
    }
    let dt = t.elapsed();
    println!(
        "NaluIter::count: {:.0} ns/iter",
        dt.as_nanos() as f64 / iters as f64
    );
}
