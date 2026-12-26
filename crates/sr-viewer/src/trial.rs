//! Whether a video decoder keeps what the device promises.
//!
//! Some devices list a decoder that fails at once, that takes pictures and never gives one
//! back, or that takes its time. Then a simpler format is the better one: a picture that
//! needs less data is no use if it comes late.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// So many decoders in a row may break. The first one may just have had bad luck.
const TRIES: u32 = 2;
/// A decoder that has shown so many pictures works.
const WORKS: u64 = 60;
/// It gives the first one back long before that, and before it was to take so many.
const PATIENCE: Duration = Duration::from_millis(1500);
const PICTURES: u32 = 5;
/// It never goes without room for another one for so long.
const STUCK: Duration = Duration::from_millis(2000);

/// Whether a format works at all. One for each.
#[derive(Debug, Default)]
pub struct Trial {
    broken: u32,
    given: u32,
    since: Option<Instant>,
    /// Since when it has had no room.
    full: Option<Instant>,
}

impl Trial {
    /// There is a new decoder.
    pub fn begins(&mut self) {
        *self = Trial {
            broken: self.broken,
            ..Trial::default()
        };
    }

    /// A decoder could not be made, or broke after `shown` pictures. Returns whether that
    /// is hopeless.
    pub fn broke(&mut self, shown: u64) -> bool {
        self.broken = if shown < WORKS { self.broken + 1 } else { 0 };
        self.broken >= TRIES
    }

    /// The decoder was given another picture and may have had `room` for it. It has shown
    /// `shown` so far. Returns whether waiting for the first one is hopeless.
    pub fn given(&mut self, room: bool, shown: u64, now: Instant) -> bool {
        let since = *self.since.get_or_insert(now);
        self.given = self.given.saturating_add(1);
        self.full = if room { None } else { self.full.or(Some(now)) };
        shown == 0 && self.given > PICTURES && now - since >= PATIENCE
    }

    /// Whether it has had no room for so long that it will not have any again.
    pub fn stuck(&self, now: Instant) -> bool {
        self.full.is_some_and(|since| now - since >= STUCK)
    }
}

/// More than that are never inside, unless the decoder swallows some.
const MOST_INSIDE: usize = 64;
/// If nothing comes after a picture for so long, it is out by then.
const PAUSE: Duration = Duration::from_millis(60);
/// Or else the device was busy. But not so many times in a row.
const HELD: u32 = 3;
/// After a pause, the first pictures come all at once. In the beginning, they wait until
/// the decoder is ready.
const NOT_YET: u32 = 30;
/// Whether it is slow shows over so many pictures that come within this time. With fewer
/// of them, devices save power.
const MEASURED: u32 = 180;
const LIVELY: Duration = Duration::from_millis(4500);
/// It is, if the average picture takes longer than this, so many times in a row.
const SLOW: Duration = Duration::from_millis(25);
const SURE: u32 = 2;

/// The pictures inside a decoder, and what that says about it.
#[derive(Debug, Default)]
pub struct Inside {
    pictures: VecDeque<(u64, Instant)>,
    last: Option<Instant>,
    held: u32,
    /// Pictures since the last pause.
    steady: u32,
    /// When the measured pictures began to come out, how many did and how long they took.
    /// Not any more once it is known.
    begun: Option<Instant>,
    measured: (u32, Duration),
    slow: u32,
    quick: bool,
}

impl Inside {
    /// The picture with this number goes in.
    pub fn went_in(&mut self, number: u64, now: Instant) {
        if self.last.is_none_or(|last| now - last >= PAUSE) {
            self.held = if self.pictures.is_empty() {
                0
            } else {
                self.held + 1
            };
            (self.steady, self.begun, self.measured) = (0, None, Default::default());
        }
        self.last = Some(now);
        if self.pictures.len() >= MOST_INSIDE {
            self.pictures.pop_front();
        }
        self.pictures.push_back((number, now));
    }

    /// It comes out. Returns how long it took.
    pub fn came_out(&mut self, number: u64, now: Instant) -> Option<Duration> {
        let i = self.pictures.iter().position(|p| p.0 == number)?;
        let took = now - self.pictures[i].1;
        self.pictures.drain(..=i);
        self.steady = self.steady.saturating_add(1);
        if self.steady > NOT_YET && !self.quick && self.slow < SURE {
            self.measure(took, now);
        }
        Some(took)
    }

    fn measure(&mut self, took: Duration, now: Instant) {
        let begun = *self.begun.get_or_insert(now);
        self.measured.0 += 1;
        self.measured.1 += took;
        if self.measured.0 < MEASURED {
            return;
        }
        if now - begun <= LIVELY {
            self.quick = self.measured.1 <= SLOW * MEASURED;
            self.slow += u32::from(!self.quick);
        }
        (self.begun, self.measured) = (None, Default::default());
    }

    /// What is wrong with the decoder, so that a simpler format is worth a try.
    pub fn trouble(&self) -> Option<&'static str> {
        if self.held >= HELD {
            Some("the decoder holds pictures back")
        } else if self.slow >= SURE {
            Some("the decoder is too slow")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoder_gets_a_second_chance() {
        let mut trial = Trial::default();
        assert!(!trial.broke(0));
        assert!(trial.broke(12));
        // One that has worked for a while did not break because of the format.
        let mut trial = Trial::default();
        assert!(!trial.broke(0));
        assert!(!trial.broke(5_000));
        assert!(!trial.broke(0));
        assert!(trial.broke(0));
    }

    #[test]
    fn a_decoder_that_shows_nothing_is_given_up() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut trial = Trial::default();
        trial.begins();
        // The first picture takes a while, that is all right.
        assert!((0..80).all(|i| !trial.given(true, 0, at(i * 16))));
        assert!((80..999).all(|i| !trial.given(true, i - 79, at(i * 16))));

        trial.begins();
        assert!((0..90).all(|i| !trial.given(true, 0, at(i * 16))));
        assert!(trial.given(true, 0, at(1_500)));

        // It has room for a few, and that is it.
        trial.begins();
        assert!((0..7).all(|i| !trial.given(i < 4, 0, at(i * 200))));
        assert!(trial.given(false, 0, at(1_500)));

        // Nothing moves on the PC, so hardly any pictures come.
        trial.begins();
        assert!((0..5).all(|i| !trial.given(true, 0, at(i * 1_000))));
        assert!(trial.given(true, 0, at(5_000)));
    }

    #[test]
    fn a_decoder_that_got_stuck_is_noticed() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut trial = Trial::default();
        assert!(!trial.stuck(at(9_000)));
        for i in 0..500 {
            // Now and then it is only busy.
            assert!(!trial.given(i % 50 > 9, i, at(i * 16)));
            assert!(!trial.stuck(at(i * 16)));
        }
        for i in 0..10 {
            trial.given(false, 500, at(8_000 + i * 200));
            assert!(!trial.stuck(at(8_000 + i * 200 - 100)), "{i}");
        }
        assert!(trial.stuck(at(10_000)));
        trial.begins();
        assert!(!trial.stuck(at(10_100)));
    }

    /// Pictures that go in at these times, in ms, and come out after what `takes` says, but
    /// not before `later` more have gone in. Returns when there is trouble, and which.
    fn decode(
        times: &[u64],
        takes: impl Fn(usize) -> u64,
        later: usize,
    ) -> Option<(usize, &'static str)> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let (mut inside, mut out) = (Inside::default(), 0);
        for (i, &now) in times.iter().enumerate() {
            let ready = |out: usize| {
                let more = times.get(out + later).copied().unwrap_or(u64::MAX);
                (times[out] + takes(out)).max(more)
            };
            while out < i && ready(out) < now {
                let took = inside.came_out(out as u64, at(ready(out)));
                assert_eq!(took, Some(Duration::from_millis(ready(out) - times[out])));
                out += 1;
            }
            inside.went_in(i as u64, at(now));
            if let Some(trouble) = inside.trouble() {
                return Some((i, trouble));
            }
        }
        None
    }

    /// Two pictures every 32 ms, 5 ms apart, as a game with frame generation makes them.
    fn game(pictures: u64) -> Vec<u64> {
        (0..pictures).map(|i| i / 2 * 32 + i % 2 * 5).collect()
    }

    #[test]
    fn a_good_decoder_is_left_alone() {
        assert_eq!(decode(&game(5_000), |_| 9, 0), None);
        // It starts slowly, and has a bad moment later on.
        let takes = |i: usize| match i {
            0..20 => 200 - i as u64 * 9,
            2_000..2_300 => 60,
            _ => 12,
        };
        assert_eq!(decode(&game(5_000), takes, 0), None);
        // Hardly anything happens on the PC. Then devices take their time.
        let desk: Vec<u64> = (0..1_000).map(|i| i * 300).collect();
        assert_eq!(decode(&desk, |i| if i % 3 == 0 { 70 } else { 40 }, 0), None);
        // After a break in the Wi-Fi, many come at once.
        let gaps: Vec<u64> = (0..3_000).map(|i| i / 30 * 700 + i % 30).collect();
        assert_eq!(decode(&gaps, |i| (i % 30) as u64 * 6 + 8, 0), None);
    }

    #[test]
    fn a_decoder_that_waits_for_the_next_picture_is_found_out() {
        let desk: Vec<u64> = (0..100).map(|i| i * 200).collect();
        assert_eq!(
            decode(&desk, |_| 8, 1),
            Some((3, "the decoder holds pictures back"))
        );
        // While a game runs, that is merely slow.
        assert_eq!(
            decode(&game(5_000), |_| 8, 2).map(|t| t.1),
            Some("the decoder is too slow")
        );
    }

    #[test]
    fn a_slow_decoder_is_found_out() {
        let (when, why) = decode(&game(5_000), |_| 34, 0).expect("trouble");
        assert_eq!(why, "the decoder is too slow");
        // Some six seconds, to be sure.
        assert!(
            (NOT_YET + 2 * MEASURED..450).contains(&(when as u32)),
            "{when}"
        );
    }
}
