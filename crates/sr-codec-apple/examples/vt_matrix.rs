//! Matrix benchmark: encode + decode H.264 and HEVC at several resolutions.
//!
//! Runs the same synthetic NV12 pattern through VideoToolbox for each
//! (codec, resolution) pair and prints a one-line summary per cell so the
//! results can be compared at a glance and pasted into the module doc.
//!
//! Usage:
//!   cargo run --release -p sr-codec-apple --example vt_matrix
//!   cargo run --release -p sr-codec-apple --example vt_matrix -- --frames 30

use std::time::{Duration, Instant};

use bytes::Bytes;
use sr_codec_apple::{default_decoder, default_encoder};
use sr_core::{CapturedFrame, Codec, CpuFrame, NativeSurface, PixelFormat, Plane, Resolution};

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

fn make_nv12(width: u32, height: u32, t: u32) -> CpuFrame {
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

fn run_one(codec: Codec, width: u32, height: u32, frames: u32, fps: u32) -> String {
    let mut encoder = default_encoder();
    let mut decoder = default_decoder();
    let mut enc_cfg = sr_core::EncoderConfig::new(codec, width, height, fps, 8000);
    enc_cfg.pixel_format = PixelFormat::Nv12;
    let mut dec_cfg = sr_core::DecoderConfig::new(codec, width, height, fps);
    dec_cfg.pixel_format = PixelFormat::Nv12;
    encoder.configure(&enc_cfg).unwrap();
    decoder.configure(&dec_cfg).unwrap();

    let rss_before = rss_kb();
    let wall_start = Instant::now();
    let mut enc_sum = Duration::ZERO;
    let mut dec_sum = Duration::ZERO;
    let mut enc_n = 0u32;
    let mut dec_n = 0u32;
    let mut bytes = 0usize;
    let mut keyframes = 0u32;
    let mut decoded = 0u32;
    let mut dropped = 0u32;

    for i in 0..frames {
        let cpu = make_nv12(width, height, i);
        let surface = NativeSurface::Cpu(cpu);
        let frame = CapturedFrame::new(
            i as u64 * 1_000_000 / fps as u64,
            Resolution::new(width, height),
            PixelFormat::Nv12,
            surface,
        );

        let t0 = Instant::now();
        let encoded = match encoder.encode(&frame, i == 0) {
            Ok(Some(e)) => e,
            Ok(None) => {
                dropped += 1;
                continue;
            }
            Err(e) => {
                return format!("{codec:?} {width}x{height}: encode error {e}");
            }
        };
        enc_sum += t0.elapsed();
        enc_n += 1;
        bytes += encoded.data.len();
        if encoded.keyframe {
            keyframes += 1;
        }

        let t1 = Instant::now();
        match decoder.decode(&encoded.data, encoded.pts_us) {
            Ok(Some(_)) => {
                dec_sum += t1.elapsed();
                dec_n += 1;
                decoded += 1;
            }
            Ok(None) => {}
            Err(e) => {
                return format!("{codec:?} {width}x{height}: decode error {e}");
            }
        }
    }
    let wall = wall_start.elapsed();
    let rss_after = rss_kb();
    let enc_avg = if enc_n > 0 {
        enc_sum.as_secs_f64() * 1000.0 / enc_n as f64
    } else {
        0.0
    };
    let dec_avg = if dec_n > 0 {
        dec_sum.as_secs_f64() * 1000.0 / dec_n as f64
    } else {
        0.0
    };
    let mbps = if wall.as_secs_f64() > 0.0 {
        bytes as f64 * 8.0 / wall.as_secs_f64() / 1e6
    } else {
        0.0
    };
    drop(encoder);
    drop(decoder);

    format!(
        "{:<4} {:>4}x{:<4}  enc {:6.2} ms  dec {:6.2} ms  kf {:2}  dec {}/{}  drop {:2}  {:.1} Mbit/s  RSS {:+} KB",
        codec,
        width,
        height,
        enc_avg,
        dec_avg,
        keyframes,
        decoded,
        frames,
        dropped,
        mbps,
        rss_after as i64 - rss_before as i64
    )
}

fn main() {
    if !sr_codec_apple::is_supported() {
        println!("sr-codec-apple: VideoToolbox is only available on macOS");
        return;
    }

    let mut frames = 60u32;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--frames" {
            frames = it.next().unwrap_or_default().parse().unwrap_or(frames);
        }
    }

    println!("vt_matrix: frames={frames} (paced by encoder)");
    println!("codec  res        encode      decode     kf  decoded     drop  throughput   RSS");
    for (codec, (w, h)) in [
        (Codec::H264, (640u32, 360u32)),
        (Codec::H264, (1280, 720)),
        (Codec::H264, (1920, 1080)),
        (Codec::Hevc, (640, 360)),
        (Codec::Hevc, (1280, 720)),
        (Codec::Hevc, (1920, 1080)),
    ] {
        println!("{}", run_one(codec, w, h, frames, 30));
    }
}
