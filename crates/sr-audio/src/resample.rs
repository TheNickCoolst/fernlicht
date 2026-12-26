//! Light-weight audio resampler for clock-drift compensation.
//!
//! Sunshine/Moonlight adjust playback speed by tiny amounts instead of
//! dropping/inserting whole frames. This module provides a linear
//! interpolation resampler that stretches or compresses an interleaved
//! PCM buffer by a small ratio (e.g. 0.999..1.001).

use sr_core::AudioFrame;

/// Resampler operating on interleaved i16 PCM.
pub struct Resampler {
    /// Output/input sample-rate ratio. 1.0 = no change.
    ratio: f64,
    /// Fractional position into the input stream (0..1).
    pos: f64,
}

impl Resampler {
    /// Create a resampler with the given ratio.
    pub fn new(ratio: f64) -> Self {
        let ratio = if ratio <= 0.0 || !ratio.is_finite() {
            1.0
        } else {
            ratio.clamp(0.5, 2.0)
        };
        Self { ratio, pos: 0.0 }
    }

    /// Current ratio.
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Change ratio (clamped).
    pub fn set_ratio(&mut self, ratio: f64) {
        if ratio > 0.0 && ratio.is_finite() {
            self.ratio = ratio.clamp(0.5, 2.0);
        }
    }

    /// Reset fractional position.
    pub fn reset(&mut self) {
        self.pos = 0.0;
    }

    /// Resample `input` (interleaved i16, `channels` channels) into `output`.
    /// Returns number of output samples (interleaved) written.
    pub fn process(&mut self, input: &[i16], channels: usize, output: &mut Vec<i16>) -> usize {
        if channels == 0 || input.is_empty() {
            return 0;
        }
        let frames = input.len() / channels;
        if frames == 0 {
            return 0;
        }
        output.clear();
        // We walk through the input at `ratio` speed: for each output frame we
        // advance the input position by 1/ratio frames.
        let step = 1.0 / self.ratio;
        let mut written = 0usize;
        while self.pos < frames as f64 - 1.0 {
            let i0 = self.pos.floor() as usize;
            let frac = self.pos - i0 as f64;
            let i1 = (i0 + 1).min(frames - 1);
            for ch in 0..channels {
                let a = input[i0 * channels + ch] as f64;
                let b = input[i1 * channels + ch] as f64;
                let v = a + (b - a) * frac;
                let v = v.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                output.push(v);
            }
            written += channels;
            self.pos += step;
        }
        // Consume the whole input: advance pos modulo frames.
        self.pos -= frames as f64;
        if self.pos < 0.0 {
            self.pos = 0.0;
        }
        written
    }

    /// Resample an `AudioFrame`'s PCM into a new `AudioFrame` with the same
    /// config but stretched/compressed data. The output length may differ.
    pub fn process_frame(&mut self, frame: &AudioFrame) -> AudioFrame {
        let channels = frame.channels as usize;
        let (chunks, _) = frame.data.as_chunks::<2>();
        let mut pcm = Vec::with_capacity(chunks.len());
        for c in chunks {
            pcm.push(i16::from_le_bytes([c[0], c[1]]));
        }
        let mut out = Vec::with_capacity(pcm.len());
        self.process(&pcm, channels, &mut out);
        let mut bytes = Vec::with_capacity(out.len() * 2);
        for s in &out {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        AudioFrame::new(
            frame.pts_us,
            frame.sample_rate,
            frame.channels,
            bytes.into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use sr_core::AudioFrame;

    #[test]
    fn identity_ratio_preserves_length_approx() {
        let mut r = Resampler::new(1.0);
        let input: Vec<i16> = (0..480 * 2).map(|i| (i as i16).wrapping_mul(3)).collect();
        let mut out = Vec::new();
        let n = r.process(&input, 2, &mut out);
        // With ratio 1.0, output ~ input length (minus one frame).
        assert!(n > 0);
        assert!(n <= input.len());
    }

    #[test]
    fn ratio_above_one_produces_more_samples() {
        let mut r = Resampler::new(1.1);
        let input: Vec<i16> = (0..480 * 2).map(|i| i as i16).collect();
        let mut out = Vec::new();
        let n = r.process(&input, 2, &mut out);
        assert!(n > input.len(), "ratio > 1 should produce more samples");
    }

    #[test]
    fn ratio_below_one_produces_fewer_samples() {
        let mut r = Resampler::new(0.9);
        let input: Vec<i16> = (0..480 * 2).map(|i| i as i16).collect();
        let mut out = Vec::new();
        let n = r.process(&input, 2, &mut out);
        assert!(n < input.len(), "ratio < 1 should produce fewer samples");
    }

    #[test]
    fn invalid_ratio_clamped() {
        let r = Resampler::new(0.0);
        assert_eq!(r.ratio(), 1.0);
        let r = Resampler::new(f64::NAN);
        assert_eq!(r.ratio(), 1.0);
        let r = Resampler::new(10.0);
        assert_eq!(r.ratio(), 2.0);
    }

    #[test]
    fn set_ratio_updates() {
        let mut r = Resampler::new(1.0);
        r.set_ratio(1.05);
        assert_eq!(r.ratio(), 1.05);
        r.set_ratio(-1.0);
        assert_eq!(r.ratio(), 1.05); // unchanged
    }

    #[test]
    fn empty_input_returns_zero() {
        let mut r = Resampler::new(1.0);
        let mut out = Vec::new();
        assert_eq!(r.process(&[], 2, &mut out), 0);
        assert!(out.is_empty());
    }

    #[test]
    fn zero_channels_returns_zero() {
        let mut r = Resampler::new(1.0);
        let input = vec![1i16, 2, 3, 4];
        let mut out = Vec::new();
        assert_eq!(r.process(&input, 0, &mut out), 0);
    }

    #[test]
    fn process_frame_preserves_config() {
        let mut r = Resampler::new(1.0);
        let frame = AudioFrame::new(42, 48_000, 2, Bytes::from(vec![0u8; 480 * 4]));
        let out = r.process_frame(&frame);
        assert_eq!(out.pts_us, 42);
        assert_eq!(out.sample_rate, 48_000);
        assert_eq!(out.channels, 2);
    }

    #[test]
    fn reset_clears_position() {
        let mut r = Resampler::new(1.0);
        let input: Vec<i16> = (0..100).map(|i| i as i16).collect();
        let mut out = Vec::new();
        let _ = r.process(&input, 1, &mut out);
        r.reset();
        assert_eq!(r.pos, 0.0); // pos reset to 0 (minus frames consumed, clamped)
    }
}
