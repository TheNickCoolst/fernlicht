//! Capture probe: list backend, capture frames for a short time and report
//! throughput, latency, CPU and RSS. Pure helpers are benchmarked on every host.

use sr_core::Rect;
use std::time::Instant;

fn rss_cpu() -> String {
    let pid = std::process::id();
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .args(["-o", "rss=,%cpu=", "-p", &pid.to_string()])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            return format!("pid={} ps(rss_kib,cpu%): {}", pid, s.trim());
        }
    }
    format!("pid={} (CPU/RSS unavailable)", pid)
}

fn bench_helpers() {
    let iters: u64 = 1_000_000;
    let rects: Vec<Rect> = (0..10)
        .map(|i| Rect::new(i * 10, i * 10, 100, 100))
        .collect();
    let bounds = Rect::new(0, 0, 1920, 1080);

    let start = Instant::now();
    let mut acc = 0usize;
    for i in 0..iters {
        acc += sr_capture_linux::damage::sanitize(&rects, &bounds).len();
        let _ =
            sr_capture_linux::cursor::normalize((i % 1920) as i32, (i % 1080) as i32, 1920, 1080);
    }
    let elapsed = start.elapsed();
    println!(
        "helpers: {} iters in {:.3}s -> {:.0} ops/s (sanitize hits={})",
        iters * 2,
        elapsed.as_secs_f64(),
        (iters * 2) as f64 / elapsed.as_secs_f64(),
        acc
    );
}

fn main() {
    bench_helpers();
    println!("{}", rss_cpu());

    #[cfg(target_os = "linux")]
    {
        use sr_core::CaptureConfig;
        use std::time::Duration;

        #[cfg(target_os = "linux")]
        fn cpu_ticks() -> Option<(u64, u64)> {
            let s = std::fs::read_to_string("/proc/self/stat").ok()?;
            let i = s.rfind(')')?;
            let rest: Vec<&str> = s[i + 1..].split_whitespace().collect();
            let utime: u64 = rest.get(11)?.parse().ok()?;
            let stime: u64 = rest.get(12)?.parse().ok()?;
            Some((utime, stime))
        }

        #[cfg(target_os = "linux")]
        fn clk_tck() -> u64 {
            std::process::Command::new("getconf")
                .arg("CLK_TCK")
                .output()
                .ok()
                .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
                .unwrap_or(100)
        }
        use sr_core::Capturer;
        use std::env;

        let seconds: u64 = env::var("CAPTURE_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2);
        let timeout_ms: u64 = env::var("CAPTURE_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(100);

        let mut capturer = sr_capture_linux::default_capturer();
        println!("backend: {:?}", capturer.backend_kind());
        println!(
            "pipewire_available: {}",
            sr_capture_linux::pipewire::is_available()
        );
        let caps = capturer.caps();
        println!(
            "caps: zero_copy={} damage={} cursor={} formats={:?}",
            caps.zero_copy, caps.damage, caps.cursor, caps.formats
        );

        let cfg = CaptureConfig::default();
        if let Err(e) = capturer.start(&cfg) {
            eprintln!("start failed: {e}");
            return;
        }

        let start_loop = Instant::now();
        let cpu_start = cpu_ticks();
        let deadline = start_loop + Duration::from_secs(seconds);
        let mut frames = 0u64;
        let mut call_us_sum = 0u64;
        let mut min_interval_us = u64::MAX;
        let mut max_interval_us = 0u64;
        let mut last_frame_at: Option<Instant> = None;
        let mut last_pts = 0u64;
        let mut errors = 0u64;

        while Instant::now() < deadline {
            let t0 = Instant::now();
            match capturer.next_frame(Duration::from_millis(timeout_ms)) {
                Ok(Some(f)) => {
                    let dt = t0.elapsed().as_micros() as u64;
                    call_us_sum += dt;
                    let now = Instant::now();
                    if let Some(prev) = last_frame_at {
                        let iv = now.duration_since(prev).as_micros() as u64;
                        min_interval_us = min_interval_us.min(iv);
                        max_interval_us = max_interval_us.max(iv);
                    }
                    last_frame_at = Some(now);
                    frames += 1;
                    last_pts = f.pts_us;
                }
                Ok(None) => {}
                Err(e) => {
                    errors += 1;
                    eprintln!("capture error: {e}");
                    if errors > 10 {
                        break;
                    }
                }
            }
        }

        let _ = capturer.stop();
        let elapsed_s = start_loop.elapsed().as_secs_f64().max(0.001);
        let cpu_end = cpu_ticks();
        if let (Some((u0, s0)), Some((u1, s1))) = (cpu_start, cpu_end) {
            let ticks = (u1 + s1).saturating_sub(u0 + s0);
            let cpu_pct = ticks as f64 / clk_tck() as f64 / elapsed_s * 100.0;
            println!(
                "idle_cpu_percent={:.2}% (process CPU over capture window)",
                cpu_pct
            );
        }
        println!(
            "capture: frames={} elapsed={:.3}s throughput={:.2} fps avg_call={:.2} ms min_interval={:.2} ms max_interval={:.2} ms last_pts={}us errors={}",
            frames,
            elapsed_s,
            frames as f64 / elapsed_s,
            if frames == 0 { 0.0 } else { call_us_sum as f64 / frames as f64 / 1000.0 },
            if min_interval_us == u64::MAX { 0.0 } else { min_interval_us as f64 / 1000.0 },
            max_interval_us as f64 / 1000.0,
            last_pts,
            errors
        );
    }

    #[cfg(not(target_os = "linux"))]
    {
        println!("sr-capture-linux probe requires Linux");
    }

    println!("{}", rss_cpu());
}
