//! Runnable demo of the `sr-core` hot paths.
//!
//! Run with:
//! ```sh
//! cargo run --release --example hotpath_demo -p sr-core
//! ```
//!
//! It exercises the value types that run on every captured/encoded/presented
//! frame and prints throughput, latency, CPU usage and resident-set size.

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use sr_core::{
    AudioFrame, CapturedFrame, Codec, ColorInfo, CpuFrame, CursorShape, EncodedFrame, Error,
    InputEvent, NativeSurface, PixelFormat, Rect, Resolution,
};

// ---------------------------------------------------------------------------
// OS helpers
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn rusage() -> (usize, u64) {
    // Returns (rss_bytes, cpu_microseconds) for the current process.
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
        _rest: [i64; 16],
    }
    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut u = Rusage {
        ru_utime: Timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_stime: Timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_maxrss: 0,
        _rest: [0; 16],
    };
    // SAFETY: getrusage is a libc call; `u` is a valid mutable Rusage.
    unsafe {
        let _ = getrusage(0, &mut u);
    }
    let cpu_us = (u.ru_utime.tv_sec as u64 * 1_000_000 + u.ru_utime.tv_usec as u64)
        + (u.ru_stime.tv_sec as u64 * 1_000_000 + u.ru_stime.tv_usec as u64);
    let raw = u.ru_maxrss as usize;
    let rss = if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    };
    (rss, cpu_us)
}

#[cfg(not(unix))]
fn rusage() -> (usize, u64) {
    (0, 0)
}

fn rss_bytes() -> usize {
    rusage().0
}

fn cpu_us() -> u64 {
    rusage().1
}

// ---------------------------------------------------------------------------
// Reporting helpers
// ---------------------------------------------------------------------------

fn report_ops(name: &str, iters: u64, wall_secs: f64, cpu_delta_us: u64) {
    let mops = iters as f64 / wall_secs / 1e6;
    let ns_op = wall_secs / iters as f64 * 1e9;
    let cpu_pct = cpu_delta_us as f64 / (wall_secs * 1e6) * 100.0;
    println!("{name}: {mops:.2} Mops/s, {ns_op:.2} ns/op, CPU {cpu_pct:.1}%");
}

fn report_frames(name: &str, frames: u64, wall_secs: f64, cpu_delta_us: u64) {
    let fps = frames as f64 / wall_secs;
    let us_frame = wall_secs / frames as f64 * 1e6;
    let cpu_pct = cpu_delta_us as f64 / (wall_secs * 1e6) * 100.0;
    println!("{name}: {us_frame:.2} us/frame, {fps:.0} frames/s, CPU {cpu_pct:.1}%");
}

fn main() {
    let iters: u64 = 5_000_000;
    let frames: u64 = 1000;

    // --- Rect intersect ---------------------------------------------------
    let a = Rect::new(10, 20, 100, 80);
    let b = Rect::new(50, 60, 120, 90);
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(a.intersect(&b));
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("rect_intersect", iters, wall, cpu_us() - cpu0);

    // --- Rect union -------------------------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(a.union(&b));
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("rect_union", iters, wall, cpu_us() - cpu0);

    // --- Rect intersects (bool) -----------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(a.intersects(&b));
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("rect_intersects", iters, wall, cpu_us() - cpu0);

    // --- Codec::parse (no allocation) ------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(Codec::parse("hevc"));
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("codec_parse", iters, wall, cpu_us() - cpu0);

    // --- NativeSurface access (4 calls) ----------------------------------
    let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 64, 64));
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(surf.width());
        black_box(surf.height());
        black_box(surf.format());
        black_box(surf.is_cpu());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops(
        "native_surface_access (4 calls)",
        iters,
        wall,
        cpu_us() - cpu0,
    );

    // --- NativeSurface clone (refcount bump) ------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        let c = surf.clone();
        black_box(c);
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("native_surface_clone", iters, wall, cpu_us() - cpu0);

    // --- CpuFrame zeroed 1080p ------------------------------------------
    for (fmt, name) in [
        (PixelFormat::Bgra8, "cpu_frame_zeroed_1080p_bgra"),
        (PixelFormat::Nv12, "cpu_frame_zeroed_1080p_nv12"),
        (PixelFormat::P010, "cpu_frame_zeroed_1080p_p010"),
    ] {
        let cpu0 = cpu_us();
        let t = Instant::now();
        for _ in 0..frames {
            black_box(CpuFrame::zeroed(fmt, 1920, 1080));
        }
        let wall = t.elapsed().as_secs_f64();
        report_frames(name, frames, wall, cpu_us() - cpu0);
    }

    // --- Resolution pixels -----------------------------------------------
    let res = Resolution::new(1920, 1080);
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(res.pixels());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("resolution_pixels", iters, wall, cpu_us() - cpu0);

    // --- Resolution::scale (adaptive) ------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(res.scale(750));
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("resolution_scale", iters, wall, cpu_us() - cpu0);

    // --- Resolution::even ------------------------------------------------
    let r_odd = Resolution::new(1921, 1081);
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(r_odd.even());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("resolution_even", iters, wall, cpu_us() - cpu0);

    // --- EncodedFrame construction ---------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for i in 0..iters {
        let e = EncodedFrame::new(
            i as u32,
            i,
            Codec::H264,
            i % 60 == 0,
            Bytes::from_static(&[0u8; 4]),
        );
        black_box(e.is_keyframe());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("encoded_frame_new", iters, wall, cpu_us() - cpu0);

    // --- AudioFrame construction + frames() ------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 240 * 4]));
        black_box(a.frames());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("audio_frame_new_frames", iters, wall, cpu_us() - cpu0);

    // --- CapturedFrame::damaged_area (single rect) -----------------------
    let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
    let mut cf = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
    cf.damage.push(Rect::new(0, 0, 4, 4));
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(cf.damaged_area());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("captured_frame_damaged_area", iters, wall, cpu_us() - cpu0);

    // --- InputEvent construction -----------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        let ev = InputEvent::key(0x04, true);
        black_box(ev);
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("input_event_key", iters, wall, cpu_us() - cpu0);

    // --- ColorInfo::is_hdr ------------------------------------------------
    let ci = ColorInfo::HDR10;
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(ci.is_hdr());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("color_info_is_hdr", iters, wall, cpu_us() - cpu0);

    // --- CursorShape::is_valid -------------------------------------------
    let shape = CursorShape {
        width: 32,
        height: 32,
        hotspot_x: 16,
        hotspot_y: 16,
        rgba: Bytes::from(vec![0u8; 32 * 32 * 4]),
    };
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        black_box(shape.is_valid());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("cursor_shape_is_valid", iters, wall, cpu_us() - cpu0);

    // --- Error construction ----------------------------------------------
    let cpu0 = cpu_us();
    let t = Instant::now();
    for _ in 0..iters {
        let e = Error::Timeout;
        black_box(e.is_timeout());
    }
    let wall = t.elapsed().as_secs_f64();
    report_ops("error_timeout", iters, wall, cpu_us() - cpu0);

    // --- Final RSS / summary --------------------------------------------
    println!("rss_bytes: {}", rss_bytes());
    println!("iters: {}", iters);
    println!("frames: {}", frames);
}
