//! Device audio to what the stream carries: 48 kHz stereo.

use sr_core::AUDIO_SAMPLE_RATE;

/// Streaming converter from interleaved float PCM of any rate and channel
/// count to interleaved 16-bit stereo at 48 kHz.
pub struct StereoConverter {
    channels: usize,
    /// Input frames per output frame.
    step: f64,
    /// Position of the next output frame, counted from `last`.
    pos: f64,
    last: Option<[f32; 2]>,
}

impl StereoConverter {
    /// Converter for a device running at `rate` with `channels` channels.
    pub fn new(rate: u32, channels: u16) -> StereoConverter {
        StereoConverter {
            channels: usize::from(channels.max(1)),
            step: f64::from(rate.max(1)) / f64::from(AUDIO_SAMPLE_RATE),
            pos: 0.0,
            last: None,
        }
    }

    /// Convert `input` and append the result.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<i16>) {
        for frame in input.chunks_exact(self.channels) {
            let next = downmix(frame);
            let last = *self.last.get_or_insert(next);
            while self.pos < 1.0 {
                let k = self.pos as f32;
                for (a, b) in last.into_iter().zip(next) {
                    // `as` saturates, so loud peaks clip instead of wrapping.
                    out.push(((a + (b - a) * k) * 32767.0).round() as i16);
                }
                self.pos += self.step;
            }
            self.pos -= 1.0;
            self.last = Some(next);
        }
    }
}

/// Left and right of one frame. Surround order is that of Windows: front
/// left, front right, centre, bass, then pairs.
fn downmix(frame: &[f32]) -> [f32; 2] {
    match frame {
        &[mono] => [mono, mono],
        &[left, right] => [left, right],
        &[left, right, ref rest @ ..] => {
            const SIDE: f32 = std::f32::consts::FRAC_1_SQRT_2;
            let mut sum = [left, right];
            // Three channels: a centre. Four: a rear pair, no centre.
            let pairs = if rest.len() == 2 {
                rest
            } else {
                sum[0] += rest[0] * SIDE;
                sum[1] += rest[0] * SIDE;
                rest.get(2..).unwrap_or(&[])
            };
            for (i, sample) in pairs.iter().enumerate() {
                sum[i % 2] += sample * SIDE;
            }
            sum
        }
        [] => [0.0, 0.0],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_format_passes_unchanged() {
        let mut c = StereoConverter::new(48_000, 2);
        let mut out = Vec::new();
        // The first frame comes out once the next one is known.
        c.push(&[0.5, -0.5, 1.0, -1.0], &mut out);
        c.push(&[2.0, 0.0], &mut out);
        assert_eq!(out, [16384, -16384, 16384, -16384, 32767, -32767]);
    }

    #[test]
    fn other_rates_keep_the_tone_and_the_length() {
        for rate in [44_100u32, 96_000, 192_000] {
            let mut c = StereoConverter::new(rate, 1);
            let mut out = Vec::new();
            let tone: Vec<f32> = (0..rate)
                .map(|i| (i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.5)
                .collect();
            for part in tone.chunks(441) {
                c.push(part, &mut out);
            }
            let frames = out.len() / 2;
            assert!(frames.abs_diff(48_000) <= 2, "{rate}: {frames}");
            let crossings = out
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| f[0])
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|w| w[0] < 0 && w[1] >= 0)
                .count();
            assert!(crossings.abs_diff(440) <= 1, "{rate}: {crossings}");
        }
    }

    #[test]
    fn surround_reaches_both_ears() {
        assert_eq!(downmix(&[0.25]), [0.25, 0.25]);
        let [l, r] = downmix(&[0.0, 0.0, 1.0, 9.0, 0.0, 0.0]);
        assert!((l - 0.707).abs() < 0.001 && l == r, "centre, no bass");
        let [l, r] = downmix(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
        assert!((l - 1.414).abs() < 0.001 && r == 0.0);
        let [l, r] = downmix(&[0.0, 0.0, 0.0, 1.0]);
        assert!(l == 0.0 && (r - 0.707).abs() < 0.001);
    }
}
