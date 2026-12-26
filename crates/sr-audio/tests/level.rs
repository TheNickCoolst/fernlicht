//! What goes in loud has to come out loud.

use sr_audio::{AudioReceiver, OpusEncoder, PcmQueue};
use sr_core::{AudioConfig, AudioFrame};

/// Loudness (RMS) before and after encoder, receiver and queue, once the
/// first half second is over.
fn through(mut sample: impl FnMut(usize) -> [f32; 2], bitrate: i32) -> (f64, f64) {
    let config = AudioConfig::default();
    let per_chunk = config.frames_per_chunk();
    let mut encoder = OpusEncoder::new(&config, bitrate).unwrap();
    let queue = PcmQueue::default();
    let mut receiver = AudioReceiver::new(queue.clone()).unwrap();
    let (mut before, mut after) = (0.0f64, 0.0f64);
    for chunk in 0..200usize {
        let mut bytes = Vec::new();
        for i in 0..per_chunk {
            for v in sample(chunk * per_chunk + i) {
                let v = v as i16;
                bytes.extend(v.to_le_bytes());
                if chunk >= 50 {
                    before += f64::from(v).powi(2);
                }
            }
        }
        let frame = AudioFrame::new(chunk as u64 * 10_000, 48_000, 2, bytes.into());
        if let Some(packet) = encoder.encode(&frame).unwrap() {
            receiver.packet(chunk as u32, &packet);
        }
        let mut out = vec![0i16; queue.len()];
        queue.fill(&mut out);
        if chunk >= 50 {
            after += out.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        }
    }
    let count = (150 * per_chunk * 2) as f64;
    ((before / count).sqrt(), (after / count).sqrt())
}

fn tone(hz: f32, i: usize) -> f32 {
    (i as f32 / 48_000.0 * hz * std::f32::consts::TAU).sin()
}

#[test]
fn the_level_survives() {
    let mut seed = 1u32;
    let mut noise = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) as f32 / 32_768.0 - 1.0
    };
    let results = [
        ("tone", through(|i| [tone(440.0, i) * 12_000.0; 2], 128_000)),
        (
            "quiet tone",
            through(|i| [tone(440.0, i) * 400.0; 2], 128_000),
        ),
        (
            "left only",
            through(|i| [tone(440.0, i) * 12_000.0, 0.0], 128_000),
        ),
        (
            "chord",
            through(
                |i| {
                    let v = tone(110.0, i) + tone(554.0, i) + tone(2637.0, i);
                    [v * 5_000.0, v * 3_000.0]
                },
                128_000,
            ),
        ),
        (
            "noise",
            through(|_| [noise() * 9_000.0, noise() * 9_000.0], 128_000),
        ),
    ];
    for (name, (before, after)) in results {
        let db = 20.0 * (after / before).log10();
        println!("{name}: {before:.0} -> {after:.0} ({db:+.1} dB)");
        assert!(db.abs() < 3.0, "{name}: {before:.0} -> {after:.0}");
    }
}
