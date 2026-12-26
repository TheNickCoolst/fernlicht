//! Hot-path benchmark for `sr-codec-linux`.

use std::hint::black_box;
use std::time::Instant;

use sr_codec_linux::annexb::{annexb_to_avcc, avcc_to_annexb, ParamSets};
use sr_codec_linux::bitstream::bitio::{
    add_emulation_prevention, remove_emulation_prevention, BitReader, BitWriter,
};
use sr_codec_linux::bitstream::h264::{
    level_for, parse_pps, parse_sps, write_pps_annexb, write_sps_annexb,
};
use sr_codec_linux::convert::bgra_to_nv12;
use sr_core::Codec;

fn time_iters(iters: u64, f: impl Fn()) -> f64 {
    for _ in 0..1000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    iters as f64 / elapsed / 1e6
}

fn main() {
    let iters: u64 = 1_000_000;

    let sps_annexb = write_sps_annexb(1920, 1080, 60, 100);
    let sps_nal = &sps_annexb[4..];
    let mops = time_iters(iters, || {
        black_box(parse_sps(sps_nal).unwrap());
    });
    println!("parse_sps_1080p         {mops:8.2} Mops/s");

    let pps_annexb = write_pps_annexb(100);
    let pps_nal = &pps_annexb[4..];
    let mops = time_iters(iters, || {
        black_box(parse_pps(pps_nal, 100).unwrap());
    });
    println!("parse_pps               {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(level_for(1920, 1080, 60));
    });
    println!("level_for               {mops:8.2} Mops/s");

    let w = 1920usize;
    let h = 1080usize;
    let src = vec![128u8; w * h * 4];
    let mut y = vec![0u8; w * h];
    let mut uv = vec![0u8; w * (h / 2)];
    let alloc_iters: u64 = 100;
    let t = Instant::now();
    for _ in 0..alloc_iters {
        bgra_to_nv12(&src, w * 4, w, h, &mut y, w, &mut uv, w);
        black_box(&y[0]);
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "bgra_to_nv12_1080p      {:.2} ms/frame  ({:.1} frames/s)",
        secs / alloc_iters as f64 * 1000.0,
        alloc_iters as f64 / secs
    );

    let rbsp = vec![0u8; 4096];
    let mops = time_iters(iters / 10, || {
        let e = add_emulation_prevention(&rbsp);
        black_box(remove_emulation_prevention(&e));
    });
    println!("emulation_prev_4k       {mops:8.2} Mops/s (roundtrip)");

    let unit = write_sps_annexb(1920, 1080, 60, 100);
    let mops = time_iters(iters, || {
        let mut out = Vec::with_capacity(unit.len());
        let _ = annexb_to_avcc(Codec::H264, &unit, false, &mut out);
        black_box(out.len());
    });
    println!("annexb_to_avcc_sps      {mops:8.2} Mops/s");

    let mut avcc = Vec::new();
    let _ = annexb_to_avcc(Codec::H264, &unit, true, &mut avcc);
    let mut ps = ParamSets::default();
    let _ = ps.absorb_annexb(Codec::H264, &unit);
    let t = Instant::now();
    let alloc_iters2: u64 = 100_000;
    for _ in 0..alloc_iters2 {
        let mut out = Vec::with_capacity(avcc.len() + 64);
        let _ = avcc_to_annexb(Codec::H264, Some(&ps), &avcc, 4, &mut out);
        black_box(out.len());
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "avcc_to_annexb          {:.2} us/call  ({:.1} calls/s)",
        secs / alloc_iters2 as f64 * 1e6,
        alloc_iters2 as f64 / secs
    );

    let data = vec![0xFFu8; 64];
    let mops = time_iters(iters, || {
        let mut r = BitReader::new(&data);
        let _ = r.read_ue();
        black_box(r.remaining_bits());
    });
    println!("bitreader_read_ue       {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        let mut w = BitWriter::new();
        w.write_bits(0xAAAA, 16);
        w.write_bits(0x5555, 16);
        black_box(w.as_bytes().len());
    });
    println!("bitwriter_32bits        {mops:8.2} Mops/s");
}
