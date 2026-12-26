//! Audio level metering (peak / RMS) for PCM frames.

use sr_core::AudioFrame;

/// Peak and RMS levels for one audio frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioLevels {
    /// Peak absolute sample value (0..=i16::MAX).
    pub peak: i16,
    /// RMS level in dBFS (negative; 0 = full scale). -inf for silence.
    pub rms_dbfs: f32,
}

/// Compute peak and RMS for an interleaved i16 PCM frame.
pub fn levels(frame: &AudioFrame) -> AudioLevels {
    let (chunks, _) = frame.data.as_chunks::<2>();
    if chunks.is_empty() {
        return AudioLevels {
            peak: 0,
            rms_dbfs: f32::NEG_INFINITY,
        };
    }
    let mut peak: i32 = 0;
    let mut sumsq: f64 = 0.0;
    let mut count: usize = 0;
    for c in chunks {
        let s = i16::from_le_bytes([c[0], c[1]]) as i32;
        let a = s.unsigned_abs() as i32;
        if a > peak {
            peak = a;
        }
        sumsq += (s as f64) * (s as f64);
        count += 1;
    }
    let rms = (sumsq / count as f64).sqrt();
    let rms_dbfs = if rms <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * (rms / (i16::MAX as f64)).log10() as f32
    };
    AudioLevels {
        peak: peak as i16,
        rms_dbfs,
    }
}

/// True when the frame is effectively silent below `threshold_dbfs`.
pub fn is_silent(frame: &AudioFrame, threshold_dbfs: f32) -> bool {
    levels(frame).rms_dbfs < threshold_dbfs
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use sr_core::AudioFrame;

    fn frame(samples: &[i16]) -> AudioFrame {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        AudioFrame::new(0, 48_000, 1, Bytes::from(bytes))
    }

    #[test]
    fn silence_levels() {
        let f = frame(&[0, 0, 0, 0]);
        let l = levels(&f);
        assert_eq!(l.peak, 0);
        assert!(l.rms_dbfs == f32::NEG_INFINITY);
        assert!(is_silent(&f, -40.0));
    }

    #[test]
    fn full_scale_peak() {
        let f = frame(&[i16::MAX, -i16::MAX]);
        let l = levels(&f);
        assert_eq!(l.peak, i16::MAX);
    }

    #[test]
    fn empty_frame() {
        let f = frame(&[]);
        let l = levels(&f);
        assert_eq!(l.peak, 0);
    }

    #[test]
    fn is_silent_threshold() {
        let loud = frame(&[10000, -10000, 10000, -10000]);
        assert!(!is_silent(&loud, -60.0));
        let quiet = frame(&[1, -1, 1, -1]);
        assert!(is_silent(&quiet, -20.0));
    }

    #[test]
    fn property_no_panic_random() {
        let mut x: u32 = 0xDEAD_BEEF;
        for _ in 0..200 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = (x as usize % 64) + 1;
            let mut samples = Vec::with_capacity(n);
            for i in 0..n {
                samples.push((x.wrapping_add(i as u32)) as i16);
            }
            let f = frame(&samples);
            let _ = levels(&f);
            let _ = is_silent(&f, -30.0);
        }
    }
}
