//! Runnable example: exercise the pure helpers of `sr-codec-windows` and print
//! throughput/latency statistics. Runs on every OS (no hardware required).
//!
//! Usage:
//!   cargo run -p sr-codec-windows --example helper_stats --release

use std::hint::black_box;
use std::time::Instant;

use sr_codec_windows::{convert, intra, latency, nvenc, pool, ring};

fn time_iters(iters: u64, f: impl Fn()) -> f64 {
    for _ in 0..1000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    if elapsed == 0.0 {
        0.0
    } else {
        iters as f64 / elapsed / 1_000_000.0
    }
}

#[cfg(unix)]
mod sysinfo {
    use std::time::Instant;

    #[repr(C)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i64,
    }

    #[repr(C)]
    struct Rusage {
        ru_utime: Timeval,
        ru_stime: Timeval,
        ru_maxrss: i64,
    }

    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }

    pub fn sample() -> (u64, i64) {
        let mut usage = Rusage {
            ru_utime: Timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            ru_stime: Timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            ru_maxrss: 0,
        };
        // SAFETY: `usage` is a valid stack-allocated Rusage; getrusage writes
        // only within that object.
        unsafe {
            getrusage(0, &mut usage);
        }
        let cpu_us = usage.ru_utime.tv_sec as u64 * 1_000_000
            + usage.ru_utime.tv_usec as u64
            + usage.ru_stime.tv_sec as u64 * 1_000_000
            + usage.ru_stime.tv_usec as u64;
        (cpu_us, usage.ru_maxrss)
    }

    pub fn wall_now() -> Instant {
        Instant::now()
    }
}

fn main() {
    #[cfg(unix)]
    let (start_cpu_us, _) = sysinfo::sample();
    #[cfg(unix)]
    let start_wall = sysinfo::wall_now();
    const ITERS: u64 = 1_000_000;
    println!("sr-codec-windows helper stats ({} iters each)", ITERS);

    let mops = time_iters(ITERS, || {
        let _ = black_box(latency::us_to_mf_time(12345));
    });
    println!("us_to_mf_time            {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(latency::mf_time_to_us(123450));
    });
    println!("mf_time_to_us            {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(latency::frame_interval_100ns(60));
    });
    println!("frame_interval_100ns     {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(latency::kbps_to_bps(8000));
    });
    println!("kbps_to_bps              {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(latency::ring_next(5, 3));
    });
    println!("ring_next                {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(convert::align_up(1921, 16));
    });
    println!("align_up                 {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(convert::nv12_aligned_frame_bytes(1920, 1080, 16));
    });
    println!("nv12_aligned_frame_bytes {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(convert::p010_frame_bytes(1920, 1080, 16));
    });
    println!("p010_frame_bytes         {:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(intra::intra_refresh_slice_count(1080, 32));
    });
    println!("intra_refresh_slice_count{:8.2} Mops/s", mops);

    let mops = time_iters(ITERS, || {
        let _ = black_box(intra::clamp_invalidation_range(2, 7, 10));
    });
    println!("clamp_invalidation_range {:8.2} Mops/s", mops);

    let iters2: u64 = 100_000;
    let t = Instant::now();
    for _ in 0..iters2 {
        let mut r = ring::RingCursor::new(3);
        for _ in 0..3 {
            black_box(r.reserve_write());
        }
        for _ in 0..3 {
            black_box(r.consume_read());
        }
    }
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "ring_cursor_3x3          {:8.2} Mops/s",
        (iters2 * 6) as f64 / elapsed / 1_000_000.0
    );

    // BufferPool reuse.
    let pool_start = Instant::now();
    let mut p = pool::BufferPool::new(4096, 8);
    for _ in 0..ITERS {
        let mut b = p.acquire();
        b.resize(1024, 0);
        black_box(&b);
        p.release(b);
    }
    let pool_us = pool_start.elapsed().as_micros();
    println!("buffer_pool ({} acq/rel): {} us", ITERS, pool_us);

    let probe_start = Instant::now();
    let p = nvenc::probe_nvenc();
    let probe_us = probe_start.elapsed().as_micros();
    println!(
        "nvenc probe: dll_available={} max_version={} negotiated={} ({} us)",
        p.dll_available, p.max_version, p.negotiated_version, probe_us
    );

    println!("is_supported() = {}", sr_codec_windows::is_supported());
    #[cfg(unix)]
    {
        let (end_cpu_us, rss_kb) = sysinfo::sample();
        let wall_s = start_wall.elapsed().as_secs_f64();
        let cpu_s = (end_cpu_us.saturating_sub(start_cpu_us)) as f64 / 1_000_000.0;
        let cpu_pct = if wall_s > 0.0 {
            cpu_s / wall_s * 100.0
        } else {
            0.0
        };
        #[cfg(target_os = "macos")]
        let rss_kib = rss_kb / 1024;
        #[cfg(not(target_os = "macos"))]
        let rss_kib = rss_kb;
        println!("process CPU (approx): {:.2}%", cpu_pct);
        println!("process RSS (max): {} KiB", rss_kib);
    }
    #[cfg(not(unix))]
    {
        println!("process CPU/RSS: not measured on this OS");
    }
    println!("done");
}
