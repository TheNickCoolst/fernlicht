//! Hot-path benchmark for `sr-audio`.
//! Run with: `cargo run --release --bench hotpaths -p sr-audio`

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use sr_audio::jitter::{JitterBuffer, JitterFrame};
use sr_audio::opus::{OpusDecoder, OpusEncoder};
use sr_core::{AudioConfig, AudioFrame};

fn time_iters(iters: u64, mut f: impl FnMut()) -> f64 {
    for _ in 0..200 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    iters as f64 / elapsed / 1e6
}

fn make_pcm_frame(config: &AudioConfig) -> AudioFrame {
    let samples = config.frames_per_chunk() * config.channels as usize;
    let mut bytes = Vec::with_capacity(samples * 2);
    // deterministic non-silence waveform
    for i in 0..samples {
        let v = ((i as i32 * 37) % 2000 - 1000) as i16;
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    AudioFrame::new(0, config.sample_rate, config.channels, Bytes::from(bytes))
}

fn main() {
    let config = AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
    };
    let frame = make_pcm_frame(&config);

    // --- Opus encode ---
    let mut enc = OpusEncoder::new(&config, 64_000).unwrap();
    let mops = time_iters(5_000, || {
        let r = enc.encode(black_box(&frame)).unwrap();
        black_box(r);
    });
    println!("opus_encode_20ms_stereo  {mops:8.3} Mops/s");

    // --- Opus encode_into ---
    let mut enc2 = OpusEncoder::new(&config, 64_000).unwrap();
    let mut out = vec![0u8; 4000];
    let mops = time_iters(5_000, || {
        let n = enc2.encode_into(black_box(&frame), &mut out).unwrap();
        black_box(n);
    });
    println!("opus_encode_into         {mops:8.3} Mops/s");

    // prepare a packet
    let mut enc3 = OpusEncoder::new(&config, 64_000).unwrap();
    let pkt = enc3.encode(&frame).unwrap().unwrap_or_else(|| vec![0u8; 3]);

    // --- Opus decode ---
    let mut dec = OpusDecoder::new(&config).unwrap();
    let mops = time_iters(10_000, || {
        let f = dec.decode(black_box(&pkt)).unwrap();
        black_box(f);
    });
    println!("opus_decode_20ms_stereo  {mops:8.3} Mops/s");

    // --- Jitter push/pop ---
    let mut jb = JitterBuffer::new(64, 4);
    let jf = JitterFrame {
        seq: 1,
        pts_us: 0,
        data: pkt.clone(),
    };
    let mops = time_iters(200_000, || {
        jb.push(JitterFrame {
            seq: 1,
            pts_us: 0,
            data: jf.data.clone(),
        })
        .unwrap();
        let out = jb.pop();
        black_box(out);
    });
    println!("jitter_push_pop          {mops:8.3} Mops/s");

    // --- Jitter push sequence (no duplicates) ---
    let mut jb2 = JitterBuffer::new(64, 8);
    let mut seq: u32 = 0;
    let mops = time_iters(100_000, || {
        jb2.push(JitterFrame {
            seq,
            pts_us: seq as u64 * 20_000,
            data: pkt.clone(),
        })
        .unwrap();
        seq = seq.wrapping_add(1);
        if jb2.len() > 10 {
            black_box(jb2.pop());
        }
    });
    println!("jitter_push_seq          {mops:8.3} Mops/s");
}
