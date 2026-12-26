//! Runnable stats example for the pure-Rust helpers in `sr-codec-linux`.
//!
//! Run with: `cargo run -p sr-codec-linux --example codec_stats --release`
//!
//! The VA-API runtime path is Linux-only and is not exercised here; this
//! example measures the helpers that build and run on every OS.

use sr_codec_linux::bitstream::h264::{parse_sps, write_sps_annexb};
use sr_codec_linux::convert::{bgra_to_nv12, bgra_to_p010};
use std::time::Instant;

#[cfg(unix)]
use libc::{getrusage, rusage, RUSAGE_SELF};

fn rss_bytes() -> Option<usize> {
    #[cfg(unix)]
    {
        // SAFETY: getrusage writes into the provided zeroed struct.
        let mut ru: rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { getrusage(RUSAGE_SELF, &mut ru) };
        if rc != 0 {
            return None;
        }
        let raw = ru.ru_maxrss as usize;
        // macOS reports bytes, Linux reports kilobytes.
        if cfg!(target_os = "macos") {
            Some(raw)
        } else {
            Some(raw * 1024)
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn cpu_time_ms() -> Option<f64> {
    #[cfg(unix)]
    {
        let mut ru: rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { getrusage(RUSAGE_SELF, &mut ru) };
        if rc != 0 {
            return None;
        }
        let user = ru.ru_utime.tv_sec as f64 * 1000.0 + ru.ru_utime.tv_usec as f64 / 1000.0;
        let sys = ru.ru_stime.tv_sec as f64 * 1000.0 + ru.ru_stime.tv_usec as f64 / 1000.0;
        Some(user + sys)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn main() {
    let w = 1920usize;
    let h = 1080usize;

    // --- SPS write + parse roundtrip ---------------------------------------
    let iters = 100_000usize;
    let rss0 = rss_bytes();
    let cpu0 = cpu_time_ms();
    let t0 = Instant::now();
    for _ in 0..iters {
        let sps = write_sps_annexb(w as u32, h as u32, 60, 100);
        let parsed = parse_sps(&sps[4..]).expect("parse");
        std::hint::black_box(parsed.width);
    }
    let sps_elapsed = t0.elapsed();
    let cpu1 = cpu_time_ms();
    let rss1 = rss_bytes();
    println!(
        "sps_write_parse: iters={} elapsed={:?} throughput={:.2} Mops/s latency={:.1} ns/op",
        iters,
        sps_elapsed,
        iters as f64 / sps_elapsed.as_secs_f64() / 1e6,
        sps_elapsed.as_nanos() as f64 / iters as f64
    );
    if let (Some(a), Some(b)) = (cpu0, cpu1) {
        println!("  cpu_time_delta_ms={:.2}", b - a);
    }
    if let (Some(a), Some(b)) = (rss0, rss1) {
        println!(
            "  rss_before={:.2} MiB rss_after={:.2} MiB",
            a as f64 / (1024.0 * 1024.0),
            b as f64 / (1024.0 * 1024.0)
        );
    }

    // --- BGRA -> NV12 conversion -----------------------------------------
    let src = vec![0x80u8; w * h * 4];
    let mut y = vec![0u8; w * h];
    let mut uv = vec![0u8; (w * h) / 2];
    let iters2 = 200usize;
    let t1 = Instant::now();
    for _ in 0..iters2 {
        bgra_to_nv12(&src, w * 4, w, h, &mut y, w, &mut uv, w);
        std::hint::black_box(y[0]);
    }
    let conv_elapsed = t1.elapsed();
    println!(
        "bgra_to_nv12_1080p: iters={} elapsed={:?} throughput={:.1} fps latency={:.3} ms/frame",
        iters2,
        conv_elapsed,
        iters2 as f64 / conv_elapsed.as_secs_f64(),
        conv_elapsed.as_secs_f64() * 1000.0 / iters2 as f64
    );

    // --- BGRA -> P010 (10-bit HDR) conversion -------------------------------
    let mut yp = vec![0u8; w * h * 2];
    let mut uvp = vec![0u8; (w * h * 2) / 2];
    let t1p = Instant::now();
    for _ in 0..iters2 {
        bgra_to_p010(&src, w * 4, w, h, &mut yp, w * 2, &mut uvp, w * 2);
        std::hint::black_box(yp[0]);
    }
    let p010_elapsed = t1p.elapsed();
    println!(
        "bgra_to_p010_1080p: iters={} elapsed={:?} throughput={:.1} fps latency={:.3} ms/frame",
        iters2,
        p010_elapsed,
        iters2 as f64 / p010_elapsed.as_secs_f64(),
        p010_elapsed.as_secs_f64() * 1000.0 / iters2 as f64
    );

    // --- BitWriter/BitReader roundtrip -------------------------------------
    use sr_codec_linux::bitstream::bitio::{BitReader, BitWriter};
    let iters3 = 1_000_000usize;
    let t2 = Instant::now();
    for i in 0..iters3 {
        let mut wtr = BitWriter::with_capacity(8);
        wtr.write_bits(i as u32, 32);
        wtr.write_ue((i % 100) as u32);
        let bytes = wtr.into_vec();
        let mut rdr = BitReader::new(&bytes);
        let _ = rdr.read_bits(32);
        let _ = rdr.read_ue();
    }
    let bit_elapsed = t2.elapsed();
    println!(
        "bitwriter_roundtrip: iters={} elapsed={:?} throughput={:.2} Mops/s latency={:.1} ns/op",
        iters3,
        bit_elapsed,
        iters3 as f64 / bit_elapsed.as_secs_f64() / 1e6,
        bit_elapsed.as_nanos() as f64 / iters3 as f64
    );

    // --- Idle efficiency measurement ---------------------------------------
    let enc = sr_codec_linux::default_encoder();
    let dec = sr_codec_linux::default_decoder();
    let cpu0 = cpu_time_ms();
    let wall0 = Instant::now();
    while wall0.elapsed() < std::time::Duration::from_millis(100) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::hint::black_box(enc.caps());
        std::hint::black_box(dec.caps());
    }
    let wall = wall0.elapsed();
    let cpu1 = cpu_time_ms();
    let cpu_delta = cpu1.unwrap_or(0.0) - cpu0.unwrap_or(0.0);
    println!(
        "idle_100ms: wall={:?} cpu_time_delta_ms={:.3} (target ~0)",
        wall, cpu_delta
    );
    drop(enc);
    drop(dec);

    // --- Annex-B <-> AVCC conversion ---------------------------------------
    use sr_codec_linux::annexb::{annexb_to_avcc, avcc_to_annexb, ParamSets};
    use sr_core::Codec;
    let sps = sr_codec_linux::bitstream::h264::write_sps_annexb(w as u32, h as u32, 60, 100);
    let pps = sr_codec_linux::bitstream::h264::write_pps_annexb(100);
    let idr = [0u8, 0, 0, 1, 0x65, 0x88, 0x84];
    let mut au = Vec::new();
    au.extend_from_slice(&sps);
    au.extend_from_slice(&pps);
    au.extend_from_slice(&idr);
    let mut ps = ParamSets::default();
    ps.absorb_annexb(Codec::H264, &au);
    let mut avcc = Vec::new();
    let mut out = Vec::new();
    // Build AVCC from IDR only.
    let idr_nalu = [0x65u8, 0x88, 0x84];
    avcc.extend_from_slice(&(idr_nalu.len() as u32).to_be_bytes());
    avcc.extend_from_slice(&idr_nalu);
    let iters4 = 100_000usize;
    let t3 = Instant::now();
    for _ in 0..iters4 {
        out.clear();
        let _ = avcc_to_annexb(Codec::H264, Some(&ps), &avcc, 4, &mut out);
        let mut back = Vec::new();
        let _ = annexb_to_avcc(Codec::H264, &out, false, &mut back);
        std::hint::black_box(back.len());
    }
    let conv2_elapsed = t3.elapsed();
    println!(
        "annexb_avcc_roundtrip: iters={} elapsed={:?} throughput={:.2} Mops/s latency={:.1} ns/op",
        iters4,
        conv2_elapsed,
        iters4 as f64 / conv2_elapsed.as_secs_f64() / 1e6,
        conv2_elapsed.as_nanos() as f64 / iters4 as f64
    );

    // --- AV1 OBU framing ---------------------------------------------------
    use sr_codec_linux::bitstream::av1::{pack_obu, read_leb128, OBU_TEMPORAL_DELIMITER};
    let payload = vec![0xAAu8, 0xBB, 0xCC, 0xDD];
    let iters5 = 100_000usize;
    let t4 = Instant::now();
    for _ in 0..iters5 {
        let obu = pack_obu(OBU_TEMPORAL_DELIMITER, &payload);
        let (size, _) = read_leb128(&obu, 1).expect("leb128");
        std::hint::black_box(size);
    }
    let av1_elapsed = t4.elapsed();
    println!(
        "av1_obu_pack: iters={} elapsed={:?} throughput={:.2} Mops/s latency={:.1} ns/op",
        iters5,
        av1_elapsed,
        iters5 as f64 / av1_elapsed.as_secs_f64() / 1e6,
        av1_elapsed.as_nanos() as f64 / iters5 as f64
    );

    // --- Keyframe scheduler -------------------------------------------------
    use sr_codec_linux::keyframe::KeyframeScheduler;
    let iters6 = 100_000usize;
    let t5 = Instant::now();
    let mut ks = KeyframeScheduler::default();
    for i in 0..iters6 as u64 {
        std::hint::black_box(ks.decide(i * 1000, i % 30 == 0, false, false));
    }
    let kf_elapsed = t5.elapsed();
    println!(
        "keyframe_decide: iters={} elapsed={:?} throughput={:.2} Mops/s latency={:.1} ns/op",
        iters6,
        kf_elapsed,
        iters6 as f64 / kf_elapsed.as_secs_f64() / 1e6,
        kf_elapsed.as_nanos() as f64 / iters6 as f64
    );

    println!("nvenc_available={}", sr_codec_linux::nvenc_available());
    println!("done.");
}
