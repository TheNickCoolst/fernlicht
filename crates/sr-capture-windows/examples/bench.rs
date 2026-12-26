//! Benchmark the pure helpers of sr-capture-windows and report throughput
//! plus the process RSS/CPU. Runs on every supported host (no display needed).

use sr_capture_windows::DisplayInfo;
use sr_capture_windows::{
    classify_dxgi_error, coalesce_damage, cursor_normalized, damage_fraction, displays_changed,
    find_display, monochrome_cursor_to_rgba, normalize_dirty_rect,
    secure_desktop_capture_available, timeout_to_ms,
};
use sr_core::Rect;
use std::time::Duration;
use std::time::Instant;

fn main() {
    let iters: u64 = 1_000_000;

    let start = Instant::now();
    let mut hits = 0u64;
    for i in 0..iters {
        if normalize_dirty_rect((i % 97) as i32, (i % 53) as i32, 10, 10, 1920, 1080).is_some() {
            hits += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "normalize_dirty_rect: {} iters in {:.3}s -> {:.0} ops/s ({:.3} us/op, hits={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        elapsed.as_secs_f64() * 1e6 / iters as f64,
        hits
    );

    let rects: Vec<Rect> = (0..10)
        .map(|i| Rect::new(i * 10, i * 10, 100, 100))
        .collect();
    let start = Instant::now();
    let mut acc = 0.0f32;
    for _ in 0..iters {
        acc += damage_fraction(&rects, 1920, 1080);
    }
    let elapsed = start.elapsed();
    println!(
        "damage_fraction:       {} iters in {:.3}s -> {:.0} ops/s (acc={:.3})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        acc
    );

    // coalesce_damage with 8 overlapping rects.
    let many: Vec<Rect> = (0..8).map(|i| Rect::new(i * 5, i * 5, 20, 20)).collect();
    let start = Instant::now();
    let mut n = 0usize;
    for _ in 0..(iters / 10) {
        n += coalesce_damage(&many).len();
    }
    let elapsed = start.elapsed();
    println!(
        "coalesce_damage:       {} iters in {:.3}s -> {:.0} ops/s (out={})",
        iters / 10,
        elapsed.as_secs_f64(),
        (iters / 10) as f64 / elapsed.as_secs_f64(),
        n
    );

    // cursor_normalized
    let start = Instant::now();
    let mut c = 0u64;
    for i in 0..iters {
        if cursor_normalized((i % 1920) as i32, (i % 1080) as i32, 0, 0, 1920, 1080).is_some() {
            c += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "cursor_normalized:     {} iters in {:.3}s -> {:.0} ops/s (hits={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        c
    );

    // classify_dxgi_error
    let start = Instant::now();
    let mut kinds = 0u64;
    for i in 0..iters {
        let k = classify_dxgi_error((i as u32).wrapping_mul(0x9E3779B9));
        if matches!(k, sr_capture_windows::DxgiErrorKind::Unknown(_)) {
            kinds += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "classify_dxgi_error:   {} iters in {:.3}s -> {:.0} ops/s (unknown={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        kinds
    );

    // timeout_to_ms
    let start = Instant::now();
    let mut acc_ms = 0u64;
    for i in 0..iters {
        acc_ms += timeout_to_ms(Duration::from_millis(i % 1000)) as u64;
    }
    let elapsed = start.elapsed();
    println!(
        "timeout_to_ms:         {} iters in {:.3}s -> {:.0} ops/s (acc={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        acc_ms
    );

    // displays_changed
    let old: Vec<DisplayInfo> = (0..4)
        .map(|i| DisplayInfo {
            id: i,
            name: format!("d{i}"),
            x: i as i32 * 100,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            is_primary: i == 0,
            hdr: false,
        })
        .collect();
    let new = old.clone();
    let start = Instant::now();
    let mut dc = 0u64;
    for _ in 0..iters {
        if displays_changed(&old, &new) {
            dc += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "displays_changed:  {} iters in {:.3}s -> {:.0} ops/s (changes={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        dc
    );

    // find_display
    let start = Instant::now();
    let mut fd = 0u64;
    for i in 0..iters {
        if find_display(&old, (i % 4) as u32).is_some() {
            fd += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "find_display:      {} iters in {:.3}s -> {:.0} ops/s (hits={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        fd
    );

    // secure_desktop_capture_available
    let start = Instant::now();
    let mut sd = 0u64;
    for i in 0..iters {
        if secure_desktop_capture_available(i % 2 == 0, i % 3 == 0) {
            sd += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "secure_desktop:    {} iters in {:.3}s -> {:.0} ops/s (avail={})",
        iters,
        elapsed.as_secs_f64(),
        iters as f64 / elapsed.as_secs_f64(),
        sd
    );

    // monochrome_cursor_to_rgba (16x16)
    let mono_buf = vec![0u8; 4 * 16 * 2];
    let start = Instant::now();
    let mut mc = 0u64;
    for _ in 0..(iters / 10) {
        if monochrome_cursor_to_rgba(&mono_buf, 16, 16, 4).is_some() {
            mc += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "monochrome_cursor: {} iters in {:.3}s -> {:.0} ops/s (ok={})",
        iters / 10,
        elapsed.as_secs_f64(),
        (iters / 10) as f64 / elapsed.as_secs_f64(),
        mc
    );

    let pid = std::process::id();
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .args(["-o", "rss=,%cpu=", "-p", &pid.to_string()])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            println!("self pid={} ps(rss_kib,cpu%): {}", pid, s.trim());
        }
    }
    #[cfg(windows)]
    {
        println!("self pid={} (CPU/RSS: use scripts/measure.sh <pid>)", pid);
    }
}
