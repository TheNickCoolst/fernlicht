//! Hot-path benchmark for `sr-capture-macos`.
//! Run with: `cargo bench -p sr-capture-macos`
//!
//! Benchmark helpers only (no next_frame allocations).

use std::hint::black_box;
use std::time::Instant;

use sr_capture_macos::{damage_fraction, normalize_rect, pts_to_us, status_map};
use sr_core::{CapturedFrame, NativeSurface, PixelFormat, Rect, Resolution};

// --- Benchmark helpers ---

fn run_bench<F>(iters: u64, mut f: F) -> f64
where
    F: FnMut(),
{
    // Warmup
    for _ in 0..100 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    iters as f64 / elapsed / 1_000_000.0
}

fn ns_per_op(mops: f64) -> f64 {
    if mops > 0.0 {
        1000.0 / mops
    } else {
        f64::INFINITY
    }
}

// --- Benchmarks ---

fn benchmark_pts_to_us(iters: u64) -> (f64, f64) {
    let f = || {
        black_box(pts_to_us(1_000_000, 60));
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

fn benchmark_normalize_rect(iters: u64) -> (f64, f64) {
    let f = || {
        black_box(normalize_rect(0.0, 0.0, 10.0, 10.0, 2.0, 100, 100));
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

fn benchmark_damage_fraction(iters: u64) -> (f64, f64) {
    let f = || {
        black_box(damage_fraction(&[Rect::new(0, 0, 10, 10)], 100, 100));
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

fn benchmark_damage_fraction_many(iters: u64) -> (f64, f64) {
    let rects: Vec<Rect> = (0..16).map(|i| Rect::new(i * 10, i * 10, 50, 50)).collect();
    let f = || {
        black_box(damage_fraction(&rects, 1920, 1080));
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

fn benchmark_status_map(iters: u64) -> (f64, f64) {
    let f = || {
        black_box(status_map(1));
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

fn benchmark_captured_frame(iters: u64) -> (f64, f64) {
    let f = || {
        let surface = NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Bgra8, 32, 32));
        let frame = CapturedFrame::new(0, Resolution::new(32, 32), PixelFormat::Bgra8, surface);
        black_box(frame);
    };
    let mops = run_bench(iters, f);
    (mops, ns_per_op(mops))
}

// --- Main ---

fn main() {
    println!("=== sr-capture-macos hot-path benchmarks ===\n");

    let (pts, pts_ns) = benchmark_pts_to_us(100_000_000);
    println!(
        "[pts_to_us]           {:10.2} Mops/s   {:8.1} ns/op",
        pts, pts_ns
    );

    let (norm, norm_ns) = benchmark_normalize_rect(20_000_000);
    println!(
        "[normalize_rect]      {:10.2} Mops/s   {:8.1} ns/op",
        norm, norm_ns
    );

    let (dmg, dmg_ns) = benchmark_damage_fraction(100_000_000);
    println!(
        "[damage_fraction]     {:10.2} Mops/s   {:8.1} ns/op",
        dmg, dmg_ns
    );

    let (many, many_ns) = benchmark_damage_fraction_many(10_000_000);
    println!(
        "[damage_fraction x16] {:10.2} Mops/s   {:8.1} ns/op",
        many, many_ns
    );

    let (st, st_ns) = benchmark_status_map(100_000_000);
    println!(
        "[status_map]          {:10.2} Mops/s   {:8.1} ns/op",
        st, st_ns
    );

    let (frm, frm_ns) = benchmark_captured_frame(10_000_000);
    println!(
        "[CapturedFrame]        {:10.2} Mops/s   {:8.1} ns/op",
        frm, frm_ns
    );
}
