use std::time::Instant;

use sr_codec_apple::annexb::{self, ParamSets};
use sr_core::Codec;

fn bench_avcc_contains_keyframe() {
    let mut avcc_buf = Vec::new();
    for _ in 0..100u32 {
        let nalu = vec![0x41; 201];
        avcc_buf.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        avcc_buf.extend_from_slice(&nalu);
    }
    // Make the last NALU a keyframe.
    let kf = vec![0x65u8; 201];
    avcc_buf.extend_from_slice(&(kf.len() as u32).to_be_bytes());
    avcc_buf.extend_from_slice(&kf);
    let iters = 50_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = annexb::avcc_contains_keyframe(Codec::H264, &avcc_buf, 4);
    }
    let dt = t.elapsed();
    println!(
        "avcc_contains_keyframe: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );
}

fn bench_annexb_to_avcc_with_ps() {
    let mut annexb_buf = Vec::new();
    let sps = vec![0x67u8; 64];
    let pps = vec![0x68u8; 16];
    let idr = vec![0x65u8; 200];
    annexb_buf.extend_from_slice(&[0, 0, 0, 1]);
    annexb_buf.extend_from_slice(&sps);
    annexb_buf.extend_from_slice(&[0, 0, 0, 1]);
    annexb_buf.extend_from_slice(&pps);
    annexb_buf.extend_from_slice(&[0, 0, 0, 1]);
    annexb_buf.extend_from_slice(&idr);
    let iters = 50_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let mut out = Vec::with_capacity(annexb_buf.len());
        let _ = annexb::annexb_to_avcc(Codec::H264, &annexb_buf, true, &mut out);
    }
    let dt = t.elapsed();
    println!(
        "annexb_to_avcc (incl ps): {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );
}

fn bench_param_sets_push() {
    let sps = vec![0x67u8; 64];
    let pps = vec![0x68u8; 16];
    let vps = vec![0x40u8; 32];
    let iters = 50_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let mut ps = ParamSets::default();
        let _ = ps.push(Codec::Hevc, &vps);
        let _ = ps.push(Codec::Hevc, &sps);
        let _ = ps.push(Codec::Hevc, &pps);
    }
    let dt = t.elapsed();
    println!(
        "param_sets push (3): {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );
}

fn bench_param_sets_ordered() {
    let mut ps = ParamSets::default();
    ps.push(Codec::Hevc, &[0x40u8; 32]);
    ps.push(Codec::Hevc, &[0x42u8; 64]);
    ps.push(Codec::Hevc, &[0x44u8; 16]);
    let iters = 100_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = ps.ordered(Codec::Hevc);
    }
    let dt = t.elapsed();
    println!(
        "param_sets ordered: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );
}

fn main() {
    // Build a realistic Annex-B access unit (~100 NALUs).
    let mut annexb_buf = Vec::new();
    let sps = vec![0x67u8; 64];
    let pps = vec![0x68u8; 16];
    let mut ps = ParamSets::default();
    ps.push(Codec::H264, &sps);
    ps.push(Codec::H264, &pps);
    for i in 0..100u32 {
        annexb_buf.extend_from_slice(&[0, 0, 0, 1]);
        annexb_buf.push(0x41); // non-IDR slice
        annexb_buf.extend_from_slice(&[i as u8; 200]);
    }

    // Build an AVCC payload of similar size.
    let mut avcc_buf = Vec::new();
    for _ in 0..100u32 {
        let nalu = vec![0x41; 201];
        avcc_buf.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        avcc_buf.extend_from_slice(&nalu);
    }

    let iters = 50_000usize;

    // annexb_to_avcc
    let t = Instant::now();
    for _ in 0..iters {
        let mut out = Vec::with_capacity(annexb_buf.len());
        let _ = annexb::annexb_to_avcc(Codec::H264, &annexb_buf, false, &mut out);
    }
    let dt = t.elapsed();
    println!(
        "annexb_to_avcc: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );

    // avcc_to_annexb
    let t = Instant::now();
    for _ in 0..iters {
        let mut out = Vec::with_capacity(avcc_buf.len() + 64);
        let _ = annexb::avcc_to_annexb(Codec::H264, Some(&ps), &avcc_buf, 4, &mut out);
    }
    let dt = t.elapsed();
    println!(
        "avcc_to_annexb: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );

    // NaluIter count
    let t = Instant::now();
    for _ in 0..iters {
        let _ = annexb::NaluIter::new(&annexb_buf).count();
    }
    let dt = t.elapsed();
    println!(
        "NaluIter count: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );

    // frame_contains_keyframe
    let t = Instant::now();
    for _ in 0..iters {
        let _ = annexb::frame_contains_keyframe(Codec::H264, &annexb_buf);
    }
    let dt = t.elapsed();
    println!(
        "frame_contains_keyframe: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );

    // absorb_annexb (param sets)
    let t = Instant::now();
    for _ in 0..iters {
        let mut p = ParamSets::default();
        let _ = p.absorb_annexb(Codec::H264, &annexb_buf);
    }
    let dt = t.elapsed();
    println!(
        "absorb_annexb: {} iters in {:?} ({:.0} ns/iter)",
        iters,
        dt,
        dt.as_nanos() as f64 / iters as f64
    );

    bench_avcc_contains_keyframe();
    bench_annexb_to_avcc_with_ps();
    bench_param_sets_push();
    bench_param_sets_ordered();
}
