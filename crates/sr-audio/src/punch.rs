//! Louder and with more bass, without crackling.

/// Stereo frames per second.
const RATE: f32 = 48_000.0;
/// What is lower than this many hertz is bass.
const BASS: f32 = 100.0;
/// More bass is so many times as much, or 8 dB.
const MORE: f32 = 2.5;
/// At most so much is added, as a share of the loudest sound there can be. All the rest
/// would have to be quieter for it.
const ROOM: f32 = 0.45;
/// Nothing is louder than this.
const MOST: f32 = 0.98;
/// After a loud moment everything is as loud as before within about so many seconds.
const BACK: f32 = 0.15;
/// More bass comes and goes within about so many seconds.
const FADE: f32 = 0.05;

/// Turns down what would be too loud at once, and slowly up again.
struct Limit(f32);

impl Limit {
    fn next(&mut self, frame: [f32; 2], most: f32) -> [f32; 2] {
        let loud = frame[0].abs().max(frame[1].abs());
        self.0 = (self.0 + (1.0 - self.0) / (BACK * RATE)).min(most / loud.max(most));
        frame.map(|v| v * self.0)
    }
}

/// Lets only the bass through: a Butterworth filter of the second order.
struct Low {
    new: f64,
    old: [f64; 2],
    /// For the left and the right side.
    kept: [[f64; 2]; 2],
}

impl Low {
    fn new() -> Low {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(BASS / RATE)).sin_cos();
        let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
        Low {
            new: (1.0 - cos) / 2.0 / (1.0 + alpha),
            old: [2.0 * cos / (1.0 + alpha), (alpha - 1.0) / (1.0 + alpha)],
            kept: [[0.0; 2]; 2],
        }
    }

    fn next(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let mut out = [0.0; 2];
        for ((kept, v), out) in self.kept.iter_mut().zip(frame).zip(&mut out) {
            let v = f64::from(v) * self.new;
            let low = v + kept[0];
            kept[0] = 2.0 * v + self.old[0] * low + kept[1];
            kept[1] = v + self.old[1] * low;
            *out = low as f32;
        }
        out
    }
}

/// What is done to the sound just before it is played.
pub struct Punch {
    /// Louder by this factor. 0 and 1 change nothing.
    pub louder: u16,
    pub bass: bool,
    /// How much of the additional bass there is.
    fade: f32,
    low: Low,
    room: Limit,
    all: Limit,
}

impl Default for Punch {
    fn default() -> Punch {
        Punch {
            louder: 0,
            bass: false,
            fade: 0.0,
            low: Low::new(),
            room: Limit(1.0),
            all: Limit(1.0),
        }
    }
}

impl Punch {
    /// Changes interleaved stereo samples, which follow those of the last call.
    pub fn play(&mut self, samples: &mut [i16]) {
        let bass = f32::from(u8::from(self.bass));
        if self.louder <= 1 && bass + self.fade < 0.001 {
            return;
        }
        let louder = f32::from(self.louder.max(1)) / 32768.0;
        for frame in samples.as_chunks_mut::<2>().0 {
            self.fade += (bass - self.fade) / (FADE * RATE);
            let sound = frame.map(|v| f32::from(v) * louder);
            let more = self.low.next(sound).map(|v| v * (MORE - 1.0) * self.fade);
            let more = self.room.next(more, ROOM);
            let sum = [sound[0] + more[0], sound[1] + more[1]];
            *frame = self.all.next(sum, MOST).map(|v| (v * 32767.0) as i16);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Half a second of a tone, left louder than right.
    fn tone(hertz: f32, loud: f32) -> Vec<i16> {
        let turn = std::f32::consts::TAU * hertz / RATE;
        (0..24_000)
            .flat_map(|k| {
                let v = (k as f32 * turn).sin() * loud * 32767.0;
                [v as i16, (v * 0.5) as i16]
            })
            .collect()
    }

    fn played(punch: &mut Punch, samples: &[i16]) -> Vec<i16> {
        let mut out = samples.to_vec();
        for buffer in out.chunks_mut(512) {
            punch.play(buffer);
        }
        out
    }

    /// How much of `hertz` there is on the left in the second half: 1 is as loud as can be.
    fn share(samples: &[i16], hertz: f32) -> f32 {
        let left: Vec<f32> = samples
            .iter()
            .step_by(2)
            .map(|&v| f32::from(v) / 32767.0)
            .collect();
        let half = &left[left.len() / 2..];
        let turn = std::f32::consts::TAU * hertz / RATE;
        let (mut sin, mut cos) = (0.0, 0.0);
        for (k, v) in half.iter().enumerate() {
            sin += v * (k as f32 * turn).sin();
            cos += v * (k as f32 * turn).cos();
        }
        f32::hypot(sin, cos) * 2.0 / half.len() as f32
    }

    fn with(louder: u16, bass: bool) -> Punch {
        Punch {
            louder,
            bass,
            ..Punch::default()
        }
    }

    #[test]
    fn nothing_changes_without_being_asked_for() {
        let some = tone(440.0, 1.0);
        for louder in [0, 1] {
            assert_eq!(played(&mut with(louder, false), &some), some);
        }
    }

    #[test]
    fn there_is_more_bass_and_the_rest_stays() {
        for (hertz, low, high) in [
            (40.0, 2.1, 2.6),
            (60.0, 1.9, 2.4),
            (1_000.0, 0.97, 1.01),
            (8_000.0, 0.98, 1.01),
        ] {
            let before = tone(hertz, 0.2);
            let after = played(&mut with(0, true), &before);
            let more = share(&after, hertz) / share(&before, hertz);
            assert!((low..high).contains(&more), "{hertz} Hz: {more}");
        }
        // Speech is not drowned by a loud explosion.
        let (boom, speech) = (tone(50.0, 0.8), tone(900.0, 0.15));
        let both: Vec<i16> = boom.iter().zip(&speech).map(|(a, b)| a + b).collect();
        let after = share(&played(&mut with(0, true), &both), 900.0) / share(&speech, 900.0);
        assert!(after > 0.7, "{after}");
    }

    #[test]
    fn loud_moments_are_turned_down_and_do_not_crackle() {
        for (hertz, louder) in [(60.0, 4), (440.0, 4), (440.0, 16)] {
            let after = played(&mut with(louder, true), &tone(hertz, 0.9));
            assert!(after.iter().all(|v| v.unsigned_abs() <= 32_200));
            // A bent tone has others above it.
            let tone = share(&after, hertz);
            let others: f32 = (2..=9)
                .map(|n| share(&after, hertz * n as f32).powi(2))
                .sum::<f32>()
                .sqrt();
            println!(
                "{hertz} Hz, {louder}-fold: {:.1} % distortion, {tone:.2} loud",
                others / tone * 100.0
            );
            assert!(
                tone > 0.8 && others < tone * 0.05,
                "{hertz} Hz: {others} of {tone}"
            );
        }
        // Afterwards what is quiet is as loud as before.
        let mut punch = with(4, false);
        played(&mut punch, &tone(440.0, 0.9));
        played(&mut punch, &tone(440.0, 0.1));
        let quiet = share(&played(&mut punch, &tone(440.0, 0.1)), 440.0);
        assert!((quiet - 0.4).abs() < 0.02, "{quiet}");
    }

    #[test]
    fn it_can_be_switched_while_something_plays() {
        let (mut punch, some) = (with(0, false), tone(100.0, 0.3));
        let steepest = |v: &[i16]| v.windows(3).map(|w| w[0].abs_diff(w[2])).max().unwrap();
        let usual = steepest(&some);
        let mut out = some.clone();
        for (k, buffer) in out.chunks_mut(512).enumerate() {
            punch.bass = k / 20 % 2 == 1;
            punch.play(buffer);
        }
        assert!(
            steepest(&out) < usual * 3,
            "{} after {usual}",
            steepest(&out)
        );
        assert_eq!(out[..512], some[..512]);
    }
}
