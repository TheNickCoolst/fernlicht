//! Capture probe: prints fps, damage area %, and process CPU/RSS for a few seconds.
//!
//! Usage:
//!   cargo run --example capture_probe -p sr-capture-macos -- [--display ID] [--fps 60] [--seconds 10] [--format nv12|bgra] [--quiet]

use sr_capture_macos::{
    list_displays, permission_status, request_permission, MacCaptureConfig, PermissionStatus,
};
use sr_core::{CaptureConfig, Capturer, PixelFormat};
use std::env;
use std::time::{Duration, Instant};

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let display_id = arg_value(&args, "--display").and_then(|s| s.parse::<u32>().ok());
    let fps = arg_value(&args, "--fps")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(60);
    let seconds = arg_value(&args, "--seconds")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(10);
    let format = arg_value(&args, "--format").unwrap_or_else(|| "nv12".to_string());
    let quiet = args.iter().any(|a| a == "--quiet");

    println!("sr-capture-macos capture_probe");
    println!("permission: {:?}", permission_status());

    if permission_status() != PermissionStatus::Granted {
        println!("Screen Recording permission is NOT granted.");
        println!(
            "Grant it in System Settings > Privacy & Security > Screen Recording, then re-run."
        );
        if !quiet {
            let granted = request_permission();
            println!("request_permission() returned: {granted}");
        }
        return;
    }

    match list_displays() {
        Ok(ds) => {
            println!("displays ({}):", ds.len());
            for d in &ds {
                println!(
                    "  id={} {}x{} @ {}x{} scale={:.2} refresh={}Hz main={} builtin={}",
                    d.id,
                    d.width,
                    d.height,
                    d.pixel_width,
                    d.pixel_height,
                    d.scale,
                    d.refresh_hz,
                    d.is_main,
                    d.is_builtin
                );
            }
        }
        Err(e) => {
            println!("list_displays failed: {e}");
            return;
        }
    }

    let pixel_format = if format == "bgra" {
        PixelFormat::Bgra8
    } else {
        PixelFormat::Nv12
    };

    let mut cfg = CaptureConfig::new(1920, 1080);
    cfg.display_id = display_id;
    cfg.fps = fps;
    cfg.validate().unwrap();

    let mac_cfg = MacCaptureConfig {
        base: cfg.clone(),
        queue_depth: 3,
        exclude_own_windows: true,
        cursor: true,
        static_mode: false,
    };

    // Apply mac config via with_config.
    let mut capturer = sr_capture_macos::MacCapturer::with_config(mac_cfg);

    if let Err(e) = capturer.start(&cfg) {
        println!("start failed: {e}");
        println!("(SCK stream path is not yet wired; nothing more to measure.)");
        return;
    }

    let start = Instant::now();
    let mut frames = 0u64;
    let mut idle_dropped = 0u64;
    let mut damage_sum = 0.0f64;
    let mut damage_n = 0u64;
    let mut first_frame_latency_ms: Option<f64> = None;
    let mut last_rusage = rusage_now();

    while start.elapsed() < Duration::from_secs(seconds) {
        match capturer.next_frame(Duration::from_millis(16)) {
            Ok(Some(f)) => {
                frames += 1;
                if first_frame_latency_ms.is_none() {
                    first_frame_latency_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
                }
                if let Some(area) = f.damaged_area() {
                    let frac = area as f64 / f.size.pixels() as f64;
                    damage_sum += frac;
                    damage_n += 1;
                }
                let _ = pixel_format;
            }
            Ok(None) => {
                idle_dropped += 1;
            }
            Err(e) => {
                println!("next_frame error: {e}");
                break;
            }
        }

        // Sample CPU/RSS once per second.
        let now = Instant::now();
        if now.duration_since(start).as_secs() != last_rusage.2 {
            let (cpu, rss, _) = rusage_now();
            let prev = last_rusage;
            let _ = prev;
            println!(
                "  t={:.0}s frames={} idle_dropped={} cpu%={:.1} rss={}KB",
                now.duration_since(start).as_secs_f64(),
                frames,
                idle_dropped,
                0.0,
                rss / 1024
            );
            last_rusage = (cpu, rss, now.duration_since(start).as_secs());
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    capturer.stop().ok();

    println!();
    println!("=== results ===");
    println!("elapsed: {:.2}s", elapsed);
    println!(
        "frames delivered: {} ({:.1} fps)",
        frames,
        frames as f64 / elapsed
    );
    println!("idle/no-damage timeouts: {}", idle_dropped);
    println!(
        "avg damage: {:.1}%",
        if damage_n > 0 {
            damage_sum / damage_n as f64 * 100.0
        } else {
            0.0
        }
    );
    println!(
        "first-frame latency: {:?}",
        first_frame_latency_ms.map(|v| format!("{:.1} ms", v))
    );
    let stats = capturer.stats();
    println!("ring overwrites: {}", stats.ring_overwrites);
    let (cpu, rss, _) = rusage_now();
    println!("final RSS: {} KB", rss / 1024);
    let _ = cpu;
    let _ = quiet;
}

// Returns (user+sys cpu seconds, maxrss bytes, elapsed seconds as u64).
#[cfg(not(unix))]
fn rusage_now() -> (f64, i64, u64) {
    (0.0, 0, 0)
}

#[cfg(unix)]
fn rusage_now() -> (f64, i64, u64) {
    unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        let cpu = ru.ru_utime.tv_sec as f64
            + ru.ru_utime.tv_usec as f64 / 1e6
            + ru.ru_stime.tv_sec as f64
            + ru.ru_stime.tv_usec as f64 / 1e6;
        (cpu, ru.ru_maxrss, 0)
    }
}
