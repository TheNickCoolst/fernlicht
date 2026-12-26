//! Prints how loud the captured system sound is, twice a second.

use std::time::{Duration, Instant};

use sr_core::traits::AudioCapturer;
use sr_core::AudioConfig;

fn main() -> sr_core::Result<()> {
    let mut capturer = sr_audio::default_audio_capturer();
    capturer.start(&AudioConfig::default())?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let part = Instant::now();
        let (mut chunks, mut peak) = (0, 0);
        while part.elapsed() < Duration::from_millis(500) {
            if let Some(frame) = capturer.next_frame(Duration::from_millis(100))? {
                chunks += 1;
                let samples = frame.data.as_chunks::<2>().0.iter();
                let loudest = samples.map(|b| i16::from_le_bytes(*b).unsigned_abs());
                peak = peak.max(loudest.max().unwrap_or(0));
            }
        }
        println!("{chunks} chunks, peak {peak}");
    }
    capturer.stop()
}
