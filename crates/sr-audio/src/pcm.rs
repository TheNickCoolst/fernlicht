//! The buffer between the network and the sound device.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::punch::Punch;

/// Interleaved stereo samples per millisecond at 48 kHz.
const PER_MS: usize = 96;
/// Buffered before playback starts, as long as nothing is known about the
/// network. Covers the usual Wi-Fi jitter.
const START: usize = 40 * PER_MS;
/// Of what is buffered, this much is there for surprises: it is left over even
/// at the worst moment. All above it would only be delay.
const SPARE: usize = 10 * PER_MS;
/// How long to watch to learn what is needed, and how often to see to it that
/// there is as much.
const WATCH: usize = 5_000 * PER_MS;
const OFTEN: usize = 1_000 * PER_MS;
/// For so long the network is expected to do again what it did.
const REMEMBERED: usize = 60_000 * PER_MS;
/// The longest delay it is worth to bridge what the network did only once, and
/// what it does again and again.
const ONCE: usize = 40 * PER_MS;
const AGAIN: usize = 100 * PER_MS;
/// Not worth changing.
const TOLERANCE: usize = 2 * PER_MS;
/// Silence longer than this means that nothing was played over there.
const PAUSE: usize = 150 * PER_MS;
/// Above this something stood still: skip ahead.
const MAX: usize = 150 * PER_MS;
/// Smaller differences are made up for by packets that last this many frames
/// longer or shorter, which is 0.4 %.
const PULL: isize = 2;
/// To catch up, a piece this long, in stereo frames, is cut out of every eighth
/// packet, where the sound repeats itself.
const PIECE: Range<usize> = 240..720;
const CUT_EVERY: u32 = 8;
/// Both sides of a cut fade into each other for this many frames.
const BLEND: usize = 240;
/// Where the sound breaks off it dies away within so many samples, and comes
/// back the same way. A step would crackle.
const EDGE: usize = 3 * PER_MS;

/// Fewest and most samples left after a device buffer was filled, if none had
/// been taken out or repeated here, and how many were played meanwhile.
#[derive(Clone, Copy)]
struct Seen {
    least: isize,
    most: isize,
    played: usize,
}

impl Default for Seen {
    fn default() -> Seen {
        Seen {
            least: isize::MAX,
            most: isize::MIN,
            played: 0,
        }
    }
}

struct State {
    samples: VecDeque<i16>,
    playing: bool,
    /// Silence played since the samples ran out.
    silent: Option<usize>,
    /// Samples it takes to start playing.
    reserve: usize,
    /// What was seen of late, and for a shorter time.
    seen: Seen,
    lately: Seen,
    /// All samples that the device has taken, silence included.
    taken: usize,
    /// How many samples it would have taken to get over what the network did,
    /// and when that was.
    needs: VecDeque<(usize, usize)>,
    /// Samples to leave out, or to repeat if negative, and how many were.
    surplus: isize,
    left_out: isize,
    /// Packets since the last cut.
    uncut: u32,
    /// The last frame played, and how many samples it takes to die away, or for
    /// the sound to come back.
    last: [i16; 2],
    falling: usize,
    rising: usize,
    peak: u16,
    punch: Punch,
}

impl Default for State {
    fn default() -> State {
        State {
            samples: VecDeque::new(),
            playing: false,
            silent: None,
            reserve: START,
            seen: Seen::default(),
            lately: Seen::default(),
            taken: 0,
            needs: VecDeque::new(),
            surplus: 0,
            left_out: 0,
            uncut: 0,
            last: [0; 2],
            falling: 0,
            rising: 0,
            peak: 0,
            punch: Punch::default(),
        }
    }
}

impl State {
    fn watch_anew(&mut self) {
        (self.seen, self.lately) = Default::default();
    }

    /// Remember what the network needed. Returns how many samples there should
    /// be from now on, after a device buffer was filled.
    fn needed(&mut self, samples: usize) -> usize {
        self.needs.push_back((self.taken, samples));
        while self
            .needs
            .front()
            .is_some_and(|n| self.taken - n.0 > REMEMBERED)
        {
            self.needs.pop_front();
        }
        self.target()
    }

    fn target(&self) -> usize {
        let (mut most, mut second) = (0, 0);
        for &(_, need) in &self.needs {
            if need > most {
                (most, second) = (need, most);
            } else {
                second = second.max(need);
            }
        }
        second.max(most.min(ONCE)).min(AGAIN) + SPARE
    }

    /// A device buffer of `taken` samples was filled. Find out how many are left
    /// and how that changes, which also shows whether the two clocks drift apart.
    fn watch(&mut self, taken: usize) {
        let left = self.samples.len() as isize + self.left_out;
        for seen in [&mut self.seen, &mut self.lately] {
            seen.least = seen.least.min(left);
            seen.most = seen.most.max(left);
            seen.played += taken;
        }
        if self.lately.played >= OFTEN {
            let level = self.lately.most - self.left_out;
            self.lately = Seen::default();
            if !self.needs.is_empty() {
                self.surplus = level - self.target() as isize;
                if self.surplus.unsigned_abs() < TOLERANCE {
                    self.surplus = 0;
                }
            }
        }
        if self.seen.played >= WATCH {
            // Whenever it starts again, no more is needed than this.
            self.reserve = self.needed((self.seen.most - self.seen.least) as usize) + taken;
            self.seen = Seen::default();
        }
    }

    /// Samples came too late, after so much silence.
    fn stumbled(&mut self, silent: usize) {
        let before = self.seen.most.saturating_sub(self.left_out);
        let target = self.needed(before.max(0) as usize + silent);
        self.reserve = target + SPARE;
    }

    /// Make the samples from `from` on `change` more, or fewer.
    fn pull(&mut self, from: usize, change: isize) {
        let old: Vec<i16> = self.samples.drain(from..).collect();
        let (had, want) = (
            old.len() / 2,
            (old.len() / 2).saturating_add_signed(change / 2),
        );
        for k in 0..want {
            let at = k as f32 * had as f32 / want as f32;
            let (frame, part) = (at as usize, at.fract());
            let next = (frame + 1).min(had - 1);
            for side in 0..2 {
                let (a, b) = (
                    f32::from(old[2 * frame + side]),
                    f32::from(old[2 * next + side]),
                );
                self.samples.push_back((a + (b - a) * part) as i16);
            }
        }
        self.surplus += change;
        self.left_out -= change;
    }

    /// Take out `from..to`, so that it can hardly be heard.
    fn cut(&mut self, from: usize, to: usize) {
        let samples = self.samples.make_contiguous();
        let length = (2 * BLEND).min(samples.len() - to);
        for k in 0..length {
            let (a, b) = (i64::from(samples[from + k]), i64::from(samples[to + k]));
            samples[to + k] = ((a * (length - k) as i64 + b * k as i64) / length as i64) as i16;
        }
        self.samples.drain(from..to);
    }

    /// Cut a piece out of the newest sound. Returns how many samples that is.
    fn shorten(&mut self) -> usize {
        let Some(from) = self.samples.len().checked_sub(2 * (PIECE.end + BLEND)) else {
            return 0;
        };
        let newest = &self.samples.make_contiguous()[from..];
        let frames = newest.as_chunks::<2>().0.iter();
        let mono: Vec<f32> = frames.map(|&[l, r]| f32::from(l) + f32::from(r)).collect();
        // How well the sound goes on `piece` frames later.
        let fits = |piece: usize, step: usize| {
            let (mut both, mut power) = (0.0, 1.0);
            for k in (0..BLEND).step_by(step) {
                both += mono[k] * mono[piece + k];
                power += mono[piece + k] * mono[piece + k];
            }
            both / power.sqrt()
        };
        let best = |pieces: &mut dyn Iterator<Item = usize>, step| {
            pieces
                .map(|p| (fits(p, step), p))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(PIECE.start, |b| b.1)
        };
        let about = best(&mut PIECE.step_by(4), 4);
        let piece = best(
            &mut (about.max(PIECE.start + 3) - 3..(about + 4).min(PIECE.end)),
            1,
        );
        self.cut(from, from + 2 * piece);
        2 * piece
    }
}

/// Stereo samples waiting to be played. Clones share the same buffer.
#[derive(Clone, Default)]
pub struct PcmQueue(Arc<Mutex<State>>);

impl PcmQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Append one packet's samples.
    pub fn push(&self, samples: impl ExactSizeIterator<Item = i16>) {
        let mut s = self.lock();
        if let Some(silent) = s.silent.take().filter(|&silent| silent < PAUSE) {
            s.stumbled(silent);
        }
        let before = s.samples.len();
        s.samples.extend(samples);
        let peak = s
            .samples
            .range(before..)
            .map(|v| v.unsigned_abs())
            .max()
            .unwrap_or(0);
        s.peak = s.peak.max(peak);
        let len = s.samples.len();
        s.uncut += 1;
        if len > MAX {
            let excess = len - s.reserve;
            s.cut(0, excess);
            s.surplus = 0;
            s.watch_anew();
        } else if s.surplus >= 2 * PIECE.end as isize {
            if s.uncut >= CUT_EVERY {
                s.uncut = 0;
                let cut = s.shorten() as isize;
                s.surplus -= cut;
                s.left_out += cut;
            }
        } else if s.surplus != 0 && len - before >= 200 {
            // So little faster or slower is not audible.
            let change = (-s.surplus).clamp(-2 * PULL, 2 * PULL) / 2 * 2;
            s.pull(before, change);
        }
    }

    /// Fill a device buffer; silence while there is not enough to play. Returns
    /// how many samples are not that silence.
    pub fn fill(&self, out: &mut [i16]) -> usize {
        let mut s = self.lock();
        s.taken += out.len();
        // Starting (again) with a reserve costs one gap instead of many.
        if !s.playing && s.samples.len() >= s.reserve {
            // More than that has only become old meanwhile.
            let old = s.samples.len() - s.reserve;
            s.samples.drain(..old - old % 2);
            s.playing = true;
            s.surplus = 0;
            s.rising = EDGE;
            s.watch_anew();
        }
        let ready = if s.playing {
            s.samples.len().min(out.len())
        } else {
            0
        };
        for (slot, sample) in out.iter_mut().zip(s.samples.drain(..ready)) {
            *slot = sample;
        }
        s.punch.play(&mut out[..ready]);
        for slot in out[..ready].iter_mut().take(s.rising) {
            *slot = (i64::from(*slot) * (EDGE - s.rising) as i64 / EDGE as i64) as i16;
            s.rising -= 1;
        }
        if let [.., left, right] = out[..ready] {
            s.last = [left, right];
        }
        if s.playing && ready < out.len() {
            s.falling = EDGE;
        }
        for (k, slot) in out[ready..].iter_mut().enumerate() {
            *slot = (i64::from(s.last[k % 2]) * s.falling as i64 / EDGE as i64) as i16;
            s.falling = s.falling.saturating_sub(1);
        }
        if ready == out.len() {
            s.watch(ready);
        } else if s.playing {
            s.playing = false;
            s.silent = Some(out.len() - ready);
        } else if let Some(silent) = &mut s.silent {
            *silent += out.len();
        }
        ready
    }

    /// Play everything louder by this factor; 0 and 1 change nothing.
    pub fn set_boost(&self, boost: u16) {
        self.lock().punch.louder = boost;
    }

    /// Whether to play more bass than there is.
    pub fn set_bass(&self, bass: bool) {
        self.lock().punch.bass = bass;
    }

    /// Loudest sample that arrived since the last call.
    pub fn take_peak(&self) -> u16 {
        std::mem::take(&mut self.lock().peak)
    }

    /// Samples waiting.
    pub fn len(&self) -> usize {
        self.lock().samples.len()
    }

    /// Whether nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boost_is_applied_when_playing() {
        let queue = PcmQueue::default();
        queue.push(vec![1000i16; START].into_iter());
        assert_eq!(queue.take_peak(), 1000);
        queue.fill(&mut [0; EDGE]);
        let mut out = [0i16; 4];
        queue.fill(&mut out);
        assert_eq!(out, [1000; 4]);
        queue.set_boost(2);
        queue.fill(&mut out);
        assert_eq!(out, [1999; 4]);
    }

    fn push_ms(q: &PcmQueue, ms: usize, value: i16) {
        q.push(vec![value; ms * PER_MS].into_iter());
    }

    #[test]
    fn playback_starts_with_a_reserve_and_again_after_a_gap() {
        let q = PcmQueue::default();
        let mut out = [9i16; 10 * PER_MS];
        push_ms(&q, 30, 5000);
        q.fill(&mut out);
        assert!(out.iter().all(|&v| v == 0), "not enough yet");
        push_ms(&q, 10, 5000);
        for k in 0..4 {
            assert_eq!(q.fill(&mut out), out.len());
            let full = if k == 0 { EDGE } else { 0 };
            assert!(out[full..].iter().all(|&v| v == 5000));
            assert!(out.windows(2).all(|w| w[1] - w[0] <= 18), "comes softly");
        }
        assert_eq!(q.fill(&mut out), 0);
        assert!(
            out.windows(2).all(|w| w[0] - w[1] <= 18) && out[0] == 5000,
            "goes softly"
        );
        push_ms(&q, 10, 5000);
        q.fill(&mut out);
        assert!(out.iter().all(|&v| v == 0), "collects a reserve first");
        assert_eq!(q.len(), 10 * PER_MS);
        assert_eq!((q.take_peak(), q.take_peak()), (5000, 0));
    }

    #[test]
    fn what_came_late_is_caught_up_with_unheard() {
        let q = PcmQueue::default();
        let tone = |k: usize| {
            ((k as f64 * 523.0 * std::f64::consts::TAU / 48_000.0).sin() * 9_000.0) as i16
        };
        let packet = |n: usize| (0..960).map(move |k| tone(n * 480 + k / 2));
        let mut out = [0i16; 960];
        let (mut played, mut sent, mut wait) = (Vec::new(), 0, Vec::new());
        for n in 0..8_000 {
            // Nothing for 80 ms, then all of it within the next 40.
            let come = match n {
                0..100 => n + 1,
                100..108 => 100,
                _ => (sent + 3).min(n + 1),
            };
            for late in sent..come {
                q.push(packet(late));
            }
            sent = come;
            q.fill(&mut out);
            played.extend_from_slice(&out);
            wait.push(q.len() / PER_MS);
        }
        let longest = *wait.iter().max().unwrap();
        assert!(wait[90] <= 40 && longest > 80, "{} {longest}", wait[90]);
        assert!(
            (50..=55).contains(&wait[1_000]),
            "be prepared: {}",
            wait[1_000]
        );
        assert!(
            (8..=12).contains(&wait[7_999]),
            "but not for ever: {}",
            wait[7_999]
        );
        // The steepest this tone gets by itself, and a little more.
        let steps = played
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i32::from(s[0]))
            .collect::<Vec<_>>();
        let steepest = steps.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
        assert!(steepest < 700, "{steepest}");
    }

    /// Plays for `seconds`: 10 ms packets that arrive `late(n)` ms late, on a
    /// device whose clock runs `ppm` faster and that takes `buffer` frames at a
    /// time. Returns how often it fell silent and the average time a sample
    /// waited in the last quarter, in ms.
    fn play(
        q: &PcmQueue,
        seconds: usize,
        ppm: f64,
        buffer: usize,
        late: impl Fn(usize) -> f64,
    ) -> (usize, f64) {
        let every = buffer as f64 / 48.0 * (1.0 - ppm / 1e6);
        let mut out = vec![0i16; 2 * buffer];
        let (mut sent, mut last, mut gaps, mut silent) = (0, 0.0f64, 0, true);
        let (mut waits, mut fills) = (0.0, 0);
        for n in 0..(seconds as f64 * 1000.0 / every) as usize {
            let now = n as f64 * every;
            loop {
                // In order, so a late one holds up those behind it.
                let at = last.max(sent as f64 * 10.0 + late(sent));
                if at > now {
                    break;
                }
                last = at;
                sent += 1;
                push_ms(q, 10, 1);
            }
            q.fill(&mut out);
            let gap = out.contains(&0);
            gaps += usize::from(gap && !silent);
            silent = gap;
            if now > seconds as f64 * 750.0 {
                waits += q.len() as f64 / PER_MS as f64;
                fills += 1;
            }
        }
        (gaps, waits / f64::from(fills))
    }

    #[test]
    fn a_good_network_needs_little_delay() {
        for ppm in [-1000.0, -100.0, 0.0, 100.0, 1000.0] {
            for buffer in [256, 512] {
                let q = PcmQueue::default();
                let jitter = |n: usize| (n * 7919 % 40) as f64 / 10.0;
                let (gaps, wait) = play(&q, 120, ppm, buffer, jitter);
                assert_eq!(gaps, 0, "{ppm} ppm, {buffer} frames");
                assert!(
                    (8.0..26.0).contains(&wait),
                    "{ppm} ppm, {buffer} frames: {wait} ms"
                );
            }
        }
    }

    #[test]
    fn a_bad_network_stumbles_only_a_few_times() {
        let q = PcmQueue::default();
        // Every seven seconds nothing comes for 45 ms, ten minutes long.
        let late = |n: usize| {
            if n % 700 < 5 {
                45.0 - (n % 700) as f64 * 9.0
            } else {
                0.0
            }
        };
        let (gaps, wait) = play(&q, 600, 50.0, 512, late);
        assert!(gaps <= 4, "{gaps} of 85");
        assert!(wait < 90.0, "{wait} ms");
    }

    #[test]
    fn packets_that_hold_more_take_hardly_a_stumble_and_not_much_delay() {
        for (pieces, longest) in [(2, 35.0), (4, 55.0)] {
            let q = PcmQueue::default();
            // Up to now they came one by one, every 10 ms. From now on several of
            // them come together with the last.
            let late = |n: usize| match n {
                0..1_000 => 0.0,
                _ => (pieces - 1 - n % pieces) as f64 * 10.0 + (n / pieces % 3) as f64,
            };
            let (gaps, wait) = play(&q, 120, 50.0, 480, late);
            assert!(gaps <= 2, "{pieces} at once: {gaps} gaps");
            assert!(wait < longest, "{pieces} at once: {wait} ms");
        }
    }

    #[test]
    fn a_pause_over_there_is_no_stumble() {
        let q = PcmQueue::default();
        let (gaps, before) = play(&q, 60, 0.0, 512, |_| 0.0);
        let mut out = [0i16; 1024];
        for _ in 0..50 {
            q.fill(&mut out);
        }
        assert!(q.is_empty());
        // It goes on with the same short delay.
        let (again, after) = play(&q, 4, 0.0, 512, |_| 0.0);
        assert_eq!((gaps, again), (0, 0));
        assert!(before < 20.0 && after < 25.0, "{before} {after}");
    }

    #[test]
    fn a_long_standstill_is_skipped() {
        let q = PcmQueue::default();
        push_ms(&q, 400, 1);
        assert_eq!(q.len(), START);
    }
}
