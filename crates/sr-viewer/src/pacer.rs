//! Shows pictures in the rhythm they were made in, although the network and
//! the decoder deliver them unevenly.
//!
//! Every picture is shown a fixed time after it was made. That time is just
//! long enough for almost all of the latest ones to be there. A picture that is
//! late does no harm if it still makes the refresh it was meant for, so the
//! display's own rhythm counts.
//!
//! Games that put a generated picture between two of their own often show both
//! right after each other and then nothing for a while. Such pairs are put at
//! even distances, or twice the pictures would look hardly smoother.

use std::collections::VecDeque;

use crate::course::{needed_before, Pace, AGE_US};

/// Pictures that wait at most, for when nothing is drawn.
const MAX_WAITING: usize = 8;
/// How many of the latest pictures decide about the delay.
const REMEMBERED: usize = 120;
/// Of those, how many may miss the refresh they were meant for: one of 33.
const MAY_MISS: usize = 33;
/// The same for a [`Course`], which copes with that.
const MAY_BE_LATE: usize = 10;
/// The clocks of game, host and display are not exact. This much later than just
/// in time, no picture is meant for the refresh before.
const MARGIN_US: i64 = 100;
/// The delay is never longer than this beyond that of the fastest picture.
const MAX_DELAY_US: i64 = 50_000;
/// The same two with [`Pacer::ahead`]. On a phone a refresh often takes long, and over
/// Wi-Fi there is always a picture that is late.
const MAY_MISS_AHEAD: usize = 12;
const MAX_AHEAD_US: i64 = 25_000;
/// With fewer refreshes than this for each picture, one that has to wait for the next one
/// makes all the others wait as well.
const HARDLY_ANY_SPARE: f64 = 1.3;
/// How many of the latest distances tell whether pictures come in pairs. Even.
const DISTANCES: usize = 12;
/// No picture for so long: the stream begins again.
const BREAK_US: i64 = 200_000;
/// Pictures that are this much less late than earlier ones are catching up.
const CATCHES_UP_US: i64 = 2_000;
/// When none has done so for this long, all of them have.
const CAUGHT_UP_US: i64 = 200_000;
/// So many pictures without a pause have a rhythm.
const STEADY: usize = 30;
/// With more time than this between two pictures, there is nothing between them.
pub const LONGEST_US: i64 = 60_000;

pub struct Pacer<T> {
    waiting: VecDeque<(i64, T)>,
    latest: VecDeque<Arrival>,
    delay_us: i64,
    /// [`MAY_MISS`] and [`MAX_DELAY_US`], or those for [`Pacer::ahead`].
    may_miss: usize,
    longest_us: i64,
    /// One of the display's refreshes, by our clock, and how long each lasts.
    refresh: Option<(f64, f64)>,
    /// The refresh that the last picture was planned for.
    planned: f64,
    /// When the latest pictures were made.
    made_us: VecDeque<i64>,
    /// While the first pictures of a stream catch up.
    start: Option<Start>,
    /// Pictures since the last pause.
    steady: usize,
}

/// A picture that came. The two clocks have nothing in common, so only differences mean
/// something.
#[derive(Clone, Copy)]
struct Arrival {
    /// When it was made, by the host's clock.
    made: i64,
    /// When it should have been seen, by the host's clock.
    even: i64,
    /// How long after the picture before it.
    after: i64,
    /// When it was here, by ours.
    here: i64,
}

/// The first pictures wait until encoder and decoder are ready, and then come all at
/// once. How late they were says nothing about those to come.
struct Start {
    /// Pictures since then.
    pictures: usize,
    /// How long the quickest of them took, more or less, and when it was here.
    quickest: (i64, i64),
}

impl<T> Default for Pacer<T> {
    fn default() -> Self {
        Pacer {
            waiting: VecDeque::new(),
            latest: VecDeque::new(),
            delay_us: 0,
            may_miss: MAY_MISS,
            longest_us: MAX_DELAY_US,
            refresh: None,
            planned: f64::MIN,
            made_us: VecDeque::new(),
            start: None,
            steady: 0,
        }
    }
}

impl<T> Pacer<T> {
    /// For a display that is told in advance what to show when, see [`Pacer::ahead`].
    pub fn for_plans() -> Pacer<T> {
        Pacer {
            may_miss: MAY_MISS_AHEAD,
            longest_us: MAX_AHEAD_US,
            ..Pacer::default()
        }
    }

    /// A picture made at `made_us` by the host's clock is here at `now_us`. Returns when
    /// it belongs on screen, by the host's clock.
    pub fn push(&mut self, picture: T, made_us: u64, now_us: u64) -> i64 {
        let (made, now) = (made_us as i64, now_us as i64);
        if self.waiting.len() >= MAX_WAITING {
            self.waiting.pop_front();
        }
        let pause = self.made_us.back().map_or(BREAK_US, |last| made - last);
        let begins = pause >= BREAK_US;
        self.steady = if pause > 2 * LONGEST_US {
            0
        } else {
            self.steady + 1
        };
        let even = self.even(made);
        self.waiting.push_back((even, picture));

        if begins {
            self.start = Some(Start {
                pictures: 0,
                quickest: (now - even, now),
            });
        }
        self.forget_the_start(now - even, now);
        if self.latest.len() >= REMEMBERED {
            self.latest.pop_front();
        }
        let after = self.latest.back().map_or(0, |last| even - last.even);
        self.latest.push_back(Arrival {
            made,
            even,
            after,
            here: now,
        });
        self.delay_us = self.shortest_delay(self.may_miss, |a| (a.even, a.here));
        even
    }

    /// The next picture took `travel` and is here `now`. If others are still catching
    /// up, forget those that were later.
    fn forget_the_start(&mut self, travel: i64, now: i64) {
        let Some(start) = &mut self.start else {
            return;
        };
        if travel <= start.quickest.0 - CATCHES_UP_US {
            start.quickest = (travel, now);
        } else if now - start.quickest.1 >= CAUGHT_UP_US {
            self.start = None;
            return;
        }
        let first = self.latest.len().saturating_sub(start.pictures);
        let before = self.latest.len();
        let mut i = 0;
        self.latest.retain(|a| {
            i += 1;
            i <= first || a.here - a.even <= travel + CATCHES_UP_US
        });
        start.pictures -= before - self.latest.len();
        start.pictures += 1;
    }

    /// The shortest delay with which few enough of the latest pictures would have
    /// missed their refresh. `needed` says for each when it is needed, by the host's
    /// clock, and when it was ready, by ours.
    fn shortest_delay(&self, may_miss: usize, needed: impl Fn(&Arrival) -> (i64, i64)) -> i64 {
        let missed = |delay: i64| {
            let late = |&(due, ready): &(i64, i64)| ready as f64 > self.shown((due + delay) as f64);
            self.latest.iter().map(&needed).filter(late).count()
        };
        // Few pictures say little: one of them may well be an exception.
        let may_miss = (self.latest.len() / may_miss).max(1);
        let travel = self
            .latest
            .iter()
            .map(&needed)
            .map(|(due, ready)| ready - due);
        let fastest = travel.clone().min().unwrap_or(0);
        let slowest = travel.max().unwrap_or(0);
        let (mut short, mut enough) = (fastest - 1, slowest.min(fastest + self.longest_us));
        while enough - short > 20 {
            let middle = short + (enough - short) / 2;
            if missed(middle) <= may_miss {
                enough = middle;
            } else {
                short = middle;
            }
        }
        enough + MARGIN_US
    }

    /// The delay for a [`Course`] with this lead. To draw something takes `ahead_us`.
    pub fn delay_between(&self, ahead_us: i64, lead: f64) -> f64 {
        let shortest = |leads| {
            let needed = |a: &Arrival| {
                (
                    a.even - needed_before(a.after, ahead_us, leads),
                    a.here + ahead_us,
                )
            };
            self.shortest_delay(MAY_BE_LATE, needed) as f64
        };
        let without = shortest(false);
        if lead <= 0.0 {
            return without;
        }
        let quickest = self
            .latest
            .iter()
            .map(|a| a.here - a.made)
            .min()
            .unwrap_or(0);
        // Until the next refresh it gets older.
        let lasts = self.refresh.map_or(0.0, |(_, lasts)| lasts);
        let with = f64::max(quickest as f64 + AGE_US - lasts / 2.0, shortest(true));
        without + (with.min(without) - without) * lead
    }

    /// What `next` will do at the refresh at `at_us`, which lasts for `refresh_us`.
    pub fn pace(&self, at_us: i64, refresh_us: f64) -> Pace {
        Pace {
            // A picture waits for the next refresh.
            delay_us: self.delay_us as f64 + refresh_us / 2.0,
            another: self
                .waiting
                .front()
                .is_some_and(|w| w.0 <= at_us - self.delay_us),
        }
    }

    /// How many refreshes there are for each picture, on average. `None` without a
    /// rhythm: at the start, and when nothing has come for a while.
    pub fn refreshes_each(&self, now_us: u64) -> Option<f64> {
        let (last, (_, lasts)) = (self.latest.back()?, self.refresh?);
        let stands_still = now_us as i64 - last.here > 2 * LONGEST_US;
        if self.start.is_some() || self.steady < STEADY || stands_still {
            return None;
        }
        // Over many of them, since games are restless. But not over the pause.
        let latest = self.latest.iter().rev().take(self.steady).map(|a| a.after);
        let after = latest.filter(|&after| after <= 2 * LONGEST_US);
        Some(after.clone().sum::<i64>() as f64 / after.count() as f64 / lasts)
    }

    /// The first refresh for a picture that is due at `due_us`.
    fn shown(&self, due_us: f64) -> f64 {
        let Some((at, lasts)) = self.refresh else {
            return due_us;
        };
        at + ((due_us - at) / lasts).ceil() * lasts
    }

    /// When the picture made at `made` belongs on screen: then, or if it is the
    /// second of a pair, in the middle between its neighbours.
    fn even(&mut self, made: i64) -> i64 {
        if self.made_us.len() > DISTANCES {
            self.made_us.pop_front();
        }
        self.made_us.push_back(made);
        if self.made_us.len() <= DISTANCES {
            return made;
        }
        // From one picture to the next but one, each of these ends with the
        // distance to a picture like this one.
        let pairs = (0..DISTANCES)
            .step_by(2)
            .map(|i| self.made_us[i + 2] - self.made_us[i]);
        let short = (0..DISTANCES)
            .step_by(2)
            .map(|i| self.made_us[i + 2] - self.made_us[i + 1]);
        let (both, short) = (pairs.clone().sum::<i64>(), short.sum::<i64>());
        let count = DISTANCES as i64 / 2;
        // One hiccup among them is fine, but anything else has no such rhythm.
        let steady = pairs
            .filter(|pair| (pair * count - both).abs() * 3 < both)
            .count() as i64;
        if steady < count - 1 || short * 5 > (both - short) * 4 {
            return made;
        }
        made.max(self.made_us[DISTANCES - 1] + both / count / 2)
    }

    /// The picture for the refresh that is visible at `now_us` and lasts for
    /// `refresh_us`. `None` leaves the current one on screen.
    pub fn next(&mut self, now_us: u64, refresh_us: f64) -> Option<T> {
        self.refresh = (refresh_us > 0.0).then_some((now_us as f64, refresh_us));
        let now = now_us as i64 - self.delay_us;
        let due =
            |waiting: &VecDeque<(i64, T)>, until| waiting.front().is_some_and(|w| w.0 <= until);
        if !due(&self.waiting, now) {
            return None;
        }
        let mut picture = self.waiting.pop_front();
        // If two are due at once, the second one waits for the next refresh.
        // Only what should have been gone by the last one is left out.
        while due(&self.waiting, now - refresh_us as i64) {
            picture = self.waiting.pop_front();
        }
        picture.map(|(_, picture)| picture)
    }

    /// The display refreshes at `at_us` by our clock, and every `lasts_us` before and after
    /// that. Unlike with [`Pacer::next`], this is when it takes the picture to show.
    pub fn refreshes(&mut self, at_us: f64, lasts_us: f64) {
        self.refresh = (lasts_us > 0.0).then_some((at_us, lasts_us));
    }

    /// The picture that has just come and the refresh it is for. If the one before has the
    /// same, this one takes its place.
    pub fn ahead(&mut self, now_us: u64) -> Option<(T, f64)> {
        let (even, picture) = self.waiting.pop_front()?;
        let Some((_, lasts)) = self.refresh else {
            return Some((picture, now_us as f64));
        };
        let due = (even + self.delay_us) as f64;
        // The refreshes may have moved a little since then.
        let last = self.shown(self.planned - lasts / 2.0);
        // Of two that are due at once, the second one waits, as in `next`. That does not
        // last long if there are enough refreshes. If not, one that is hardly late may wait.
        let spare = self
            .refreshes_each(now_us)
            .is_none_or(|each| each > HARDLY_ANY_SPARE);
        let late = if spare { lasts } else { lasts / 4.0 };
        let free = if due <= last - late {
            last
        } else {
            last + lasts
        };
        self.planned = self.shown(due.max(now_us as f64)).max(free);
        Some((picture, self.planned))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Somewhere else than the display's clock.
    const HOST_CLOCK: u64 = 77_000_000_000;

    /// When pictures made at `made` arrive that take `travel`.
    fn arrivals(made: &[u64], travel: impl Fn(usize) -> u64) -> Vec<u64> {
        let mut arrivals: Vec<u64> = made
            .iter()
            .enumerate()
            .map(|(i, m)| m + travel(i))
            .collect();
        for i in 1..arrivals.len() {
            arrivals[i] = arrivals[i].max(arrivals[i - 1]);
        }
        arrivals
    }

    struct Shown {
        picture: usize,
        at: u64,
        delay: u64,
    }

    /// Plays pictures made at `made` that take `travel` to arrive, on a display
    /// with `hz`.
    fn play(made: &[u64], travel: impl Fn(usize) -> u64, hz: u64) -> Vec<Shown> {
        let arrivals = arrivals(made, travel);
        let mut pacer = Pacer::default();
        let (mut shown, mut arrived) = (Vec::new(), 0);
        for tick in 0.. {
            let at = 1_000_000 + tick * 1_000_000 / hz;
            if at > made[made.len() - 1] + 200_000 {
                break;
            }
            while arrivals.get(arrived).is_some_and(|&a| a <= at) {
                pacer.push(arrived, HOST_CLOCK + made[arrived], arrivals[arrived]);
                arrived += 1;
            }
            if let Some(picture) = pacer.next(at, 1e6 / hz as f64) {
                let delay = at - made[picture];
                shown.push(Shown { picture, at, delay });
            }
        }
        shown
    }

    /// The same on a phone. What is handed to its display carries the time from which it
    /// may be seen. The display takes it a while before that, and of several the last one.
    /// The app learns now and then when that happens, but `off_us` too late.
    fn play_ahead(made: &[u64], travel: impl Fn(usize) -> u64, hz: u64, off_us: i64) -> Vec<Shown> {
        const HAND_OVER: u64 = 1_500;
        let arrivals = arrivals(made, travel);
        let lasts = 1e6 / hz as f64;
        let takes = |tick: u64| 1_000_000 + tick * 1_000_000 / hz;
        let mut pacer = Pacer::for_plans();
        let mut handed = VecDeque::new();
        for (i, &here) in arrivals.iter().enumerate() {
            let told = takes((here - 1_000_000) / 250_000 * 250_000 * hz / 1_000_000);
            pacer.refreshes(told as f64 + off_us as f64, lasts * 1.000_05);
            pacer.push(i, HOST_CLOCK + made[i], here + HAND_OVER);
            let (picture, at) = pacer.ahead(here + HAND_OVER).unwrap();
            handed.push_back((picture, here + 900, at + lasts / 2.0));
        }
        let mut shown = Vec::new();
        for tick in 0..(made[made.len() - 1] - 800_000) * hz / 1_000_000 {
            let (taken, seen) = (takes(tick), takes(tick + 1));
            let mut last = None;
            while let Some(&(picture, there, from)) = handed.front() {
                if there > taken || from >= seen as f64 {
                    break;
                }
                last = Some(picture);
                handed.pop_front();
            }
            if let Some(picture) = last {
                shown.push(Shown {
                    picture,
                    at: seen,
                    delay: seen - made[picture],
                });
            }
        }
        shown
    }

    fn source(fps: u64, count: u64) -> Vec<u64> {
        (0..count)
            .map(|i| 1_003_000 + i * 1_000_000 / fps)
            .collect()
    }

    /// Share of pictures that keep their distance to the previous one, as well
    /// as the display can do it.
    fn even(shown: &[Shown], made: &[u64], hz: u64) -> f64 {
        let good = shown.windows(2).filter(|w| {
            let wanted = made[w[1].picture] - made[w[0].picture];
            w[1].picture == w[0].picture + 1
                && (w[1].at - w[0].at).abs_diff(wanted) < 1_000_000 / hz
        });
        good.count() as f64 / (shown.len() - 1) as f64
    }

    #[test]
    fn bursts_are_evened_out() {
        // Up to two pictures late, as over Wi-Fi.
        let travel = |i: usize| [0, 9_000, 31_000, 2_000, 17_000][i % 5];
        for (fps, hz) in [
            (60, 60),
            (60, 120),
            (60, 144),
            (30, 144),
            (45, 60),
            (120, 120),
        ] {
            let made = source(fps, fps * 20);
            let shown = play(&made, travel, hz);
            let share = even(&shown[60..], &made, hz);
            assert!(share > 0.98, "{fps} on {hz} Hz: {share}");
            let slowest = shown[60..].iter().map(|s| s.delay).max().unwrap();
            assert!(
                slowest < 31_000 + 2 * 1_000_000 / hz,
                "{fps} on {hz} Hz: {slowest}"
            );
        }
    }

    /// A twentieth of the pictures takes long. On a display whose refreshes are not
    /// in step with them, most of those still make it.
    #[test]
    fn few_slow_pictures_do_not_hold_up_the_others() {
        let travel = |i: usize| {
            if i % 20 == 7 {
                6_000
            } else {
                2_000 + i as u64 * 7 % 5 * 100
            }
        };
        for hz in [120, 144] {
            let made = source(57, 57 * 20);
            let shown = &play(&made, travel, hz)[120..];
            let mean = shown.iter().map(|s| s.delay).sum::<u64>() / shown.len() as u64;
            let half_a_refresh = 500_000 / hz;
            assert!(mean < 2_000 + 3_200 + half_a_refresh, "{hz} Hz: {mean}");
            let share = even(shown, &made, hz);
            assert!(share > 0.95, "{hz} Hz: {share}");
        }
    }

    #[test]
    fn a_steady_stream_is_shown_at_once() {
        for hz in [60, 120, 144] {
            let made = source(60, 600);
            let shown = play(&made, |_| 2_000, hz);
            let slowest = shown.iter().map(|s| s.delay).max().unwrap();
            assert!(slowest <= 2_000 + 2 * 1_000_000 / hz, "{hz} Hz: {slowest}");
            assert_eq!(shown.len(), 600, "{hz} Hz");
        }
    }

    /// Times of a game that shows a pair of pictures every `pair` with `short`
    /// between the two.
    fn pairs(pair: u64, short: u64, count: u64) -> Vec<u64> {
        // Neither the game nor the capture is exact.
        let off = |i: u64| [0, 1_400, 300, 2_100, 900, 1_700, 200][i as usize % 7];
        (0..count)
            .map(|i| 1_003_000 + i / 2 * pair + i % 2 * short + off(i))
            .collect()
    }

    #[test]
    fn generated_pictures_get_even_distances() {
        for short in [2_000, 5_000, 9_000] {
            let made = pairs(31_000, short, 1200);
            let shown = play(&made, |_| 2_000, 144);
            let mut distances: Vec<u64> =
                shown[60..].windows(2).map(|w| w[1].at - w[0].at).collect();
            distances.sort_unstable();
            let (low, high) = (
                distances[distances.len() / 20],
                distances[distances.len() * 19 / 20],
            );
            assert!(low >= 13_000 && high <= 21_000, "{short}: {low} to {high}");
            assert!(
                shown.len() >= made.len() - 6,
                "{short}: {} shown",
                shown.len()
            );
            let slowest = shown[60..].iter().map(|s| s.delay).max().unwrap();
            assert!(slowest <= 2_000 + 15_500 + 2 * 6_945, "{short}: {slowest}");
        }
    }

    #[test]
    fn other_rhythms_are_left_alone() {
        // A pause, then several at once, as when somebody moves the pointer.
        let bursts: Vec<u64> = (0..600)
            .map(|i| 1_003_000 + i / 5 * 100_000 + i % 5 * 7_000)
            .collect();
        for made in [bursts, source(60, 600), source(144, 900)] {
            let mut pacer = Pacer::<()>::default();
            for &made in &made {
                assert_eq!(pacer.even(made as i64), made as i64);
            }
        }
    }

    #[test]
    fn a_slow_start_does_not_hold_up_the_rest() {
        // The first ten wait for the decoder. Later on there is another encoder, and
        // its first pictures wait again.
        let mut made = source(60, 200);
        made.extend(source(60, 200).iter().map(|m| m + 200 * 16_667 + 400_000));
        let travel = |i: usize| 2_000 + 135_000u64.saturating_sub(i as u64 % 200 * 14_000);
        for hz in [60, 144] {
            let shown = play(&made, travel, hz);
            let caught_up = shown.iter().filter(|s| s.picture % 200 >= 12);
            let slowest = caught_up.clone().map(|s| s.delay).max().unwrap();
            assert!(slowest <= 2_000 + 2 * 1_000_000 / hz, "{hz} Hz: {slowest}");
            assert!(caught_up.count() >= 2 * 186, "{hz} Hz");
        }
    }

    #[test]
    fn a_start_that_catches_up_slowly_does_not_either() {
        // As recorded with a PC: so many milliseconds late, the first ones hardly less
        // than the ones before.
        let late = [
            90, 89, 88, 87, 87, 86, 81, 75, 69, 63, 56, 50, 44, 38, 31, 25, 19, 13, 7, 9, 4,
        ];
        let made: Vec<u64> = (0..200)
            .map(|i: u64| 1_003_000 + i.min(5) * 2_000 + i.saturating_sub(5) * 6_944)
            .collect();
        let shown = play(
            &made,
            |i| 2_000 + late.get(i).copied().unwrap_or(0) * 1_000,
            144,
        );
        let caught_up = shown.iter().filter(|s| s.picture >= 24);
        assert!(caught_up.clone().count() >= 170);
        let slowest = caught_up.map(|s| s.delay).max().unwrap();
        assert!(slowest <= 2_000 + 2 * 6_944, "{slowest}");
    }

    #[test]
    fn the_delay_of_a_hiccup_goes_away() {
        let made = source(60, 900);
        let shown = play(&made, |i| if i == 300 { 90_000 } else { 2_000 }, 60);
        let after = shown
            .iter()
            .filter(|s| s.picture > 310 + REMEMBERED)
            .map(|s| s.delay)
            .max()
            .unwrap();
        assert!(after <= 2_000 + 2 * 16_667, "{after}");
    }

    #[test]
    fn a_slow_display_does_not_fall_behind() {
        let made = source(60, 600);
        let shown = play(&made, |_| 2_000, 50);
        let slowest = shown.iter().map(|s| s.delay).max().unwrap();
        assert!(slowest <= 2_000 + 2 * 20_000, "{slowest}");
    }

    #[test]
    fn a_phone_shows_a_steady_stream_at_once() {
        for hz in [60, 90, 120] {
            let made = source(60, 600);
            let shown = play_ahead(&made, |_| 2_000, hz, 0);
            assert_eq!(shown.len(), 600, "{hz} Hz");
            // The next time it takes something, and one refresh until that is seen.
            let slowest = shown.iter().map(|s| s.delay).max().unwrap();
            assert!(
                slowest <= 2_000 + 1_500 + 100 + 2 * 1_000_000 / hz,
                "{hz} Hz: {slowest}"
            );
        }
    }

    /// 63 pictures a second at 60 Hz: one in 20 is left out, and the others do not wait
    /// longer and longer for that.
    #[test]
    fn a_phone_with_few_refreshes_does_not_fall_behind() {
        let made: Vec<u64> = (0..1200).map(|i| 1_003_000 + i * 15_800).collect();
        let shown = &play_ahead(&made, |i| 2_000 + i as u64 * 7 % 11 * 100, 60, 0)[60..];
        let mean = shown.iter().map(|s| s.delay).sum::<u64>() / shown.len() as u64;
        assert!(mean < 2_500 + 1_500 + 2 * 16_667, "{mean}");
        let hitches = shown
            .windows(2)
            .filter(|w| w[1].at - w[0].at > 17_000)
            .count();
        assert!(hitches <= 6, "{hitches}");
    }

    #[test]
    fn a_phone_gives_generated_pictures_even_distances() {
        for (hz, off, short) in [
            (120, 0, 5_000),
            (120, 2_000, 9_000),
            (120, -3_000, 2_000),
            (60, 0, 5_000),
        ] {
            let made = pairs(34_000, short, 1200);
            let shown = &play_ahead(&made, |i| 3_000 + i as u64 * 7 % 11 * 200, hz, off)[60..];
            let mut distances: Vec<u64> = shown.windows(2).map(|w| w[1].at - w[0].at).collect();
            distances.sort_unstable();
            let at = |percent| distances[distances.len() * percent / 100];
            let (low, high) = (at(5), at(95));
            let widest = if hz == 60 { 33_334 } else { 25_001 };
            assert!(
                low >= 8_000 && high <= widest,
                "{hz} Hz, {short}: {low} to {high}"
            );
            let missing = 1200 - 60 - shown.len();
            assert!(missing <= 12, "{hz} Hz, {short}: {missing} never seen");
        }
    }

    #[test]
    fn pictures_do_not_pile_up_while_nothing_is_drawn() {
        let mut pacer = Pacer::default();
        for i in 0..100u64 {
            pacer.push(i, i * 16_667, 5_000_000 + i * 16_667);
        }
        assert_eq!(pacer.waiting.len(), MAX_WAITING);
        assert_eq!(pacer.next(9_000_000, 16_667.0), Some(99));
        assert_eq!(pacer.next(9_016_667, 16_667.0), None);
    }
}
