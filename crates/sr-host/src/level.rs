//! Finds out by itself how much data the video should take.
//!
//! There are five [`Level`]s. The client says which one is the best it wants, for
//! mobile data costs money, and this module looks for the best one of those that
//! the network carries. It goes down as soon as the network carries too little, and
//! back up as soon as the client has seen that it carries more. As long as nobody
//! knows, it tries the next better one from time to time. Any step up begins with
//! hardly more data than before, so one that fails does not make the picture stall.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sr_core::{Codec, Level};
use sr_proto::control::Thrift;

/// What a level comes to. All data rates are for AV1 at 1080p.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowance {
    /// What a game usually takes, in kbit/s, at 60 pictures a second or `pace`.
    usual_kbps: u32,
    /// It never takes more, whatever the game shows. 0 if that is not limited.
    most_kbps: u32,
    /// Pictures a second at most, 0 for as many as the client wants.
    pub pace: u32,
    /// So many small pictures may sharpen what has just come to a stop.
    pub touches: u32,
    /// The sound in kbit/s, and how much of it goes into a packet. Each one has a
    /// header, so longer ones save more than a lower quality does.
    pub sound_kbps: u32,
    /// See `sound_kbps`.
    pub sound_ms: u8,
    /// Few packets that get lost are no reason to send more of them.
    pub sparing: bool,
}

/// What `level` comes to.
pub fn allowance(level: Level) -> Allowance {
    let (usual_kbps, most_kbps, pace, touches) = match level {
        Level::Quality => (9_000, 0, 0, 40),
        Level::Balanced => (6_000, 0, 0, 40),
        Level::Saving => (3_500, 0, 0, 40),
        Level::Ultra => (1_400, 3_000, 30, 24),
        Level::Extreme => (600, 1_200, 20, 14),
    };
    let (sound_kbps, sound_ms) = match level {
        Level::Quality | Level::Balanced => (512, 10),
        Level::Saving => (96, 20),
        Level::Ultra => (64, 20),
        Level::Extreme => (32, 40),
    };
    Allowance {
        usual_kbps,
        most_kbps,
        pace,
        touches,
        sound_kbps,
        sound_ms,
        sparing: level >= Level::Ultra,
    }
}

/// What the video is made of, which decides how much data a level takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// In pixels.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// Pictures a second.
    pub fps: u32,
    /// How they are encoded.
    pub codec: Codec,
}

impl Shape {
    /// How much more data it takes than 1080p with AV1, apart from the rate.
    fn weight(self) -> f64 {
        let pixels = f64::from(self.width) * f64::from(self.height) / (1920.0 * 1080.0);
        // Twice the pixels need less than twice the bits: neighbours are more alike.
        let codec = match self.codec {
            Codec::Av1 => 1.0,
            Codec::Hevc => 1.4,
            Codec::H264 => 2.0,
        };
        pixels.powf(0.8) * codec
    }

    /// What a game usually takes at `level`, in kbit/s.
    fn usual(self, level: Level) -> f64 {
        let a = allowance(level);
        let full = if a.pace > 0 { a.pace } else { 60 };
        // Half the pictures take two thirds of the data: more changes between them.
        let rate = f64::from(self.paced(level)) / f64::from(full);
        f64::from(a.usual_kbps) * rate.sqrt() * self.weight()
    }

    /// With less than this a more sparing level looks better.
    fn least(self, level: Level) -> f64 {
        if level == Level::Extreme {
            return 0.0; // there is none
        }
        self.usual(level) * 0.6
    }

    /// How many pictures a second there are at `level`.
    pub fn paced(self, level: Level) -> u32 {
        match allowance(level).pace {
            0 => self.fps,
            pace => self.fps.min(pace),
        }
        .max(1)
    }

    /// The most that the video takes at `level`, in kbit/s. 0 if that is not
    /// limited.
    pub fn most(self, level: Level) -> u32 {
        (f64::from(allowance(level).most_kbps) * self.weight()) as u32
    }
}

/// How long the network has to carry too little before the level goes down, and if
/// it is less than this part of what it takes.
const SHORT: Duration = Duration::from_secs(2);
const FAR_TOO_SHORT: Duration = Duration::from_secs(1);
const FAR: f64 = 0.4;
/// First and longest wait before the next better level is tried.
const CALM: Duration = Duration::from_secs(8);
const MAX_CALM: Duration = Duration::from_secs(300);
/// When the client wants something better all of a sudden, it is on another
/// network: no reason to wait.
const SOON: Duration = Duration::from_secs(2);
/// A step up that is taken back within this time was one too many.
const TOO_EARLY: Duration = Duration::from_secs(30);
/// So long the client gets to find out whether the network carries more than it
/// has had to so far.
const TRIAL: Duration = Duration::from_secs(6);
/// During it the data rate grows by this much every second.
const GROWTH: f64 = 1.25;
/// If the network is known to carry it, by this much, and the next step up may be
/// so long after.
const SURE_GROWTH: f64 = 2.0;
const SURE_TRIAL: Duration = Duration::from_secs(3);
/// The part of what a level usually takes that it begins with.
const BEGINNING: f64 = 0.3;
/// How long the network has to carry a lot more until that is believed, if it was
/// over soon the last time. Twice as long each time.
const PROOF: Duration = Duration::from_secs(4);
const MAX_PROOF: Duration = Duration::from_secs(60);
/// A scene can be calm for some time. This is how far back that counts.
const RECENT: usize = 10;

/// A step up.
#[derive(Debug, Clone, Copy)]
struct Try {
    at: Instant,
    /// The limit for it at `since`, in kbit/s, and by how much it grows every second.
    kbps: f64,
    since: Instant,
    growth: f64,
    /// What the network was known to carry then, 0 without a limit.
    limit: u32,
}

impl Try {
    /// The limit for it now, in kbit/s.
    fn reaches(&self, now: Instant) -> f64 {
        self.kbps * self.growth.powf((now - self.since).as_secs_f64())
    }

    fn is_sure(&self) -> bool {
        self.growth == SURE_GROWTH
    }

    /// The network is known to carry it by now.
    fn confirm(&mut self, now: Instant) {
        if !self.is_sure() {
            (self.kbps, self.since, self.growth) = (self.reaches(now), now, SURE_GROWTH);
        }
    }
}

/// Looks for the best level that the network carries.
#[derive(Debug, Clone)]
pub struct Chooser {
    /// The host's own setting; without one the level is found out.
    fixed: Option<Level>,
    /// What the client said last. Older ones say nothing.
    asked: Option<Thrift>,
    /// Whether the encoder changes the level while it runs. If it has to start
    /// again for that, only what the client wants is worth it.
    nimble: bool,
    shape: Shape,
    level: Level,
    /// Since when the network has carried too little for it, and the most it
    /// has carried meanwhile.
    short: Option<(Instant, u32)>,
    tried: Option<Try>,
    /// The next step up may be then, and so long after another one failed.
    next: Instant,
    calm: Duration,
    /// What the network carried when the level went down last. When it is a lot more
    /// all of a sudden there is no reason to wait for `next`.
    lowered: Option<u32>,
    /// Since when it has been a lot more, and for how long that has to last.
    risen: Option<Instant>,
    proof: Duration,
    /// What it carried a second ago, 0 if that is not known.
    before: u32,
    /// What the pictures took of late, second by second.
    used: VecDeque<u32>,
}

impl Chooser {
    /// Begin with what the host is set to and what the client has said so far.
    pub fn new(
        fixed: Option<Level>,
        asked: Option<Thrift>,
        nimble: bool,
        shape: Shape,
        now: Instant,
    ) -> Chooser {
        let mut chooser = Chooser {
            fixed,
            asked,
            nimble,
            shape,
            level: Level::Balanced,
            short: None,
            tried: None,
            next: now + CALM,
            calm: CALM,
            lowered: None,
            risen: None,
            proof: Duration::ZERO,
            before: 0,
            used: VecDeque::new(),
        };
        let (best, automatic) = chooser.best();
        chooser.level = if automatic {
            best.max(Level::Balanced)
        } else {
            best
        };
        chooser
    }

    /// The level to be at.
    pub fn level(&self) -> Level {
        self.level
    }

    /// The best level there may be, and whether to look for a more sparing one if
    /// the network demands it. Otherwise it is this one.
    fn best(&self) -> (Level, bool) {
        let most = match self.asked {
            Some(t) if !t.automatic => return (t.level, false),
            Some(t) => t.level,
            None => Level::Balanced,
        };
        match self.fixed {
            // The client pays for its mobile data.
            Some(level) => (level.max(most), false),
            None if self.nimble => (most, true),
            None => (most.max(Level::Balanced), false),
        }
    }

    /// What to tell the client.
    pub fn told(&self) -> (Level, bool) {
        let chosen = self.asked.is_some_and(|t| !t.automatic) || self.fixed.is_some();
        (self.level, !chosen)
    }

    /// Whether the client knows about levels at all.
    pub fn is_asked(&self) -> bool {
        self.asked.is_some()
    }

    /// The video has changed.
    pub fn adapt(&mut self, nimble: bool, shape: Shape, now: Instant) {
        if (self.nimble, self.shape) != (nimble, shape) {
            (self.nimble, self.shape) = (nimble, shape);
            self.used.clear();
            self.settle(now);
        }
    }

    /// The client says what it wants.
    pub fn ask(&mut self, wanted: Thrift, now: Instant) {
        let before = self.best().0;
        self.asked = Some(wanted);
        if self.best().0 < before {
            self.calm = CALM;
            self.next = now + SOON;
        }
        self.settle(now);
    }

    /// Do at once what is wanted, as far as that is certain.
    fn settle(&mut self, now: Instant) {
        let (best, automatic) = self.best();
        if !automatic || self.level < best {
            self.go(best, 0, now);
        }
    }

    fn go(&mut self, level: Level, limit: u32, now: Instant) {
        if level == self.level {
            return;
        }
        let busy = self.busy();
        let mut kbps = self.shape.usual(level) * BEGINNING;
        let mut growth = GROWTH;
        if self.has_room(level, limit) {
            // It may be several steps at once, and what is known may be wrong.
            kbps = kbps.min((busy * 2.0).max(self.shape.usual(self.level) * 0.6));
            growth = SURE_GROWTH;
        }
        self.tried = (level < self.level).then_some(Try {
            at: now,
            kbps: kbps.max(busy * 1.1),
            since: now,
            growth,
            limit,
        });
        self.level = level;
        self.short = None;
        self.used.clear();
    }

    /// Whether the network is known to carry `level` well: nothing is known against
    /// it if there is no `limit`.
    fn has_room(&self, level: Level, limit: u32) -> bool {
        limit == 0 || f64::from(limit) >= self.shape.least(level) * 1.3
    }

    /// The most that the pictures took during one of the last seconds.
    fn busy(&self) -> f64 {
        self.used.iter().max().copied().unwrap_or(0).into()
    }

    /// Nothing got through for a while, and now it does again. What was just being
    /// tried has not failed because of that.
    pub fn resume(&mut self) {
        (self.short, self.tried) = (None, None);
    }

    /// To be called once a second. The network carries `limit`, 0 if that is not
    /// known, and the pictures took `used`, if there were as many as there may be;
    /// both in kbit/s. Returns whether the level has changed.
    pub fn look(&mut self, limit: u32, used: Option<u32>, now: Instant) -> bool {
        if let Some(used) = used {
            self.used.push_back(used);
            if self.used.len() > RECENT {
                self.used.pop_front();
            }
        }
        let (best, automatic) = self.best();
        if !automatic {
            return false;
        }
        let before = self.level;
        // They took it under the limit from before, if that has just changed.
        let bound = match (limit, std::mem::replace(&mut self.before, limit)) {
            (_, 0) => limit,
            (_, before) => limit.min(before),
        };
        let full = |used: f64| bound > 0 && used >= f64::from(bound) * 0.75;
        let too_little = limit > 0 && f64::from(limit) < self.shape.least(self.level);
        let more = |&before: &u32| limit == 0 || limit / 2 >= before;
        self.risen = match self.lowered.as_ref().is_some_and(more) {
            true => self.risen.or(Some(now)),
            false => None,
        };
        if too_little && full(used.unwrap_or(0).into()) {
            let (since, most) = self.short.unwrap_or((now, limit));
            let most = most.max(limit);
            self.short = Some((since, most));
            // It may carry more than it has had to. The client is just about to
            // find out, unless it has already found that it is less.
            let wait = match self.tried {
                Some(t) if t.limit > 0 && limit >= t.limit => {
                    (t.at + TRIAL).saturating_duration_since(since).max(SHORT)
                }
                _ if f64::from(most) < self.shape.least(self.level) * FAR => FAR_TOO_SHORT,
                _ => SHORT,
            };
            if now - since >= wait {
                self.lower(most, now);
            }
        } else {
            self.short = None;
            if self.has_room(self.level, limit) {
                if let Some(t) = &mut self.tried {
                    t.confirm(now);
                    self.next = self.next.min(t.since + SURE_TRIAL);
                }
            }
            let news = self.risen.is_some_and(|at| now - at >= self.proof);
            if self.level > best && (now >= self.next || news) {
                self.raise(limit, full(self.busy()), now);
            }
        }
        if self.level != before {
            log::info!(
                "level: {before} -> {} (the network carries {limit} kbit/s, 0 is unknown; \
                 the pictures took {})",
                self.level,
                used.unwrap_or(0)
            );
        }
        self.level != before
    }

    fn lower(&mut self, limit: u32, now: Instant) {
        let failed = self.tried.is_some_and(|t| now - t.at < TOO_EARLY);
        self.proof = if failed && self.tried.is_some_and(|t| t.is_sure()) {
            (self.proof * 2).clamp(PROOF, MAX_PROOF)
        } else {
            Duration::ZERO
        };
        self.lowered = Some(limit);
        self.calm = if failed {
            (self.calm * 2).min(MAX_CALM)
        } else {
            CALM
        };
        self.next = now + self.calm;
        let enough = |level: &Level| f64::from(limit) >= self.shape.least(*level);
        let level = Level::ALL
            .into_iter()
            .filter(|&l| l > self.level)
            .find(enough)
            .unwrap_or(Level::Extreme);
        self.go(level, limit, now);
    }

    fn raise(&mut self, limit: u32, full: bool, now: Instant) {
        let best = self.best().0;
        // After a hole there is no reason to go back step by step.
        let known = Level::ALL
            .into_iter()
            .filter(|&l| l >= best && l < self.level)
            .find(|&l| self.has_room(l, limit));
        let Some(better) = known.or_else(|| self.level.better().filter(|_| !full)) else {
            return;
        };
        self.go(better, limit, now);
        self.lowered = None;
        // If all goes well it can go on when this one has shown what it takes.
        self.next = now
            + if known.is_some() {
                SURE_TRIAL
            } else {
                self.calm
            };
    }

    /// The most that the video may take now, in kbit/s, apart from what the network
    /// carries. 0 if there is nothing to say against more.
    pub fn most(&self, now: Instant) -> u32 {
        let most = self.shape.most(self.level);
        let Some(t) = self.tried else {
            return most;
        };
        let kbps = t.reaches(now);
        if kbps >= self.shape.usual(self.level) * 2.0 || most > 0 && kbps >= f64::from(most) {
            return most;
        }
        kbps as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: Shape = Shape {
        width: 1920,
        height: 1080,
        fps: 60,
        codec: Codec::Av1,
    };

    fn best(level: Level) -> Option<Thrift> {
        Some(Thrift {
            level,
            automatic: true,
            ..Thrift::default()
        })
    }

    /// A line that carries `kbps`, and a client that finds out about it as
    /// `sr-viewer` does: it notices at once when it is too much, and allows ten
    /// percent more now and then where there is a use for it.
    struct Road {
        chooser: Chooser,
        now: Instant,
        carries: f64,
        limit: f64,
        /// What this game takes, compared to a usual one.
        busy: f64,
        /// Seconds in which more was sent than the line carries.
        jams: u32,
        /// By how much at worst.
        worst: f64,
        history: Vec<Level>,
        next_raise: u32,
    }

    impl Road {
        fn new(carries: f64, asked: Option<Thrift>) -> Road {
            let now = Instant::now();
            Road {
                chooser: Chooser::new(None, asked, true, GAME, now),
                now,
                carries,
                limit: 0.0,
                busy: 1.0,
                jams: 0,
                worst: 0.0,
                history: Vec::new(),
                next_raise: 0,
            }
        }

        fn run(&mut self, seconds: u32) -> Level {
            for _ in 0..seconds {
                self.now += Duration::from_secs(1);
                let wanted = GAME.usual(self.chooser.level()) * self.busy;
                let most = f64::from(self.chooser.most(self.now));
                let bounds = [self.limit, most].into_iter().filter(|&b| b > 0.0);
                let sent = bounds.fold(wanted, f64::min);
                self.next_raise = self.next_raise.saturating_sub(1);
                if sent > self.carries {
                    self.jams += 1;
                    self.worst = self.worst.max(sent / self.carries);
                    self.limit = self.carries * 0.92;
                    self.next_raise = 5;
                } else if self.limit > 0.0 && self.next_raise == 0 && sent >= self.limit * 0.7 {
                    self.limit *= 1.1;
                    if self.limit >= 15_000.0 {
                        self.limit = 0.0;
                    }
                }
                let used = Some(sent as u32);
                self.chooser.look(self.limit as u32, used, self.now);
                self.history.push(self.chooser.level());
            }
            self.chooser.level()
        }

        /// How often the level has changed.
        fn changes(&self) -> usize {
            self.history.windows(2).filter(|w| w[0] != w[1]).count()
        }
    }

    #[test]
    fn a_good_line_gets_the_best_picture_step_by_step() {
        let mut road = Road::new(50_000.0, best(Level::Quality));
        assert_eq!(road.chooser.level(), Level::Balanced);
        assert_eq!(road.run(6), Level::Balanced);
        assert_eq!(road.run(4), Level::Quality);
        assert_eq!(road.run(600), Level::Quality);
        assert_eq!((road.changes(), road.jams), (1, 0));
        assert_eq!(road.chooser.most(road.now), 0);
    }

    #[test]
    fn a_weak_line_gets_what_it_carries() {
        for (carries, expected) in [
            (4_500.0, Level::Balanced),
            (3_000.0, Level::Saving),
            (1_600.0, Level::Ultra),
            (600.0, Level::Extreme),
        ] {
            let mut road = Road::new(carries, best(Level::Quality));
            assert_eq!(road.run(8), expected, "{carries}");
            // It keeps trying, but less and less often.
            road.run(3_600);
            let at = |l| road.history.iter().filter(|&&h| h == l).count();
            assert!(at(expected) > 3_000, "{carries}: {}", at(expected));
            assert!(road.changes() < 50, "{carries}: {}", road.changes());
        }
    }

    #[test]
    fn a_try_that_fails_hardly_shows() {
        let mut road = Road::new(1_600.0, best(Level::Quality));
        road.run(10);
        (road.jams, road.worst) = (0, 0.0);
        road.run(600);
        assert!(road.worst <= 1.25, "{}", road.worst);
        assert!(road.jams < 40, "{}", road.jams);
    }

    #[test]
    fn a_line_that_recovers_is_used_again() {
        let mut road = Road::new(700.0, best(Level::Quality));
        assert_eq!(road.run(28), Level::Extreme);
        road.carries = 40_000.0;
        assert_eq!(road.run(120), Level::Quality);
    }

    #[test]
    fn a_tunnel_is_no_failure() {
        let mut road = Road::new(50_000.0, best(Level::Quality));
        assert_eq!(road.run(9), Level::Quality);
        // In the middle of the step up nothing gets through, and then little at first.
        let (mut chooser, now) = (road.chooser, road.now);
        let mut second = 0;
        let mut look = |chooser: &mut Chooser, limit| {
            second += 1;
            chooser.look(limit, Some(limit), now + Duration::from_secs(second));
            chooser.level()
        };
        chooser.resume();
        let levels = [300, 300, 0].map(|limit| look(&mut chooser, limit));
        let (good, bad) = (Level::Quality, Level::Extreme);
        assert_eq!(levels, [good, bad, good]);
        // Without a hole it is one, and the next time a good line has to last. Then
        // twice as long.
        for wait in [4, 8] {
            let fall = [300; 2].map(|limit| look(&mut chooser, limit));
            assert_eq!(fall, [good, bad]);
            for _ in 0..wait {
                assert_eq!(look(&mut chooser, 5_000), bad);
            }
            assert_eq!(look(&mut chooser, 0), good);
        }
    }

    #[test]
    fn a_step_up_begins_with_little_even_if_nothing_moved() {
        let mut road = Road::new(1.0, best(Level::Quality));
        let now = road.now;
        for (second, limit) in [(1, 200), (2, 200), (3, 0)] {
            let used = if limit > 0 { 200 } else { 0 };
            road.chooser
                .look(limit, Some(used), now + Duration::from_secs(second));
        }
        assert_eq!(road.chooser.level(), Level::Quality);
        let first = road.chooser.most(now + Duration::from_secs(3));
        assert!((300..1_000).contains(&first), "{first}");
    }

    #[test]
    fn a_slow_start_is_not_drawn_out() {
        // The limit rises all the time, but it stays far too low.
        let mut chooser = Road::new(1.0, best(Level::Quality)).chooser;
        let now = chooser.next - CALM;
        for (second, limit) in [(1, 200), (2, 200), (3, 390), (4, 450)] {
            let used = if second == 3 { 190 } else { limit };
            chooser.look(limit, Some(used), now + Duration::from_secs(second));
        }
        assert_eq!(chooser.level(), Level::Extreme);
    }

    #[test]
    fn mobile_data_is_not_spent_on_a_better_picture() {
        let mut road = Road::new(80_000.0, best(Level::Ultra));
        assert_eq!(road.chooser.level(), Level::Ultra);
        assert_eq!(road.run(1_000), Level::Ultra);
        // Nor on a game that takes more than usual.
        road.busy = 5.0;
        road.run(10);
        assert_eq!(road.chooser.most(road.now), 3_000);
        // At home again: no long wait.
        road.busy = 1.0;
        let now = road.now;
        road.chooser.ask(best(Level::Quality).unwrap(), now);
        assert_eq!(road.chooser.level(), Level::Ultra);
        assert_eq!(road.run(25), Level::Quality);
        // And out of the house at once.
        let now = road.now;
        road.chooser.ask(best(Level::Extreme).unwrap(), now);
        assert_eq!(road.chooser.level(), Level::Extreme);
    }

    #[test]
    fn what_somebody_has_chosen_stays() {
        let now = Instant::now();
        let chosen = |level| {
            Some(Thrift {
                level,
                automatic: false,
                ..Thrift::default()
            })
        };
        let level = |fixed, asked, nimble| {
            let mut c = Chooser::new(fixed, asked, nimble, GAME, now);
            for s in 1..60 {
                c.look(300, Some(300), now + Duration::from_secs(s));
            }
            (c.level(), c.told().1)
        };
        // On the device, even on a line that is too weak for it.
        for l in Level::ALL {
            assert_eq!(level(Some(Level::Ultra), chosen(l), true), (l, false));
            assert_eq!(level(None, chosen(l), false), (l, false));
        }
        // On the host, unless that costs the client more than it wants.
        let saving = Some(Level::Saving);
        assert_eq!(
            level(saving, best(Level::Quality), true),
            (Level::Saving, false)
        );
        assert_eq!(
            level(saving, best(Level::Ultra), true),
            (Level::Ultra, false)
        );
        assert_eq!(level(saving, None, true), (Level::Saving, false));
        // An encoder that would have to start again for it stays as it is.
        assert_eq!(
            level(None, best(Level::Quality), false),
            (Level::Balanced, true)
        );
        assert_eq!(
            level(None, best(Level::Extreme), false),
            (Level::Extreme, true)
        );
    }

    #[test]
    fn a_client_that_says_nothing_gets_no_more_than_before() {
        let mut road = Road::new(80_000.0, None);
        assert_eq!(road.run(1_000), Level::Balanced);
        assert!(!road.chooser.is_asked());
        road.carries = 1_600.0;
        assert_eq!(road.run(10), Level::Ultra);
    }

    #[test]
    fn a_calm_scene_is_no_reason_for_less() {
        // The line carries far less than usual games take, but this one makes do.
        let mut road = Road::new(2_000.0, best(Level::Balanced));
        road.busy = 0.2;
        road.limit = 1_800.0;
        assert_eq!(road.run(300), Level::Balanced);
        assert_eq!(road.changes(), 0);
    }

    #[test]
    fn a_level_takes_more_for_more_pixels_and_older_codecs() {
        let least = |shape: Shape| shape.least(Level::Balanced);
        assert_eq!(least(GAME), 3_600.0);
        let uhd = Shape {
            width: 3840,
            height: 2160,
            ..GAME
        };
        assert!((10_000.0..12_000.0).contains(&least(uhd)));
        let old = Shape {
            codec: Codec::H264,
            ..GAME
        };
        assert_eq!(least(old), 7_200.0);
        let slow = Shape { fps: 15, ..GAME };
        assert_eq!(least(slow), 1_800.0);
        assert_eq!(slow.usual(Level::Extreme), 600.0 * 0.75f64.sqrt());
        assert_eq!(
            (slow.paced(Level::Ultra), GAME.paced(Level::Ultra)),
            (15, 30)
        );
        // Each level takes less than the one before.
        for pair in Level::ALL.windows(2) {
            assert!(GAME.usual(pair[1]) < GAME.usual(pair[0]) * 0.7);
            let (a, b) = (allowance(pair[0]), allowance(pair[1]));
            assert!(b.sound_kbps <= a.sound_kbps && b.touches <= a.touches);
        }
    }
}
