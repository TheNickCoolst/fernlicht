use std::sync::atomic::AtomicU64;
use std::sync::Mutex;
use std::time::Instant;

#[allow(dead_code)]
pub fn elapsed_sec(stats: &Stats) -> f64 {
    stats
        .start_time
        .lock()
        .unwrap()
        .map(|s| s.elapsed().as_secs_f64())
        .unwrap_or(0.0)
}

pub struct Stats {
    pub frames_decoded: AtomicU64,
    pub frames_present: AtomicU64,
    pub audio_frames: AtomicU64,
    pub input_events: AtomicU64,
    pub bytes_received: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub start_time: Mutex<Option<Instant>>,
}

impl Stats {
    pub fn new() -> Self {
        Self {
            frames_decoded: AtomicU64::new(0),
            frames_present: AtomicU64::new(0),
            audio_frames: AtomicU64::new(0),
            input_events: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            start_time: Mutex::new(Some(Instant::now())),
        }
    }
}
