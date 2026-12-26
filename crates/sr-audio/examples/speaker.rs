//! Plays a quiet tone on the default device and shows whether it is taken.
//! `cargo run -p sr-audio --example speaker -- <amplitude 0..32767> <seconds>`

use std::time::{Duration, Instant};

use sr_audio::{PcmQueue, Speaker};

fn main() -> sr_core::Result<()> {
    let number = |i: usize, default: f32| {
        let text = std::env::args().nth(i);
        text.and_then(|a| a.parse().ok()).unwrap_or(default)
    };
    let (amplitude, seconds) = (number(1, 300.0), number(2, 2.0));
    let queue = PcmQueue::default();
    let mut speaker = Speaker::open(queue.clone())?;
    let start = Instant::now();
    let mut pushed = 0usize;
    while start.elapsed().as_secs_f32() < seconds {
        // 10 ms at a time, as they come from the network.
        while pushed < (start.elapsed().as_secs_f32() * 100.0) as usize {
            let samples: Vec<i16> = (0..960)
                .map(|i| {
                    let t = (pushed * 480 + i / 2) as f32 / 48_000.0;
                    ((t * 440.0 * std::f32::consts::TAU).sin() * amplitude) as i16
                })
                .collect();
            queue.push(samples.into_iter());
            pushed += 1;
        }
        speaker.check();
        std::thread::sleep(Duration::from_millis(5));
    }
    let taken = pushed * 960 - queue.len();
    println!(
        "pushed {} ms, played {} ms, waiting {} ms",
        pushed * 10,
        taken / 96,
        queue.len() / 96
    );
    Ok(())
}
