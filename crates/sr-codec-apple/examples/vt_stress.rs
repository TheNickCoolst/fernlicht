//! Sustained encode/decode stress test for `sr-codec-apple`.
//!
//! Runs the VideoToolbox round trip for a fixed wall-clock duration and prints
//! sustained throughput, per-frame latency percentiles, dropped-frame count,
//! CPU usage and RSS delta. Useful as a soak test and for catching thermal /
//! encoder-throttling regressions.
//!
//! Usage:
//!   cargo run --release -p sr-codec-apple --example vt_stress
//!   cargo run --release -p sr-codec-apple --example vt_stress -- \\
//!       --duration 10 --width 1920 --height 1080 --codec hevc

use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sr_codec_apple::{default_decoder, default_encoder};
use sr_core::{CapturedFrame, Codec, CpuFrame, NativeSurface, PixelFormat, Plane, Resolution};

#[cfg(unix)]
extern "C" {
    fn clock() -> i64;
}

#[cfg(unix)]
const CLOCKS_PER_SEC: f64 = 1_000_000.0;

#[cfg(unix)]
fn cpu_seconds() -> f64 {
    unsafe { clock() as f64 / CLOCKS_PER_SEC }
}

#[cfg(not(unix))]
fn cpu_seconds() -> f64 {
    0.0
}

fn rss_kb() -> u64 {
    let pid = std::process::id();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse()
            .unwrap_or(0),
        Err(_) => 0,
    }
}

struct Args {
    codec: Codec,
    width: u32,
    height: u32,
    duration_s: u64,
    fps: u32,
    bitrate_kbps: u32,
    force_keyframe_every: u32,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            duration_s: 5,
            fps: 60,
            bitrate_kbps: 8000,
            force_keyframe_every: 0,
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut need = |name: &str| it.next().ok_or_else(|| format!("missing value for {name}"));
        match arg.as_str() {
            "--codec" => {
                let v = need("--codec")?;
                a.codec = Codec::parse(&v).ok_or_else(|| format!("unknown codec {v}"))?;
            }
            "--width" => a.width = need("--width")?.parse().map_err(|_| "bad width")?,
            "--height" => a.height = need("--height")?.parse().map_err(|_| "bad height")?,
            "--duration" => {
                a.duration_s = need("--duration")?.parse().map_err(|_| "bad duration")?
            }
            "--fps" => a.fps = need("--fps")?.parse().map_err(|_| "bad fps")?,
            "--bitrate" => {
                a.bitrate_kbps = need("--bitrate")?.parse().map_err(|_| "bad bitrate")?
            }
            "--keyframe-every" => {
                a.force_keyframe_every = need("--keyframe-every")?
                    .parse()
                    .map_err(|_| "bad number")?
            }
            "--help" | "-h" => {
                println!(
                    "vt_stress [--codec h264|hevc] [--width N] [--height N] \\\n             [--duration S] [--fps N] [--bitrate kbps] [--keyframe-every N]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn make_frame(width: u32, height: u32, t: u32) -> CpuFrame {
    let mut frame = CpuFrame::zeroed(PixelFormat::Nv12, width, height);
    let w = width as usize;
    let h = height as usize;
    let mut y = vec![0u8; w * h];
    for row in 0..h {
        for x in 0..w {
            y[row * w + x] =
                (((x + t as usize * 7) * 255 / w.max(1)) as u8).wrapping_add((row * 3) as u8);
        }
    }
    let ch = h / 2;
    let mut uv = vec![0u8; w * ch];
    for row in 0..ch {
        for x in 0..w {
            uv[row * w + x] = ((x * 5 + row * 3 + t as usize) & 0xFF) as u8;
        }
    }
    frame.planes[0] = Plane::new(Bytes::from(y), w);
    frame.planes[1] = Plane::new(Bytes::from(uv), w);
    frame
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };

    if !sr_codec_apple::is_supported() {
        println!("sr-codec-apple: VideoToolbox is only available on macOS");
        return;
    }

    let mut encoder = default_encoder();
    let mut decoder = default_decoder();

    let mut enc_cfg = sr_core::EncoderConfig::new(
        args.codec,
        args.width,
        args.height,
        args.fps,
        args.bitrate_kbps,
    );
    enc_cfg.pixel_format = PixelFormat::Nv12;
    let mut dec_cfg = sr_core::DecoderConfig::new(args.codec, args.width, args.height, args.fps);
    dec_cfg.pixel_format = PixelFormat::Nv12;

    if let Err(e) = encoder.configure(&enc_cfg) {
        eprintln!("encoder configure failed: {e}");
        std::process::exit(1);
    }
    if let Err(e) = decoder.configure(&dec_cfg) {
        eprintln!("decoder configure failed: {e}");
        std::process::exit(1);
    }

    let rss_before = rss_kb();
    let cpu_start = cpu_seconds();
    let wall_start = Instant::now();
    let deadline = wall_start + Duration::from_secs(args.duration_s);

    let mut enc_times: Vec<f64> = Vec::with_capacity(1 << 16);
    let mut dec_times: Vec<f64> = Vec::with_capacity(1 << 16);
    let mut encoded_bytes = 0usize;
    let mut keyframes = 0u32;
    let mut decoded_count = 0u32;
    let mut dropped = 0u32;
    let mut bad_size = 0u32;
    let frame_interval = Duration::from_secs_f64(1.0 / args.fps as f64);
    let mut next_frame_time = wall_start;
    let mut frame_idx = 0u32;

    while Instant::now() < deadline {
        let cpu_frame = make_frame(args.width, args.height, frame_idx);
        let surface = NativeSurface::Cpu(cpu_frame);
        let frame = CapturedFrame::new(
            frame_idx as u64 * 1_000_000 / args.fps as u64,
            Resolution::new(args.width, args.height),
            PixelFormat::Nv12,
            surface,
        );
        let force = args.force_keyframe_every > 0
            && frame_idx > 0
            && frame_idx.is_multiple_of(args.force_keyframe_every);

        let t0 = Instant::now();
        let encoded = match encoder.encode(&frame, force) {
            Ok(Some(e)) => e,
            Ok(None) => {
                dropped += 1;
                frame_idx += 1;
                continue;
            }
            Err(e) => {
                eprintln!("frame {frame_idx}: encode failed: {e}");
                std::process::exit(1);
            }
        };
        enc_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        encoded_bytes += encoded.data.len();
        if encoded.keyframe {
            keyframes += 1;
        }

        let t1 = Instant::now();
        match decoder.decode(&encoded.data, encoded.pts_us) {
            Ok(Some(d)) => {
                dec_times.push(t1.elapsed().as_secs_f64() * 1000.0);
                decoded_count += 1;
                if d.size != Resolution::new(args.width, args.height) {
                    bad_size += 1;
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("frame {frame_idx}: decode failed: {e}");
                std::process::exit(1);
            }
        }

        frame_idx += 1;
        next_frame_time += frame_interval;
        let now = Instant::now();
        if next_frame_time > now {
            thread::sleep(next_frame_time - now);
        }
    }

    let wall_elapsed = wall_start.elapsed();
    let cpu_elapsed = cpu_seconds() - cpu_start;
    let rss_after = rss_kb();

    let _ = encoder.flush();
    let _ = decoder.flush();
    drop(encoder);
    drop(decoder);

    enc_times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    dec_times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let enc_avg = if !enc_times.is_empty() {
        enc_times.iter().sum::<f64>() / enc_times.len() as f64
    } else {
        0.0
    };
    let dec_avg = if !dec_times.is_empty() {
        dec_times.iter().sum::<f64>() / dec_times.len() as f64
    } else {
        0.0
    };

    println!(
        "codec={} size={}x{} duration={}s frames={} fps_target={}",
        args.codec, args.width, args.height, args.duration_s, frame_idx, args.fps
    );
    println!(
        "encoded {} bytes, keyframes {}, decoded {}/{}, dropped {}",
        encoded_bytes, keyframes, decoded_count, frame_idx, dropped
    );
    println!(
        "encode: avg {:.2} ms  p50 {:.2} ms  p99 {:.2} ms  max {:.2} ms",
        enc_avg,
        percentile(&enc_times, 0.50),
        percentile(&enc_times, 0.99),
        enc_times.last().copied().unwrap_or(0.0)
    );
    println!(
        "decode: avg {:.2} ms  p50 {:.2} ms  p99 {:.2} ms  max {:.2} ms",
        dec_avg,
        percentile(&dec_times, 0.50),
        percentile(&dec_times, 0.99),
        dec_times.last().copied().unwrap_or(0.0)
    );
    println!(
        "sustained {:.1} fps, wall {:.2} s, cpu {:.2} s ({:.1}% of one core)",
        decoded_count as f64 / wall_elapsed.as_secs_f64(),
        wall_elapsed.as_secs_f64(),
        cpu_elapsed,
        if wall_elapsed.as_secs_f64() > 0.0 {
            cpu_elapsed / wall_elapsed.as_secs_f64() * 100.0
        } else {
            0.0
        }
    );
    println!(
        "RSS: before {} KB, after {} KB (delta {:+} KB)",
        rss_before,
        rss_after,
        rss_after as i64 - rss_before as i64
    );

    if bad_size > 0 || decoded_count == 0 {
        eprintln!("FAILED: bad_size={bad_size}, decoded={decoded_count}");
        std::process::exit(1);
    }
}
