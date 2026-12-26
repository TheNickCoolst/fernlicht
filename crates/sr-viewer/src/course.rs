//! Goes evenly through the time of the stream: says for each refresh of the display which
//! moment belongs there, between two of the stream's pictures or after the last.
//!
//! A picture is old when it is here, and gets older until the next one comes. As long as
//! things move steadily, they are shown where they are by now: that is the lead, from 0 to
//! 1. Without it, no picture in between is older than without all this.

use std::collections::VecDeque;

use crate::pacer::LONGEST_US;

/// How many of the latest pictures are remembered, as in between.m. The pacer waits for
/// 50 ms at most.
pub const KEPT: usize = 6;
/// Worth it from so many refreshes for each picture, and as long as there are not much
/// fewer. If there is one for each, nothing has to be drawn. But already with 120 for 144,
/// every sixth step would take twice as long as the others.
pub const BEGIN: f64 = 1.05;
pub const GO_ON: f64 = 1.03;
/// The delay changes by so much of the time that passes. Nobody sees that.
const SLEW: f64 = 0.04;
/// Quicker if it is far off, so that only little of that is left after so long.
const CATCH_UP_US: f64 = 200_000.0;
/// This close to a picture of the stream, that one is shown, in microseconds.
const NEXT_TO_US: f64 = 500.0;
/// Without a lead, half of the way to the next picture is gone before that is here. Then a
/// picture gets as old as without all this, where it stays until the next one comes. To make
/// up for the time that drawing takes, it may be so much of the way.
const AHEAD: f64 = 0.5;
const AHEAD_MOST: f64 = 0.75;
/// With it, what is seen is only so much older than what the quickest picture shows when it
/// is here, on average.
pub const AGE_US: f64 = 1_000.0;
/// But things do not go on for longer than this until the next picture should be here. More
/// than a guess is no longer worth it.
const FAR_US: i64 = 24_000;
/// It may be so late before they get slower. They stop within this part of the distance.
const LATE_US: f64 = 7_000.0;
const STOP: f64 = 0.5;
/// Then they wait, for so long since the last picture or for so many times the distance. If
/// there is still none, things stand still: until twice as long they go back to where it
/// shows them.
const WAIT_US: f64 = 45_000.0;
const WAIT: f64 = 1.5;
/// Two pictures that are closer to each other than this part of the usual distance say
/// little about how quickly things move.
const SHORT: f64 = 0.5;
/// Nothing is drawn further away than this from the picture before the last one, as so many
/// times their distance.
const FURTHEST: f64 = 3.0;
/// A new picture shows where things have really gone meanwhile. That is made up for softly.
const SOFT_US: f64 = 18_000.0;

/// How long before it belongs on screen a picture is needed that was made `after` the last
/// one, if it takes `ahead` to draw with it. With the lead that is after it already.
pub fn needed_before(after: i64, ahead: i64, leads: bool) -> i64 {
    if after > LONGEST_US {
        return 0;
    }
    if leads {
        return after - FAR_US;
    }
    let after = after as f64;
    (after * (1.0 - AHEAD) - ahead as f64).max(after * (1.0 - AHEAD_MOST)) as i64
}

/// So far things have gone on when the last picture is `over`, if one comes every `usual`
/// microseconds.
fn beyond(over: f64, usual: f64, lead: f64) -> f64 {
    let least = usual * AHEAD_MOST;
    let evenly = least + (usual.min(FAR_US as f64) + LATE_US - least) * lead;
    let late = (over - evenly).clamp(0.0, usual * STOP);
    let gone = over.min(evenly) + late - late * late / (2.0 * usual * STOP);
    let wait = f64::max(WAIT_US, usual * WAIT);
    let back = (over / wait - 1.0).clamp(0.0, 1.0);
    gone * (1.0 - back * back * (3.0 - 2.0 * back))
}

/// What belongs on screen at a refresh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    /// Whatever the pacer says: nothing has to be drawn.
    Off,
    /// What is there already.
    Keep,
    /// This picture of the stream.
    Picture(u64),
    /// So far on the way to this one from the one before. More than 1 is beyond it.
    Towards(u64, f32),
}

/// What the pacer does at a refresh.
#[derive(Clone, Copy)]
pub struct Pace {
    /// So long after it was made a picture is shown, on average, in microseconds.
    pub delay_us: f64,
    /// It has another one for this refresh.
    pub another: bool,
}

#[derive(Default)]
pub struct Course {
    /// The latest pictures and when they belong on screen, by the host's clock.
    known: VecDeque<(u64, i64)>,
    /// How much later that is by ours. `None` while nothing has to be drawn.
    delay_us: Option<f64>,
    /// The last refresh.
    at_us: i64,
    seen: Option<Place>,
    /// The latest picture that was used, and the last refresh without it.
    since: (u64, i64),
    lead: f64,
}

impl Course {
    /// The next picture, without a gap from the first one until `place` says `Off`.
    pub fn push(&mut self, number: u64, even: i64) {
        // Of two that were made in a different order than they should be seen in, nobody
        // knows how things move.
        let even = self.known.back().map_or(even, |last| even.max(last.1 + 1));
        if self.known.len() >= KEPT {
            self.known.pop_front();
        }
        self.known.push_back((number, even));
    }

    /// For the refresh at `at_us`. `best` is the best delay for this here with that lead, or
    /// `None` if nothing shall be drawn any more.
    pub fn place(&mut self, at_us: i64, pacer: Pace, best: Option<f64>, lead: f64) -> Place {
        let (at, passed) = (at_us as f64, (at_us - self.at_us).max(0) as f64);
        let delay = match self.delay_us {
            Some(now) => {
                let off = best.unwrap_or(pacer.delay_us) - now;
                let changes = passed * (off.abs() / CATCH_UP_US).max(SLEW);
                now + off.clamp(-changes, changes)
            }
            // Goes on where the pacer is.
            None if best.is_some() && self.begins_at(at - pacer.delay_us) => pacer.delay_us,
            None => {
                if best.is_none() {
                    self.known.clear();
                }
                return Place::Off;
            }
        };
        // The other way round too: with a picture that is later than what is on screen, or
        // when that is the last one and everything stands still.
        let there = (delay - pacer.delay_us).abs() < NEXT_TO_US && pacer.another;
        let still = !pacer.another && self.known.back().map(|k| Place::Picture(k.0)) == self.seen;
        if best.is_none() && (there || still) {
            *self = Course::default();
            return Place::Off;
        }
        let before_us = std::mem::replace(&mut self.at_us, at_us);
        (self.delay_us, self.lead) = (Some(delay), lead);
        let place = self.at(at - delay, before_us);
        if self.seen.replace(place) == Some(place) {
            return Place::Keep;
        }
        place
    }

    fn begins_at(&self, moment: f64) -> bool {
        self.known.len() > 1 && self.known[0].1 as f64 <= moment
    }

    /// `before_us` is the last refresh.
    fn at(&mut self, moment: f64, before_us: i64) -> Place {
        let newest = self.known.len() - 1;
        let next = self
            .known
            .iter()
            .position(|&(_, even)| even as f64 > moment)
            .unwrap_or(newest);
        if next == 0 {
            return Place::Picture(self.known[0].0);
        }
        let ((before, from), (after, to)) = (self.known[next - 1], self.known[next]);
        if self.since.0 != after {
            self.since = (after, before_us);
        }
        let gap = (to - from) as f64;
        let over = moment - to as f64;
        let phase = if over > 0.0 {
            let usual = gap.max((to - self.known[0].1) as f64 / newest as f64);
            (1.0 + beyond(over, usual, self.lead) / gap.max(usual * SHORT)).min(FURTHEST)
        } else {
            1.0 + over / gap
        };
        let no_way = gap > LONGEST_US as f64;
        if phase * gap < NEXT_TO_US || phase < 1.0 && no_way {
            Place::Picture(before)
        } else if (phase - 1.0).abs() * gap < NEXT_TO_US && self.trust() >= 1.0 || no_way {
            Place::Picture(after)
        } else {
            Place::Towards(after, phase as f32)
        }
    }

    /// How much of what the latest picture has changed is seen by now. The rest is where the
    /// pictures before it have let things go.
    pub fn trust(&self) -> f32 {
        let soft = SOFT_US * self.lead;
        ((self.at_us - self.since.1) as f64 / soft.max(1.0)).min(1.0) as f32
    }

    /// The moment that is seen now, by the host's clock.
    pub fn moment(&self) -> Option<u64> {
        self.delay_us
            .map(|delay| (self.at_us as f64 - delay) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacer::Pacer;

    /// Somewhere else than the display's clock.
    const HOST_CLOCK: i64 = 77_000_000_000;
    /// How long before the refresh it is decided what to draw.
    const BEFORE: i64 = 2_000;

    struct Shown {
        at: i64,
        /// Seconds since the first picture that the one on screen stands for.
        moment: f64,
        place: Place,
    }

    /// Plays pictures made at `made` that take `travel` to arrive, on a display with `hz`,
    /// as the window does it.
    fn play(made: &[i64], travel: impl Fn(usize) -> i64, hz: i64) -> Vec<Shown> {
        play_ahead(made, travel, hz, 0.0)
    }

    fn play_ahead(made: &[i64], travel: impl Fn(usize) -> i64, hz: i64, lead: f64) -> Vec<Shown> {
        let (mut pacer, mut course) = (Pacer::default(), Course::default());
        let (mut shown, mut arrived, mut on) = (Vec::new(), 0, false);
        let mut evens = vec![0];
        let lasts = 1e6 / hz as f64;
        for tick in 0.. {
            let at = 1_000_000 + tick * 1_000_000 / hz;
            if at > made[made.len() - 1] + 200_000 {
                break;
            }
            while arrived < made.len() && made[arrived] + travel(arrived) <= at - BEFORE {
                let here = made[arrived] + travel(arrived);
                arrived += 1;
                let even = pacer.push(
                    arrived,
                    (HOST_CLOCK + made[arrived - 1]) as u64,
                    here as u64,
                );
                evens.push(even);
                if on || course.moment().is_some() {
                    course.push(arrived as u64, even);
                }
            }
            let each = pacer.refreshes_each(at as u64);
            on = each.is_some_and(|each| each >= if on { GO_ON } else { BEGIN });
            let best = on.then(|| pacer.delay_between(BEFORE, lead));
            let place = course.place(at, pacer.pace(at, lasts), best, lead);
            let given = pacer.next(at as u64, lasts);
            let moment = match place {
                Place::Off => match given {
                    Some(picture) => evens[picture] as f64,
                    None => continue,
                },
                Place::Keep => continue,
                Place::Picture(n) => evens[n as usize] as f64,
                Place::Towards(n, phase) => {
                    let (from, to) = (evens[n as usize - 1] as f64, evens[n as usize] as f64);
                    from + (to - from) * f64::from(phase)
                }
            };
            shown.push(Shown {
                at,
                moment: moment - HOST_CLOCK as f64,
                place,
            });
        }
        shown
    }

    fn source(fps: i64, count: i64) -> Vec<i64> {
        (0..count)
            .map(|i| 1_003_000 + i * 1_000_000 / fps)
            .collect()
    }

    /// The share of refreshes at which things move on by as much as time does.
    fn even(shown: &[Shown]) -> f64 {
        let good = shown.windows(2).filter(|w| {
            let (moved, passed) = (w[1].moment - w[0].moment, (w[1].at - w[0].at) as f64);
            (moved / passed - 1.0).abs() < 0.12
        });
        good.count() as f64 / (shown.len() - 1) as f64
    }

    /// How old what is on screen is on average.
    fn age(shown: &[Shown]) -> f64 {
        let last = shown.len() - 1;
        let total = (shown[last].at - shown[0].at) as f64;
        // Until the next one is there, each gets older.
        let ages = shown.windows(2).map(|w| {
            let lasts = (w[1].at - w[0].at) as f64;
            (w[0].at as f64 - w[0].moment + lasts / 2.0) * lasts
        });
        ages.sum::<f64>() / total
    }

    #[test]
    fn every_refresh_gets_its_own_picture() {
        let slow = [
            (30, 60),
            (30, 144),
            (45, 120),
            (60, 120),
            (60, 144),
            (62, 144),
            (90, 144),
        ];
        let fast = [
            (56, 60),
            (100, 120),
            (113, 120),
            (100, 144),
            (120, 144),
            (135, 144),
        ];
        for ((fps, hz), lead) in slow
            .into_iter()
            .chain(fast)
            .flat_map(|s| [(s, 0.0), (s, 0.5), (s, 1.0)])
        {
            let shown = play_ahead(
                &source(fps, fps * 12),
                |i| 2_000 + i as i64 * 7 % 5 * 100,
                hz,
                lead,
            );
            let settled = &shown[shown.len() / 3..shown.len() - hz as usize / 4];
            let share = even(settled);
            assert!(share > 0.99, "{fps} on {hz} Hz, {lead}: {share}");
            let passed = settled[settled.len() - 1].at - settled[0].at;
            let each = settled.len() as f64 / (passed as f64 / 1e6 * hz as f64);
            assert!(
                each > 0.99,
                "{fps} on {hz} Hz, {lead}: {each} for each refresh"
            );
        }
    }

    /// Things are shown where they are by now, but for what nobody can guess.
    #[test]
    fn with_the_lead_hardly_anything_is_old() {
        for (fps, hz) in [
            (45, 144),
            (60, 120),
            (60, 144),
            (62, 144),
            (90, 144),
            (120, 144),
        ] {
            let travel = |i: usize| 2_000 + i as i64 * 7 % 5 * 100;
            let shown = play_ahead(&source(fps, fps * 12), travel, hz, 1.0);
            let settled = &shown[shown.len() / 3..shown.len() - hz as usize / 4];
            let old = age(settled) - 2_000.0;
            // Those that are too slow for that are not much older.
            let most = if fps < 50 { 3_000.0 } else { 300.0 };
            assert!(
                (-300.0..most).contains(&(old - AGE_US)),
                "{fps} on {hz} Hz: {old}"
            );
        }
        let slow = play_ahead(&source(30, 360), |_| 2_000, 144, 1.0);
        let (first, last) = (slow.len() / 3, slow.len() - 36);
        for w in slow[first..last].windows(2) {
            let Place::Towards(_, phase) = w[1].place else {
                continue;
            };
            assert!(phase < 1.0 + FAR_US as f32 / 33_333.0 + 0.1, "{phase}");
        }
    }

    /// What a new picture changes is not seen at once, but before the next one comes.
    #[test]
    fn a_new_picture_comes_in_softly() {
        let pace = Pace {
            delay_us: 2_000.0 - HOST_CLOCK as f64,
            another: false,
        };
        // At every refresh after the third picture has come in.
        let trusts = |lead: f64| -> Vec<f32> {
            let mut course = Course::default();
            let mut at = |us: i64, number: u64| {
                if number > 0 {
                    course.push(number, HOST_CLOCK + number as i64 * 16_667);
                }
                let place = course.place(us, pace, Some(pace.delay_us), lead);
                assert!(
                    us < 40_000 || matches!(place, Place::Towards(..)),
                    "{place:?}"
                );
                course.trust()
            };
            at(20_000, 1);
            at(37_000, 2);
            at(47_000, 0);
            vec![at(54_000, 3), at(61_000, 0), at(68_000, 0)]
        };
        let soft = trusts(1.0);
        assert!(
            0.2 < soft[0] && soft[0] < 0.6 && soft[0] < soft[1] && soft[1] < 1.0,
            "{soft:?}"
        );
        assert_eq!((soft[2], trusts(0.0)), (1.0, vec![1.0; 3]));
    }

    /// Without it a picture gets older until the next one comes. Drawn ones do not, so
    /// waiting a little longer for them costs nothing.
    #[test]
    fn what_is_seen_is_no_older_than_without() {
        for (fps, hz) in [(30, 144), (60, 120), (60, 144), (100, 120), (120, 144)] {
            let made = source(fps, fps * 12);
            let travel = |i: usize| 2_000 + i as i64 * 7 % 5 * 100;
            let drawn = play(&made, travel, hz);
            let settled = &drawn[drawn.len() / 3..drawn.len() - hz as usize / 4];

            let mut pacer = Pacer::default();
            let (mut shown, mut arrived) = (Vec::new(), 0);
            for tick in 0..(made[made.len() - 1] - 1_000_000) * hz / 1_000_000 {
                let at = 1_000_000 + tick * 1_000_000 / hz;
                while arrived < made.len() && made[arrived] + travel(arrived) <= at {
                    let here = made[arrived] + travel(arrived);
                    pacer.push(
                        made[arrived],
                        (HOST_CLOCK + made[arrived]) as u64,
                        here as u64,
                    );
                    arrived += 1;
                }
                if let Some(made) = pacer.next(at as u64, 1e6 / hz as f64) {
                    shown.push(Shown {
                        at,
                        moment: made as f64,
                        place: Place::Off,
                    });
                }
            }
            let (with, without) = (age(settled), age(&shown[60..]));
            let more = if fps * 3 > hz * 2 { 500.0 } else { 1_500.0 };
            assert!(
                with < without + more,
                "{fps} on {hz} Hz: {with} instead of {without}"
            );
        }
    }

    #[test]
    fn a_late_picture_does_not_stop_anything() {
        // With the lead they may even be later: things only get slower after a while.
        for (late, lead) in [(5_500, 0.0), (8_000, 1.0)] {
            let travel = |i: usize| if i % 40 == 39 { late } else { 2_000 };
            let shown = play_ahead(&source(60, 900), travel, 144, lead);
            let share = even(&shown[600..shown.len() - 60]);
            assert!(share > 0.98, "{late}: {share}");
        }
    }

    /// The first pictures wait for the decoder. What is seen afterwards is not older for it.
    #[test]
    fn a_slow_start_is_soon_forgotten() {
        let made = source(60, 600);
        let quick = play(&made, |_| 2_000, 120);
        let slow = play(&made, |i| 2_000 + (300_000 - i as i64 * 5_000).max(0), 120);
        let since = |shown: Vec<Shown>| -> Vec<Shown> {
            shown
                .into_iter()
                .filter(|s| (2_600_000..10_000_000).contains(&s.at))
                .collect()
        };
        let (quick, slow) = (since(quick), since(slow));
        assert!(slow.iter().any(|s| matches!(s.place, Place::Towards(..))));
        assert!(
            (age(&slow) - age(&quick)).abs() < 1_000.0,
            "{} {}",
            age(&slow),
            age(&quick)
        );
        let oldest = slow
            .iter()
            .map(|s| s.at as f64 - s.moment)
            .fold(0.0, f64::max);
        assert!(oldest < 30_000.0, "{oldest}");
    }

    /// Neither the game nor the network is exact. Whatever they do, nothing jumps back.
    #[test]
    fn a_restless_game_moves_evenly_too() {
        let some = |i: i64, seed: i64, most: i64| (i * seed + i * i % 97 * 31) % 101 * most / 100;
        for ((pair, short), lead) in [
            ((33_333, 16_667), 0.0),
            ((31_000, 5_000), 0.0),
            ((33_333, 16_667), 1.0),
            ((31_000, 5_000), 1.0),
        ] {
            let made: Vec<i64> = (0..1200)
                .map(|i| 1_003_000 + i / 2 * pair + i % 2 * short + some(i / 2, 37, 6_000))
                .collect();
            let shown = play_ahead(&made, |i| 2_000 + some(i as i64, 53, 5_000), 144, lead);
            let settled = &shown[shown.len() / 5..shown.len() - 60];
            let share = even(settled);
            assert!(share > 0.8, "{short} of {pair}, {lead}: {share}");
            for w in settled.windows(2) {
                let moved = w[1].moment - w[0].moment;
                assert!(
                    moved > -1_000.0,
                    "{short} of {pair}, {lead}: {moved} at {}",
                    w[1].at
                );
            }
        }
    }

    #[test]
    fn fast_streams_and_single_pictures_are_left_alone() {
        let bursts: Vec<i64> = (0..600)
            .map(|i| 1_003_000 + i / 5 * 150_000 + i % 5 * 7_000)
            .collect();
        // As many as the display shows, now a little earlier, now a little later.
        let restless = |fps| {
            source(fps, 10 * fps)
                .iter()
                .zip(0..)
                .map(|(m, i)| m + i * i % 97 * 30)
                .collect()
        };
        for (made, hz) in [
            (source(144, 1440), 144),
            (restless(144), 144),
            (restless(60), 60),
            (bursts, 144),
        ] {
            let shown = play(&made, |_| 2_000, hz);
            assert!(shown.iter().all(|s| s.place == Place::Off), "{hz} Hz");
        }
    }

    /// The game stands still for a moment: what is on screen then is what it has made last,
    /// not where things would have gone.
    #[test]
    fn a_pause_ends_with_the_last_picture() {
        let mut made = source(60, 300);
        let pause = 1_000_000;
        made.extend(source(60, 300).iter().map(|m| m + 299 * 16_667 + pause));
        for lead in [0.0, 1.0] {
            let shown = play_ahead(&made, |_| 2_000, 144, lead);
            let last = (made[299] + 110_000, made[299] + pause);
            let before = shown.iter().rfind(|s| s.at < last.1).unwrap();
            assert!(
                before.at < last.0,
                "{lead}: still changes {} later",
                before.at - made[299]
            );
            assert_eq!(before.moment, made[299] as f64);
            // Until then nothing goes far, and nothing jumps.
            for w in shown
                .windows(2)
                .filter(|w| w[1].at > made[299] && w[1].at < last.0)
            {
                let (ahead, moved) = (w[1].moment - made[299] as f64, w[1].moment - w[0].moment);
                assert!(ahead < 30_000.0, "{lead}: {ahead} ahead");
                assert!(moved.abs() < 8_000.0, "{lead}: moves by {moved}");
            }
            // And afterwards it goes on.
            let share = even(&shown[shown.len() - 400..shown.len() - 60]);
            assert!(share > 0.99, "{lead}: {share}");
        }
    }

    /// Nobody sees when it begins or ends: things never go back, and never jump.
    #[test]
    fn it_begins_and_ends_unnoticed() {
        let mut made = source(60, 400);
        let last = made[399];
        made.extend((1..600).map(|i| last + i * 1_000_000 / 140));
        for lead in [0.0, 1.0] {
            let shown = play_ahead(&made, |_| 2_000, 144, lead);
            assert!(shown.iter().any(|s| matches!(s.place, Place::Towards(..))));
            assert_eq!(shown[shown.len() - 1].place, Place::Off);
            for w in shown.windows(2) {
                let moved = w[1].moment - w[0].moment;
                assert!(
                    (-1.0..=30_000.0).contains(&moved),
                    "{lead}: {moved} at {}",
                    w[1].at
                );
            }
        }
    }
}
