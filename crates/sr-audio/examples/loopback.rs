//! Synthetic PCM -> Opus encode -> jitter buffer -> Opus decode -> playback.
//!
//! Prints per-frame encode/decode latency and throughput. Does not require a
//! capture device; audio is a sine wave. Playback is attempted on the default
//! output device and skipped if none is available.
//!
//! Usage:
//!   cargo run -p sr-audio --example loopback
//!   cargo run -p sr-audio --example loopback -- --frames 200 --frame-ms 10

use std::time::Instant;

use bytes::Bytes;
use sr_audio::{default_audio_player, JitterBuffer, JitterFrame, OpusDecoder, OpusEncoder};
use sr_core::{AudioConfig, AudioFrame, AudioPlayer};

struct Args {
    frames: u32,
    frame_ms: u8,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            frames: 100,
            frame_ms: 10,
        }
    }
}

fn parse_args() -> Args {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--frames" => {
                if let Some(v) = it.next() {
                    a.frames = v.parse().unwrap_or(a.frames);
                }
            }
            "--frame-ms" => {
                if let Some(v) = it.next() {
                    a.frame_ms = v.parse().unwrap_or(a.frame_ms);
                }
            }
            _ => {}
        }
    }
    a
}

fn main() {
    let args = parse_args();
    let config = AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: args.frame_ms,
    };
    config.validate().expect("invalid audio config");

    let mut encoder = OpusEncoder::new(&config, 64_000).expect("encoder");
    let mut decoder = OpusDecoder::new(&config).expect("decoder");
    let mut jitter = JitterBuffer::new(50, 5);

    let mut player = default_audio_player();
    let playback_ok = player.start(&config).is_ok();

    let fpc = config.frames_per_chunk();
    let channels = config.channels as usize;
    let mut enc_us = Vec::with_capacity(args.frames as usize);
    let mut dec_us = Vec::with_capacity(args.frames as usize);
    let start = Instant::now();

    for i in 0..args.frames {
        // Generate a sine wave chunk.
        let mut pcm = Vec::with_capacity(fpc * channels);
        for n in 0..fpc {
            let t = (i as f64 * fpc as f64 + n as f64) / 48_000.0;
            let v = (t * 440.0 * 2.0 * std::f64::consts::PI).sin();
            let s = (v * 16000.0) as i16;
            for _ in 0..channels {
                pcm.push(s);
            }
        }
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(
            i as u64 * config.frame_ms as u64 * 1000,
            48_000,
            2,
            Bytes::from(bytes),
        );

        let t0 = Instant::now();
        let packet = match encoder.encode(&frame) {
            Ok(Some(p)) => p,
            Ok(None) => continue, // DTX
            Err(e) => {
                eprintln!("encode error: {e}");
                continue;
            }
        };
        enc_us.push(t0.elapsed().as_micros() as u64);

        let jf = JitterFrame {
            seq: i,
            pts_us: frame.pts_us,
            data: packet,
        };
        let _ = jitter.push(jf);

        // Drain one packet.
        if let Some(jf) = jitter.pop() {
            let t1 = Instant::now();
            match decoder.decode(&jf.data) {
                Ok(audio_frame) => {
                    dec_us.push(t1.elapsed().as_micros() as u64);
                    if playback_ok {
                        let _ = player.play(&audio_frame);
                    }
                }
                Err(e) => eprintln!("decode error: {e}"),
            }
        }
    }

    let elapsed = start.elapsed();
    let n = enc_us.len().max(1) as f64;
    let avg_enc = enc_us.iter().sum::<u64>() as f64 / n;
    let avg_dec = dec_us.iter().sum::<u64>() as f64 / dec_us.len().max(1) as f64;
    let fps = args.frames as f64 / elapsed.as_secs_f64().max(1e-9);
    let rss_kb = current_rss_kb();
    println!(
        "frames={} encode_avg_us={:.1} decode_avg_us={:.1} total_ms={:.1} fps={:.1} playback={} rss_kb={}",
        args.frames,
        avg_enc,
        avg_dec,
        elapsed.as_millis(),
        fps,
        playback_ok,
        rss_kb
    );
    let _ = player.stop();
}

fn current_rss_kb() -> u64 {
    // Best-effort, cross-platform-ish: use `ps` on Unix; 0 elsewhere.
    #[cfg(unix)]
    {
        use std::process::Command;
        let pid = std::process::id().to_string();
        if let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Ok(v) = s.trim().parse::<u64>() {
                    return v;
                }
            }
        }
    }
    0
}
