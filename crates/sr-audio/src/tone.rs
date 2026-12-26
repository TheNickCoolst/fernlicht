//! A test tone instead of what the computer plays.

use std::time::{Duration, Instant};

use sr_core::{AudioCapturer, AudioConfig, AudioFrame, Result};

const HERTZ: f64 = 440.0;
const AMPLITUDE: f64 = 6_000.0;

/// Yields a steady tone in real time. Whatever is heard besides it was added on
/// the way.
pub struct ToneCapturer {
    config: AudioConfig,
    start: Instant,
    chunks: u32,
}

impl Default for ToneCapturer {
    fn default() -> Self {
        ToneCapturer {
            config: AudioConfig::default(),
            start: Instant::now(),
            chunks: 0,
        }
    }
}

impl AudioCapturer for ToneCapturer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        config.validate()?;
        *self = ToneCapturer {
            config: config.clone(),
            ..ToneCapturer::default()
        };
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        let due =
            self.start + Duration::from_millis(self.config.frame_ms.into()) * (self.chunks + 1);
        let wait = due.saturating_duration_since(Instant::now());
        std::thread::sleep(wait.min(timeout));
        if wait > timeout {
            return Ok(None);
        }
        let length = self.config.frames_per_chunk();
        let first = u64::from(self.chunks) * length as u64;
        self.chunks += 1;
        let mut pcm = Vec::with_capacity(self.config.bytes_per_chunk());
        for i in first..first + length as u64 {
            let turn = i as f64 * HERTZ / f64::from(self.config.sample_rate);
            let sample = ((turn * std::f64::consts::TAU).sin() * AMPLITUDE) as i16;
            for _ in 0..self.config.channels {
                pcm.extend_from_slice(&sample.to_le_bytes());
            }
        }
        Ok(Some(AudioFrame::new(
            0,
            self.config.sample_rate,
            self.config.channels,
            pcm.into(),
        )))
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tone_comes_in_real_time() {
        let mut tone = ToneCapturer::default();
        tone.start(&AudioConfig::default()).unwrap();
        let start = Instant::now();
        assert!(tone.next_frame(Duration::from_millis(1)).unwrap().is_none());
        for _ in 0..5 {
            let frame = tone.next_frame(Duration::from_secs(1)).unwrap().unwrap();
            assert_eq!(frame.frames(), 480);
        }
        assert!(start.elapsed() >= Duration::from_millis(49));
    }
}
