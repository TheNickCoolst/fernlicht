//! Synthetic NV12/BGRA/P010 pattern -> VideoToolbox encode -> VideoToolbox decode.
//!
//! Prints per-frame encode / decode latency (average, p50, p99, max), throughput,
//! process CPU time and RSS, and checks that every decoded frame has the configured
//! size. Frames are paced to the configured fps by default so the hardware encoder
//! does not drop frames; pass `--no-pace` to measure raw throughput.
//!
//! Usage:
//!   cargo run --release -p sr-codec-apple --example vt_roundtrip
//!   cargo run --release -p sr-codec-apple --example vt_roundtrip -- \
//!       --codec hevc --width 1920 --height 1080 --frames 120 --fps 60
//!   cargo run --release -p sr-codec-apple --example vt_roundtrip -- --bgra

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
    frames: u32,
    fps: u32,
    bitrate_kbps: u32,
    format: PixelFormat,
    force_keyframe_every: u32,
    pace: bool,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames: 120,
            fps: 60,
            bitrate_kbps: 12_000,
            format: PixelFormat::Nv12,
            force_keyframe_every: 0,
            pace: true,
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
            "--frames" => a.frames = need("--frames")?.parse().map_err(|_| "bad frames")?,
            "--fps" => a.fps = need("--fps")?.parse().map_err(|_| "bad fps")?,
            "--bitrate" => {
                a.bitrate_kbps = need("--bitrate")?.parse().map_err(|_| "bad bitrate")?
            }
            "--keyframe-every" => {
                a.force_keyframe_every = need("--keyframe-every")?
                    .parse()
                    .map_err(|_| "bad number")?
            }
            "--bgra" => a.format = PixelFormat::Bgra8,
            "--p010" => a.format = PixelFormat::P010,
            "--no-pace" => a.pace = false,
            "--help" | "-h" => {
                println!(
                    "vt_roundtrip [--codec h264|hevc] [--width N] [--height N] [--frames N] \
                     [--fps N] [--bitrate kbps] [--keyframe-every N] [--bgra|--p010] [--no-pace]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn make_frame(format: PixelFormat, width: u32, height: u32, t: u32) -> CpuFrame {
    let mut frame = CpuFrame::zeroed(format, width, height);
    let w = width as usize;
    let h = height as usize;
    match format {
        PixelFormat::Nv12 => {
            let mut y = vec![0u8; w * h];
            for row in 0..h {
                for x in 0..w {
                    y[row * w + x] = (((x + t as usize * 7) * 255 / w.max(1)) as u8)
                        .wrapping_add((row * 3) as u8);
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
        }
        PixelFormat::Bgra8 => {
            let mut p = vec![0u8; w * 4 * h];
            for row in 0..h {
                for x in 0..w {
                    let i = row * w * 4 + x * 4;
                    p[i] = (x + t as usize) as u8;
                    p[i + 1] = (row + t as usize * 2) as u8;
                    p[i + 2] = ((x ^ row) + t as usize) as u8;
                    p[i + 3] = 255;
                }
            }
            frame.planes[0] = Plane::new(Bytes::from(p), w * 4);
        }
        PixelFormat::P010 => {
            let mut y = vec![0u8; w * 2 * h];
            for row in 0..h {
                for x in 0..w {
                    let v = (((((x + t as usize) * 1023) / w.max(1)) as u16) & 0x3FF) << 6;
                    let le = v.to_le_bytes();
                    let i = row * w * 2 + x * 2;
                    y[i] = le[0];
                    y[i + 1] = le[1];
                }
            }
            let ch = h / 2;
            let mut uv = vec![0u8; w * 2 * ch];
            for row in 0..ch {
                for x in 0..w {
                    let v = (((x * 3 + row * 5 + t as usize) & 1023) as u16) << 6;
                    let le = v.to_le_bytes();
                    let i = row * w * 2 + x * 2;
                    uv[i] = le[0];
                    uv[i + 1] = le[1];
                }
            }
            frame.planes[0] = Plane::new(Bytes::from(y), w * 2);
            frame.planes[1] = Plane::new(Bytes::from(uv), w * 2);
        }
    }
    frame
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
    enc_cfg.pixel_format = args.format;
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

    let mut enc_times = Vec::with_capacity(args.frames as usize);
    let mut dec_times = Vec::with_capacity(args.frames as usize);
    let mut encoded_bytes = 0usize;
    let mut keyframes = 0u32;
    let mut decoded_count = 0u32;
    let mut dropped = 0u32;
    let mut bad_size = 0u32;

    let rss_before = rss_kb();
    let cpu_start = cpu_seconds();
    let wall_start = Instant::now();
    let frame_period = Duration::from_secs_f64(1.0 / args.fps.max(1) as f64);

    for i in 0..args.frames {
        let loop_start = Instant::now();
        let cpu_frame = make_frame(args.format, args.width, args.height, i);
        let surface = NativeSurface::Cpu(cpu_frame);
        let frame = CapturedFrame::new(
            i as u64 * 1_000_000 / args.fps as u64,
            Resolution::new(args.width, args.height),
            args.format,
            surface,
        );
        let force = args.force_keyframe_every > 0 && i > 0 && i % args.force_keyframe_every == 0;

        let t0 = Instant::now();
        let encoded = match encoder.encode(&frame, force) {
            Ok(Some(e)) => e,
            Ok(None) => {
                dropped += 1;
                // Pace and continue.
                if args.pace {
                    let elapsed = loop_start.elapsed();
                    if elapsed < frame_period {
                        thread::sleep(frame_period - elapsed);
                    }
                }
                continue;
            }
            Err(e) => {
                eprintln!("frame {i}: encode failed: {e}");
                std::process::exit(1);
            }
        };
        enc_times.push(t0.elapsed());
        encoded_bytes += encoded.data.len();
        if encoded.keyframe {
            keyframes += 1;
        }

        let t1 = Instant::now();
        match decoder.decode(&encoded.data, encoded.pts_us) {
            Ok(Some(d)) => {
                dec_times.push(t1.elapsed());
                decoded_count += 1;
                if d.size != Resolution::new(args.width, args.height) {
                    bad_size += 1;
                    if bad_size <= 3 {
                        eprintln!(
                            "frame {i}: decoded size {} != {}x{}",
                            d.size, args.width, args.height
                        );
                    }
                }
            }
            Ok(None) => {
                eprintln!("frame {i}: decoder buffered input without output");
            }
            Err(e) => {
                eprintln!("frame {i}: decode failed: {e}");
                std::process::exit(1);
            }
        }

        if args.pace {
            let elapsed = loop_start.elapsed();
            if elapsed < frame_period {
                thread::sleep(frame_period - elapsed);
            }
        }
    }
    let wall_elapsed = wall_start.elapsed();
    let cpu_elapsed = cpu_seconds() - cpu_start;
    let rss_after = rss_kb();

    // Live control changes (no rebuild) to exercise the setters.
    let _ = encoder.set_bitrate(args.bitrate_kbps.saturating_mul(3) / 4);
    let _ = encoder.set_fps(args.fps.min(30));
    let _ = encoder.flush();
    let _ = decoder.flush();

    // Idle measurement: tear down work and sleep; CPU should be ~0%.
    drop(encoder);
    drop(decoder);
    let idle_cpu_start = cpu_seconds();
    let idle_wall_start = Instant::now();
    thread::sleep(Duration::from_secs(1));
    let idle_cpu = cpu_seconds() - idle_cpu_start;
    let idle_wall = idle_wall_start.elapsed().as_secs_f64();

    fn stats(name: &str, mut v: Vec<Duration>) {
        if v.is_empty() {
            println!("{name}: no samples");
            return;
        }
        v.sort();
        let avg = v.iter().map(|d| d.as_secs_f64()).sum::<f64>() / v.len() as f64;
        let p50 = v[v.len() / 2].as_secs_f64();
        let p99 = v[(v.len() * 99 / 100).min(v.len() - 1)].as_secs_f64();
        let max = v[v.len() - 1].as_secs_f64();
        println!(
            "{name}: avg {:.2} ms  p50 {:.2} ms  p99 {:.2} ms  max {:.2} ms",
            avg * 1e3,
            p50 * 1e3,
            p99 * 1e3,
            max * 1e3
        );
    }

    println!(
        "codec={} size={}x{} format={} frames={} fps={} bitrate={} kbps pace={}",
        args.codec,
        args.width,
        args.height,
        args.format.as_str(),
        args.frames,
        args.fps,
        args.bitrate_kbps,
        args.pace
    );
    println!(
        "encoded {} bytes ({:.0} kbps avg), keyframes {}, decoded {}/{}, dropped {}",
        encoded_bytes,
        if wall_elapsed.as_secs_f64() > 0.0 {
            encoded_bytes as f64 * 8.0 / wall_elapsed.as_secs_f64() / 1000.0
        } else {
            0.0
        },
        keyframes,
        decoded_count,
        args.frames,
        dropped
    );
    stats("encode", enc_times);
    stats("decode", dec_times);
    println!(
        "wall {:.2} s, cpu {:.2} s ({:.1}% of one core), fps {:.1}, throughput {:.1} Mbit/s",
        wall_elapsed.as_secs_f64(),
        cpu_elapsed,
        if wall_elapsed.as_secs_f64() > 0.0 {
            cpu_elapsed / wall_elapsed.as_secs_f64() * 100.0
        } else {
            0.0
        },
        decoded_count as f64 / wall_elapsed.as_secs_f64(),
        if wall_elapsed.as_secs_f64() > 0.0 {
            encoded_bytes as f64 * 8.0 / wall_elapsed.as_secs_f64() / 1e6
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
    println!(
        "idle: wall {:.2} s, cpu {:.3} s ({:.2}% of one core) -- sessions torn down",
        idle_wall,
        idle_cpu,
        if idle_wall > 0.0 {
            idle_cpu / idle_wall * 100.0
        } else {
            0.0
        }
    );

    if bad_size > 0 || decoded_count == 0 {
        eprintln!(
            "FAILED: bad_size={bad_size}, decoded={decoded_count}/{}",
            args.frames
        );
        std::process::exit(1);
    }
}
