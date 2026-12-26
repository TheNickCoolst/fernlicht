//! Standalone timing probe for `sr-client` hot paths.
//! Run with: `cargo run --example hotpaths_probe --release`

use std::time::Instant;

fn jitter_push_pop_probe() {
    let frames: Vec<Vec<u8>> = (0..50).map(|i| vec![i as u8; 1920]).collect();
    let buf = sr_audio::JitterBuffer::new(50, 6);
    let start = Instant::now();
    let mut buf = buf;
    for f in &frames {
        let _ = buf.push(sr_audio::JitterFrame {
            seq: 0,
            pts_us: 0,
            data: f.clone(),
        });
    }
    for _ in 0..frames.len() {
        let _ = buf.pop();
    }
    println!("jitter_push_pop: {} us", start.elapsed().as_micros());
}

fn sleep_probe() {
    let start = Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(4));
    println!("sleep_4ms: {} us", start.elapsed().as_micros());
}

fn jitter_capacity_sweep() {
    let mut total = 0u128;
    for cap in [8, 16, 32, 64, 128] {
        let frames: Vec<Vec<u8>> = (0..cap).map(|i| vec![i as u8; 1920]).collect();
        let buf = sr_audio::JitterBuffer::new(cap, cap / 4);
        let start = Instant::now();
        let mut buf = buf;
        for f in &frames {
            let _ = buf.push(sr_audio::JitterFrame {
                seq: 0,
                pts_us: 0,
                data: f.clone(),
            });
        }
        for _ in 0..frames.len() {
            let _ = buf.pop();
        }
        total += start.elapsed().as_micros();
    }
    println!("jitter_sweep_5: {} us total", total);
}

fn main() {
    jitter_push_pop_probe();
    sleep_probe();
    jitter_capacity_sweep();
}
