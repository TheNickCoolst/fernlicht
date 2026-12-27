//! Finds out how much video the network carries, while it is carrying it.
//!
//! Every packet says when it was made. On a line with room to spare they all
//! take about the same time. When the host sends more than the line carries,
//! they queue up on the way and each one comes later than the one before. That
//! shows within a tenth of a second, long before anything gets lost, and the
//! speed at which queued packets come in is just what the line carries.
//!
//! The packets of one picture are sent all at once. So the speed at which they
//! come in is what the line does at best, even if little is sent, and a picture
//! that only trickles in tells that it has become slower before the queue does.
//! It may have been held up by something else, though, and then those after it
//! come in time.
//!
//! What gets lost over a long way comes too late when it is sent again. So the
//! host is told how much that is, and sends something in reserve.
//!
//! As long as everything comes in time there is no limit, and nothing happens
//! here.

use std::collections::VecDeque;

use sr_proto::control::Network;
use sr_transport::config::SLOW_FEEDBACK_US;
use sr_transport::{FeedbackRecord, Least};

/// Time is cut into slices of this length.
const SLICE_US: u64 = 10_000;
/// How far back they go.
const SLICES: usize = 100;
/// How long packets have to come late before that is taken for a queue. One
/// that came in time within this span shows that there is none.
const WINDOW: u64 = 12;
/// And how late at least. Clients can hide a delay of 50 ms.
const LATE_US: i64 = 18_000;
/// Half that time is enough if the newest packets are this late and the queue
/// grows as fast as [`SUDDEN`], in µs per µs. Then a lot more is sent than comes
/// through, and every moment counts.
const SUDDEN_US: i64 = 20_000;
const SUDDEN: f64 = 0.5;
/// What a host needs to obey, apart from the way there.
const REACTION_US: f64 = 30_000.0;
/// The host begins with this in kbit/s, until its first picture has shown how
/// fast the line is. Without a limit that alone could block a slow one.
const START_KBPS: f64 = 4_000.0;
/// Leave room for sound and the tunnel on a long 2 Mbit/s path.
const CAUTIOUS_KBPS: f64 = 1_500.0;
/// When to stop waiting for a picture large enough to measure the line.
const START_US: u64 = 1_000_000;
/// When packets come in at less than this part of the speed at which they are
/// sent, and have for this long, the line is no longer the same.
const COLLAPSED: f64 = 0.4;
const COLLAPSED_US: u64 = 14_000;
/// It takes twice as long to tell if it is only this.
const TOO_SLOW: f64 = 0.8;
/// Packets that a slow line lets through one by one come in evenly. Those that
/// something else held up come in late and then all together.
const EVEN: f64 = 0.62;
/// If a picture soon after that is not late, it meant nothing. This is how soon.
const DOUBT_US: u64 = 50_000;
/// Then it takes longer to be sure the next time, for a while.
const WARY_US: u64 = 60_000_000;
/// Packets that have waited this long are stuck, however few of them come in. That is
/// a line with hardly any reception, and all that is sent now would only make it take
/// longer until there is a picture again. For so many slices at least.
const STUCK_US: i64 = 400_000;
const STUCK: u64 = 15;
/// Below this there is none.
const EMPTY_US: i64 = 8_000;
/// Nor is there if no video comes in for this long. What queues up comes in
/// without a break.
const SILENT_US: u64 = 40_000;
/// A queue that is gone by then needs no help.
const SOON_US: f64 = 400_000.0;
/// Packets lost of a thousand that mean, together with a queue, that it is full.
const OVERFLOW: u32 = 30;
/// Packets lost of a thousand that are too many in any case.
const TOO_MANY_LOST: u32 = 120;
/// A picture that takes this long to come in makes the next ones wait.
const SLOW_US: u64 = 50_000;
/// The part of what the line carries that may be used, so that a queue can
/// shrink, and what is used at once when the line has become faster.
const SHARE: f64 = 0.92;
const AT_ONCE: f64 = 0.7;
/// A queue as long as this is reason enough to send as good as nothing.
const DREADFUL_US: f64 = 250_000.0;
/// First and longest wait before trying whether the line carries more than it
/// did when it was too much.
const PATIENCE_US: u64 = 5_000_000;
const MAX_PATIENCE_US: u64 = 120_000_000;
/// With a limit this low, in kbit/s, such a try takes hardly any data and there is much
/// to gain, so it does not wait longer than twice the shortest time.
const LOW_KBPS: f64 = 1_000.0;
/// A packet takes this long there.
const PACKET_US: f64 = 9_600.0;
/// So many pictures that are large enough tell how fast the line is. With little
/// data few of them come, so those of the last seconds count as well.
const TELLING: usize = 5;
const OLDEST_US: u64 = 3_000_000;
/// Single pictures show at once that the line has become faster. But if there is
/// trouble again soon after that, it is one that comes and goes, and a steady
/// picture is better than one that is good in between. Then the limit stays for
/// a while: this long at first, and longer each time.
const SOON_AGAIN_US: u64 = 20_000_000;
const HOLD_US: u64 = 2_000_000;
const LONGEST_HOLD_US: u64 = 60_000_000;
/// Less is of no use, not even at the most sparing [`Level`](sr_core::Level).
const LEAST_KBPS: f64 = 200.0;
/// Video takes this much more on the way: every packet has a header.
const HEADERS: f64 = 1.05;
/// The rest, such as the sound, takes so many kbit/s as long as nobody knows.
const OTHERS_KBPS: f64 = 200.0;
/// With a round trip this long, what was sent again comes too late to be hidden.
const LONG_WAY_US: u64 = 15_000;
/// After a loss there may be more for this long.
const LOSSY_US: u64 = 30_000_000;
/// And for this long at the start, for hardly any long way is without.
const UNSURE_US: u64 = 5_000_000;
/// What is known about loss gets forgotten at this rate, every half second.
const KEEP_LOSS: f64 = 0.93;
/// So many packets with one of them lost are assumed at the start.
const FIRST_LOSS: f64 = 200.0;
/// Over a short way less loss than this, in packets of a thousand, is not worth
/// a reserve.
const RARE_LOSS: f64 = 3.0;
/// Packets may overtake each other by this much.
const REORDER_US: u64 = 4_000;
/// What is missing this soon after the line stood still had nowhere to wait: a
/// router keeps only a few packets for a radio that is away. That has nothing to
/// do with the data rate, and no reserve makes up for so many in a row.
const BACK_US: u64 = 30_000;
/// When nothing at all has come in for this long although more packets than this
/// were sent, there was no reception. A queue that is full lets some through.
const HOLE_US: u64 = 150_000;
const HOLE: i32 = 5;
/// After such a time the line may be another one.
const LONG_HOLE_US: u64 = 1_000_000;
/// This often a Mac on Wi-Fi leaves the channel of the router to look for others
/// nearby (AirDrop and the like), if theirs is another one.
const HOP_US: u64 = 524_288;
/// So much earlier or later it may be, and so many times in [`HOPS_US`] make
/// sure that it is this.
const HOP_JITTER_US: u64 = 40_000;
const HOPS: usize = 6;
const HOPS_US: u64 = 5_000_000;
/// The host is told again after this time, even if nothing has changed: while
/// nothing comes through at all, a message can get lost for good.
const TELL_AGAIN_US: u64 = 2_000_000;

/// What came in during one slice of time.
#[derive(Debug, Clone, Copy)]
struct Slice {
    /// Number of the slice.
    at: u64,
    /// The lowest age of a video packet that came the first time it was sent, by
    /// two clocks that differ.
    age_us: i64,
    /// Video, and all the rest.
    bytes: u64,
    others: u64,
    /// Packets of all kinds.
    got: u32,
    lost: u32,
}

impl Slice {
    fn has_age(&self) -> bool {
        self.age_us != i64::MAX
    }
}

/// Packets by their numbers.
#[derive(Debug, Clone, Copy, Default)]
struct Loss {
    all: f64,
    lost: f64,
    /// The same, each hole counted as often as it is long.
    weighted: f64,
}

/// How long packets wait on the way.
#[derive(Debug, Clone, Copy)]
struct Queue {
    late_us: i64,
    /// The same for the packets of the second half of that time.
    now_us: i64,
    /// By how much that grows, in µs per µs.
    growth: f64,
}

/// The video packets of one picture that came in so far.
#[derive(Debug, Clone, Copy, Default)]
struct Picture {
    made_us: u64,
    first_us: u64,
    last_us: u64,
    /// Without the first packet.
    bytes: u64,
    packets: u32,
    longest_gap_us: u64,
    /// When each byte came, added up.
    moments: u64,
}

impl Picture {
    /// Where the average packet came between the first and the last: about in the
    /// middle if they came evenly.
    fn middle(&self) -> f64 {
        let all = (self.bytes * (self.last_us - self.first_us)).max(1) as f64;
        self.moments as f64 / all - 0.5 / f64::from(self.packets.max(1))
    }

    /// How fast it came in, in kbit/s, if that took too long.
    fn too_slow(&self) -> Option<f64> {
        let took = self.last_us - self.first_us;
        // One long pause says nothing about the speed.
        (took >= SLOW_US && self.longest_gap_us < took / 4)
            .then_some(self.bytes as f64 * 8e3 / took as f64)
    }
}

/// The packets of a picture are sent all at once. So the speed at which they
/// come in is what the line can do, however little is sent. In kbit/s.
#[derive(Debug, Clone, Copy)]
struct Speed {
    usual: f64,
    /// Four of five pictures are slower than that.
    high: f64,
    /// And so many faster than that. None after a few pictures.
    low: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Nothing is known yet.
    Starting,
    /// There is no limit.
    Free,
    /// The limit is low until the queue is gone.
    Draining { since_us: u64 },
    /// There is a limit, and from time to time a try for more.
    Limited,
}

/// More than the line carries.
#[derive(Debug, Clone, Copy, Default)]
struct Trouble {
    late_us: i64,
    /// How fast the queue grows.
    growth: f64,
    lost: u32,
    /// What it carries, in kbit/s.
    carries: f64,
}

/// A picture that only trickled in. Those after it show what that means.
#[derive(Debug, Clone, Copy)]
struct Doubt {
    trouble: Trouble,
    since_us: u64,
    /// The picture.
    made_us: u64,
    /// The limit until that is clear.
    limit_kbps: f64,
    /// One of those after it was not late.
    refuted: bool,
}

/// What is known about the way from the host.
#[derive(Debug)]
pub struct Line {
    slices: VecDeque<Slice>,
    /// The age of packets that did not have to wait.
    empty: Least,
    newest_seq: Option<u32>,
    /// When the last packet came that has a number.
    numbered_us: u64,
    /// Packets that did not come: first number, how many, and when that showed.
    holes: VecDeque<(u32, u32, u64)>,
    picture: Picture,
    /// Bytes of other packets since its last one.
    between: u64,
    /// Pictures that took too long: when, and how fast they came.
    slow: VecDeque<(u64, f64)>,
    /// All of the last second: when, how many bytes, and in how many µs.
    pictures: VecDeque<(u64, u64, u64)>,
    phase: Phase,
    /// See [`Line::begin_with`].
    start_kbps: f64,
    limit_kbps: f64,
    /// What the line is known to carry in all: as much as came through when it
    /// was too much, and more where that has worked since.
    carried_kbps: f64,
    /// That when there was trouble last.
    then_kbps: f64,
    /// How the current trouble began.
    first: Trouble,
    /// A limit that was too much. Not all it stands for is counted by those who
    /// obey it, such as what is sent again.
    cap_kbps: f64,
    /// When video came in first and last.
    first_us: Option<u64>,
    last_us: u64,
    /// When the newest packet would have come without a queue.
    due_us: u64,
    /// What was due before that has not seen the last step yet, however late it
    /// comes.
    settled_us: u64,
    /// When the first packet came that has; none so far while a step is on its way.
    fresh_us: Option<u64>,
    /// The longest a packet has waited since the last step.
    peak_us: i64,
    /// When the limit may go up next, and when it went up last.
    raise_us: u64,
    raised_us: u64,
    /// When there was trouble last, and of what kind.
    trouble: Option<(u64, Trouble)>,
    /// How often in a row a lower limit changed nothing.
    in_vain: u32,
    /// So much loss has nothing to do with the data rate.
    tolerated: u32,
    patience_us: u64,
    /// When more than `carried_kbps` may be tried, and when it was.
    try_us: u64,
    tried_us: Option<u64>,
    /// When the speed of single pictures was the reason for more last, when it
    /// may be again, and how long not after the last trouble.
    trusted_us: Option<u64>,
    trust_us: u64,
    hold_us: u64,
    doubt: Option<Doubt>,
    /// How long it takes to be sure that a picture only trickles in.
    sure_us: u64,
    /// When that was wrong.
    wrong_us: u64,
    /// What got lost since the last look, and before that.
    fresh_loss: Loss,
    loss: Loss,
    loss_us: u64,
    /// When something got lost last.
    lost_us: Option<u64>,
    /// When anything came in last, and when the newest picture so far was made.
    heard_us: u64,
    made_us: u64,
    /// Nothing came in for so long, up to then.
    silence: Option<(u64, u64)>,
    /// When something came in again after the line had stood still, lately.
    back: VecDeque<u64>,
    /// More than this is not wanted, whatever the line carries.
    ceiling_kbps: Option<f64>,
    /// What the host knows. The first message tells it that somebody looks after
    /// the line.
    said: Option<Network>,
    said_us: u64,
}

impl Default for Line {
    fn default() -> Self {
        Line {
            slices: VecDeque::with_capacity(SLICES + 1),
            empty: Least::new(10_000_000),
            newest_seq: None,
            numbered_us: 0,
            holes: VecDeque::new(),
            picture: Picture::default(),
            between: 0,
            slow: VecDeque::new(),
            pictures: VecDeque::new(),
            phase: Phase::Starting,
            start_kbps: START_KBPS,
            limit_kbps: START_KBPS,
            carried_kbps: f64::INFINITY,
            then_kbps: f64::INFINITY,
            first: Trouble::default(),
            cap_kbps: f64::INFINITY,
            first_us: None,
            last_us: 0,
            due_us: 0,
            settled_us: 0,
            fresh_us: Some(0),
            peak_us: 0,
            raise_us: 0,
            raised_us: 0,
            trouble: None,
            in_vain: 0,
            tolerated: 0,
            patience_us: PATIENCE_US,
            try_us: 0,
            tried_us: None,
            trusted_us: None,
            trust_us: 0,
            hold_us: 0,
            doubt: None,
            sure_us: COLLAPSED_US,
            wrong_us: 0,
            fresh_loss: Loss::default(),
            loss: Loss::default(),
            loss_us: 0,
            lost_us: None,
            heard_us: 0,
            made_us: 0,
            silence: None,
            back: VecDeque::new(),
            ceiling_kbps: None,
            said: None,
            said_us: 0,
        }
    }
}

impl Line {
    /// Everything comes another way from now on, and nothing that is known applies
    /// to it but the round trip.
    pub fn new_way(&mut self, rtt_us: u64) {
        // The host goes by the numbers of the messages.
        *self = Line {
            start_kbps: self.start_kbps,
            limit_kbps: self.start_kbps,
            said: self.said,
            ..Line::default()
        };
        if rtt_us < LONG_WAY_US {
            // In the same house. Hardly any such line needs a limit.
            self.phase = Phase::Free;
        }
    }

    /// Trust the line with no more than this in kbit/s until its first picture has
    /// shown what it carries. Little is wanted, and that picture is a large one.
    pub fn begin_with(&mut self, kbps: f64) {
        self.start_kbps = kbps.min(START_KBPS);
        if self.phase == Phase::Starting && self.first_us.is_none() {
            // A new wish is no evidence that the path can carry more.
            self.limit_kbps = self.limit_kbps.min(self.start_kbps);
        }
    }

    /// The limit in kbit/s, if the line needs one.
    pub fn limit(&self) -> Option<u32> {
        let needed = !matches!(self.phase, Phase::Free | Phase::Starting);
        needed.then_some(self.limit_kbps as u32)
    }

    /// Have the host send no more than this, even if the line carries more.
    pub fn keep_below(&mut self, kbps: Option<f64>) {
        self.ceiling_kbps = kbps;
    }

    pub fn ceiling(&self) -> Option<f64> {
        self.ceiling_kbps
    }

    /// What the host is to obey now, 0 if there is no limit.
    fn told(&self) -> u32 {
        let limit = if self.phase == Phase::Free {
            f64::INFINITY
        } else {
            self.limit_kbps
        };
        let limit = self.ceiling_kbps.map_or(limit, |kbps| limit.min(kbps));
        let limit = self.doubt.map_or(limit, |d| limit.min(d.limit_kbps));
        if limit.is_finite() {
            limit as u32
        } else {
            0
        }
    }

    /// Take in a packet.
    pub fn packet(&mut self, p: &FeedbackRecord) {
        let now = p.arrival_us;
        self.look_for_hole(p);
        self.look_for_pause(p);
        let late = self.number(p.seq, now);
        if p.channel != 0 {
            self.slice(now).others += u64::from(p.size);
            self.between += u64::from(p.size);
            return;
        }
        self.first_us.get_or_insert(now);
        self.last_us = now;
        let between = std::mem::take(&mut self.between);
        self.slice(now).bytes += u64::from(p.size);
        if late {
            return; // sent again, or overtaken
        }
        let age = now as i64 - p.made_us as i64;
        self.empty.add(now, age);
        let waited = age - self.empty.get().unwrap_or(age);
        self.due_us = self.due_us.max(now.saturating_sub(waited as u64));
        self.peak_us = self.peak_us.max(waited);
        if self.fresh_us.is_none() && self.due_us >= self.settled_us {
            self.fresh_us = Some(now);
        }
        let slice = self.slice(now);
        slice.age_us = slice.age_us.min(age);
        if self.doubt.is_some_and(|d| p.made_us > d.made_us) {
            let usual = self.latest(now).max(EMPTY_US);
            self.doubt = self.doubt.map(|d| Doubt {
                refuted: d.refuted || waited < usual,
                ..d
            });
        }
        let picture = &mut self.picture;
        if picture.made_us != p.made_us || picture.first_us == 0 {
            if self.fresh_us.is_some_and(|f| picture.first_us >= f) && picture.bytes > 0 {
                if let Some(kbps) = picture.too_slow() {
                    self.slow.push_back((picture.last_us, kbps));
                }
                self.pictures
                    .push_back((now, picture.bytes, picture.last_us - picture.first_us));
            }
            self.forget_pictures(now);
            self.picture = Picture {
                made_us: p.made_us,
                first_us: now,
                last_us: now,
                ..Picture::default()
            };
            return;
        }
        picture.longest_gap_us = picture.longest_gap_us.max(now - picture.last_us);
        picture.last_us = now;
        picture.bytes += u64::from(p.size) + between;
        picture.moments += (u64::from(p.size) + between) * (now - picture.first_us);
        picture.packets += 1;
    }

    /// How many bytes of a picture have to come after its first packet to tell how
    /// fast the line is: two packets, or there is not much to go by. With a low
    /// limit hardly any picture has that many, but on a line that slow a single one
    /// takes so long that nobody can mistake it.
    fn telling(&self) -> u64 {
        if self.phase != Phase::Free && self.limit_kbps < LOW_KBPS {
            1_000
        } else {
            2_000
        }
    }

    /// Only the pictures of the last second count, or a few more until there are
    /// enough of them.
    fn forget_pictures(&mut self, now: u64) {
        let telling = self.telling();
        let mut newer = self.pictures.iter().filter(|p| p.1 > telling).count();
        while let Some(&(at, bytes, _)) = self.pictures.front() {
            newer -= usize::from(bytes > telling);
            if now - at <= 1_000_000 || (now - at <= OLDEST_US && newer < TELLING) {
                break;
            }
            self.pictures.pop_front();
        }
    }

    /// The slice for `now`, a new one if need be.
    fn slice(&mut self, now: u64) -> &mut Slice {
        let at = now / SLICE_US;
        if self.slices.back().is_none_or(|s| s.at < at) {
            self.slices.push_back(Slice {
                at,
                age_us: i64::MAX,
                bytes: 0,
                others: 0,
                got: 0,
                lost: 0,
            });
            while self
                .slices
                .front()
                .is_some_and(|s| s.at + SLICES as u64 <= at)
            {
                self.slices.pop_front();
            }
        }
        let last = self.slices.len() - 1;
        &mut self.slices[last]
    }

    /// Count what is missing by the packets' numbers. Returns whether this one
    /// comes after a later one.
    fn number(&mut self, seq: u32, now: u64) -> bool {
        if seq == 0 {
            return false; // has none
        }
        let ahead = self.newest_seq.map_or(1, |n| seq.wrapping_sub(n) as i32);
        if ahead > 0 {
            self.newest_seq = Some(seq);
            let back = self.back.back().is_some_and(|at| now - at < BACK_US);
            let missing = if back { 0 } else { ahead as u32 - 1 };
            let slice = self.slice(now);
            slice.got += 1;
            slice.lost += missing;
            let missed = f64::from(missing.min(1000));
            self.fresh_loss.all += 1.0 + missed;
            self.fresh_loss.lost += missed;
            self.fresh_loss.weighted += missed * missed;
            if missing > 0 {
                self.holes
                    .push_back((seq.wrapping_sub(missing), missing, now));
            }
        } else if self
            .holes
            .iter()
            .any(|&(first, n, at)| now - at < REORDER_US && seq.wrapping_sub(first) < n)
        {
            // Only overtaken. Asking for it again takes longer.
            let slice = self.slice(now);
            slice.got += 1;
            slice.lost = slice.lost.saturating_sub(1);
            self.fresh_loss.lost -= 1.0;
            self.fresh_loss.weighted -= 1.0;
        }
        while self.holes.front().is_some_and(|h| now - h.2 >= REORDER_US) {
            self.holes.pop_front();
        }
        ahead <= 0
    }

    /// Notice when there was no reception until this packet came. What got lost then
    /// tells nothing about how much the line carries.
    fn look_for_hole(&mut self, p: &FeedbackRecord) {
        if p.seq == 0 {
            return;
        }
        let still = p.arrival_us - self.numbered_us.min(p.arrival_us);
        self.numbered_us = p.arrival_us;
        let ahead = self.newest_seq.map_or(0, |n| p.seq.wrapping_sub(n) as i32);
        if still < HOLE_US || ahead <= HOLE {
            return;
        }
        if still >= LONG_HOLE_US {
            self.begin_again(p.arrival_us);
        }
        self.newest_seq = None;
        log::debug!(
            "line: nothing came for {} ms, {ahead} packets lost",
            still / 1000
        );
    }

    /// Forget how long the way takes and how fast the line is, but not what it has
    /// needed so far: its first picture shows at once if it carries less by now.
    fn begin_again(&mut self, now: u64) {
        let known = match self.phase {
            Phase::Starting | Phase::Free => None,
            Phase::Limited => Some(self.limit_kbps),
            Phase::Draining { .. } => Some(self.limit_for(self.carried_kbps * SHARE, now)),
        };
        *self = Line {
            phase: known.map_or(Phase::Starting, |_| Phase::Limited),
            start_kbps: self.start_kbps,
            limit_kbps: known.unwrap_or(START_KBPS).min(self.start_kbps),
            carried_kbps: self.carried_kbps,
            then_kbps: self.then_kbps,
            patience_us: self.patience_us,
            raise_us: now + 500_000,
            try_us: now + PATIENCE_US,
            loss: self.loss,
            lost_us: self.lost_us,
            loss_us: self.loss_us,
            numbered_us: self.numbered_us,
            ceiling_kbps: self.ceiling_kbps,
            said: self.said,
            said_us: self.said_us,
            ..Line::default()
        };
    }

    /// Notice when the line has stood still until this packet came. A host that had
    /// nothing to send is another matter: what comes then has only just been made.
    fn look_for_pause(&mut self, p: &FeedbackRecord) {
        let now = p.arrival_us;
        if self.heard_us > 0 && now >= self.heard_us + SILENT_US {
            self.silence = Some((now - self.heard_us, now));
        }
        self.heard_us = now;
        if p.channel != 0 {
            return; // does not tell when it was made
        }
        if let Some((still, end)) = self.silence.take() {
            if p.made_us.saturating_sub(self.made_us) < still / 2 {
                self.back.push_back(end);
            }
        }
        self.made_us = self.made_us.max(p.made_us);
        while self.back.front().is_some_and(|at| now - at > HOPS_US) {
            self.back.pop_front();
        }
    }

    /// Whether the radio of this Mac keeps leaving the router's channel.
    pub fn hops(&self) -> bool {
        let Some(last) = self.back.back() else {
            return false;
        };
        let in_step = |at: &&u64| {
            let off = (last - **at) % HOP_US;
            off.min(HOP_US - off) <= HOP_JITTER_US
        };
        self.back.iter().filter(in_step).count() >= HOPS
    }

    /// The slices from `since` on, apart from the one that is not over yet.
    fn since(&self, since: u64, now: u64) -> impl DoubleEndedIterator<Item = &Slice> {
        let current = now / SLICE_US;
        self.slices
            .iter()
            .filter(move |s| s.at >= since && s.at < current)
    }

    /// The queue during the last `window` slices.
    fn queue(&self, now: u64, window: u64) -> Option<Queue> {
        let end = now / SLICE_US;
        let from = end.saturating_sub(window);
        let middle = end.saturating_sub(window / 2);
        let video = || self.since(from, now).filter(|s| s.has_age());
        // Too few packets tell nothing.
        if video().count() < 4 {
            return None;
        }
        let least = |newer: bool| {
            video()
                .filter(|s| (s.at >= middle) == newer)
                .map(|s| s.age_us)
                .min()
        };
        let (old, mut new, empty) = (least(false)?, least(true)?, self.empty.get()?);
        // When the line has just become faster, all that came before seems to have
        // waited. A single packet that did not shows that there is no queue.
        if let Some(s) = self.slices.back().filter(|s| s.at >= end && s.has_age()) {
            new = new.min(s.age_us);
        }
        Some(Queue {
            late_us: old.min(new) - empty,
            now_us: new - empty,
            growth: (new - old) as f64 / (window / 2 * SLICE_US) as f64,
        })
    }

    /// The longest wait of late, apart from the last moments.
    fn latest(&self, now: u64) -> i64 {
        let end = (now / SLICE_US).saturating_sub(WINDOW / 2);
        let before = self.slices.iter().filter(|s| s.at < end && s.has_age());
        before
            .map(|s| s.age_us)
            .max()
            .zip(self.empty.get())
            .map_or(0, |(age, empty)| age - empty)
    }

    /// On a line this slow a packet of the usual size takes so much longer than a small
    /// one, without any queue.
    fn slowly_us(&self) -> i64 {
        let kbps = self.carried_kbps.max(self.limit_kbps);
        ((LOW_KBPS / kbps - 1.0).max(0.0) * PACKET_US) as i64
    }

    /// Whether packets come in, and without waiting on the way.
    fn empty(&self, now: u64) -> bool {
        let from = (now / SLICE_US).saturating_sub(WINDOW);
        let least = self
            .since(from, now)
            .filter(|s| s.has_age())
            .map(|s| s.age_us)
            .min();
        least
            .zip(self.empty.get())
            .is_some_and(|(age, empty)| age - empty < EMPTY_US + self.slowly_us())
    }

    /// Lost packets of a thousand in the last half second and with the limit as
    /// it is now, if there were enough to tell.
    fn lost(&self, now: u64) -> u32 {
        let earliest = (now / SLICE_US).saturating_sub(50);
        let (got, lost) = self
            .since(
                earliest.max(self.fresh_us.unwrap_or(now).div_ceil(SLICE_US)),
                now,
            )
            .fold((0, 0), |(g, l), s| (g + s.got, l + s.lost));
        if got + lost < 40 {
            return 0;
        }
        lost * 1000 / (got + lost)
    }

    /// What came in since `since`, or since it began, in kbit/s: video and the
    /// rest.
    fn rates(&self, since: u64, now: u64) -> (f64, f64) {
        let since = since.max(self.slices.front().map_or(0, |s| s.at));
        let slices = (now / SLICE_US).saturating_sub(since).max(1);
        let (video, others) = self
            .since(since, now)
            .fold((0, 0), |(v, o), s| (v + s.bytes, o + s.others));
        let kbps = |bytes: u64| bytes as f64 * 8e3 / (slices * SLICE_US) as f64;
        (kbps(video), kbps(others))
    }

    /// Both together.
    fn rate(&self, since: u64, now: u64) -> f64 {
        let (video, others) = self.rates(since, now);
        video + others
    }

    /// What the rest took in the last second.
    fn others(&self, now: u64) -> f64 {
        let current = now / SLICE_US;
        // There may be few packets, but it takes a moment to know how few.
        let since = self.slices.front().map_or(current, |s| s.at);
        if current < since + SLICES as u64 / 2 {
            return OTHERS_KBPS;
        }
        self.rates(current.saturating_sub(SLICES as u64), now).1
    }

    /// The limit for the video, if all together may take `kbps`.
    fn limit_for(&self, kbps: f64, now: u64) -> f64 {
        ((kbps - self.others(now)) / HEADERS).max(LEAST_KBPS)
    }

    /// What a limit comes to with all the rest.
    fn all_with(&self, limit: f64, now: u64) -> f64 {
        limit * HEADERS + self.others(now)
    }

    /// How fast the packets of a picture come in lately, in kbit/s.
    pub fn speed_kbps(&self, now: u64) -> Option<f64> {
        self.speed(now).map(|s| s.usual)
    }

    /// When a full queue forced smaller pictures, they may now fit in a
    /// single packet. We still know what got through while the queue was full.
    pub(crate) fn queued_kbps(&self, now: u64) -> Option<f64> {
        self.trouble
            .filter(|(at, t)| now - at <= OLDEST_US && t.late_us >= EMPTY_US && t.carries > 0.0)
            .map(|(_, t)| t.carries)
    }

    /// How fast the packets of each picture came in, if there were enough to tell
    /// and that was not wrong lately.
    fn speed(&self, now: u64) -> Option<Speed> {
        let p = &self.picture;
        let complete = now - p.last_us >= 2_000 && self.fresh_us.is_some_and(|f| p.first_us >= f);
        let last = complete.then_some((p.last_us, p.bytes, p.last_us - p.first_us));
        let all = || self.pictures.iter().copied().chain(last);
        let kbps = |bytes: u64, us: u64| bytes as f64 * 8e3 / us.max(1) as f64;
        let (bytes, us) = all().fold((0, 0), |(b, u), p| (b + p.1, u + p.2));
        if now < self.trust_us || bytes < 10_000 {
            return None;
        }
        let telling = self.telling();
        let mut each: Vec<f64> = all()
            .filter(|p| p.1 > telling)
            .map(|p| kbps(p.1, p.2))
            .collect();
        each.sort_by(f64::total_cmp);
        let at = |tenths: usize| each.get(each.len() * tenths / 10).copied();
        Some(Speed {
            usual: kbps(bytes, us),
            high: at(8).unwrap_or(f64::INFINITY),
            low: at(2).filter(|_| each.len() >= TELLING),
        })
    }

    /// All in kbit/s while there was a queue, during the last `slices` at most.
    fn carries(&self, now: u64, slices: u64) -> f64 {
        let current = now / SLICE_US;
        let earliest = current.saturating_sub(slices);
        let limit = self.empty.get().unwrap_or(0) + EMPTY_US;
        // One slice more, or only the tail of the queue would count.
        let empty = self.since(earliest, now).rev().find(|s| s.age_us < limit);
        let since = empty.map_or(earliest, |s| s.at);
        self.rate(since.min(current.saturating_sub(WINDOW / 2)), now)
    }

    /// Whether the packets of the picture that is coming in do so more slowly than
    /// they are sent. Then those after it wait.
    fn trickle(&self, now: u64) -> Option<Trouble> {
        let p = &self.picture;
        let took = p.last_us - p.first_us;
        // One long pause says nothing about the speed.
        if p.packets < 4 || p.longest_gap_us * 3 > took || p.middle() > EVEN {
            return None;
        }
        let sent = match self.phase {
            Phase::Starting => self.limit_kbps,
            _ => self.rate((now / SLICE_US).saturating_sub(50), now),
        };
        let carries = p.bytes as f64 * 8e3 / took as f64;
        let sure = (took >= self.sure_us && carries < sent * COLLAPSED)
            || (took >= 2 * self.sure_us && carries < sent * TOO_SLOW);
        sure.then_some(Trouble {
            late_us: took as i64,
            growth: 1.0 - carries / sent,
            lost: 0,
            carries,
        })
    }

    /// Whether hardly anything comes through, and what does has waited longer and
    /// longer. For [`Line::queue`] those are too few packets: it takes a line that goes
    /// quiet for one that stands still for a moment.
    fn stuck(&self, now: u64) -> Option<Trouble> {
        let known = |(at, _)| now.saturating_sub(at) < STUCK_US as u64;
        if self.trouble.is_some_and(known) || self.queue(now, WINDOW).is_some() {
            return None;
        }
        let empty = self.empty.get()?;
        let slices = self.slices.iter().rev().filter(|s| s.has_age());
        let mut late = slices.map(|s| (s.at, s.age_us - empty));
        let (last, late_us) = late.next()?;
        let (since, before) = late
            .take_while(|&(_, us)| us >= STUCK_US)
            .find(|&(at, _)| at + STUCK <= last)?;
        // After a moment everything comes at once, and each packet has waited less.
        (late_us >= before).then(|| Trouble {
            late_us,
            growth: 1.0,
            lost: 0,
            carries: self.rate(since, now),
        })
    }

    fn look_for_trouble(&mut self, now: u64) -> Option<Trouble> {
        if let Some(d) = self.doubt.filter(|d| now >= d.since_us + DOUBT_US) {
            return Some(d.trouble);
        }
        let sudden = self.queue(now, WINDOW / 2).filter(|q| {
            let usual = || self.latest(now).saturating_mul(3) / 2;
            self.phase == Phase::Free
                && q.growth >= SUDDEN
                && q.now_us >= SUDDEN_US
                && q.now_us > usual()
        });
        if let Some(q) = sudden {
            let carries = self.carries(now, WINDOW / 2);
            return Some(Trouble {
                late_us: q.now_us,
                growth: q.growth,
                lost: self.lost(now),
                carries,
            });
        }
        let queue = self.queue(now, WINDOW);
        let growth = queue.map_or(0.0, |q| q.growth);
        let late_us = queue.map_or(0, |q| q.late_us);
        let lost = self.lost(now);
        while self
            .slow
            .front()
            .is_some_and(|&(at, _)| now.saturating_sub(at) > 10_000_000)
        {
            self.slow.pop_front();
        }
        let mut soon_us = SOON_US;
        let mut shrunk = false;
        if matches!(self.phase, Phase::Draining { .. }) {
            // The limit is low for just that purpose, so it may take longer.
            soon_us *= 4.0;
            shrunk = late_us * 5 < self.peak_us * 3;
        }
        let soon_gone = shrunk
            || queue.is_some_and(|q| q.growth < 0.0 && q.late_us as f64 / -q.growth < soon_us);
        let full = late_us >= EMPTY_US && lost >= OVERFLOW + 2 * self.lost_usually() as u32;
        let late = late_us >= LATE_US + self.slowly_us();
        if (late && !soon_gone) || full || lost >= TOO_MANY_LOST.max(self.tolerated) {
            // Without a queue nothing tells what the line carries, only that this
            // is too much.
            let half_a_second = (now / SLICE_US).saturating_sub(50);
            let carries = if late_us >= EMPTY_US {
                self.carries(now, 50)
            } else {
                self.rate(half_a_second, now)
            };
            return Some(Trouble {
                late_us,
                growth,
                lost,
                carries,
            });
        }
        if self.slow.len() >= 2 {
            let sum: f64 = self.slow.iter().map(|(_, kbps)| kbps).sum();
            let carries = sum / self.slow.len() as f64;
            return Some(Trouble {
                late_us: 0,
                growth: 0.0,
                lost,
                carries,
            });
        }
        None
    }

    /// Think about the limit again. `rtt_us` is the round trip, `most` what the
    /// host sends at best in kbit/s.
    fn think(&mut self, now: u64, rtt_us: u64, most: f64) {
        let slow_feedback = rtt_us >= SLOW_FEEDBACK_US;
        if self.phase == Phase::Starting && slow_feedback {
            self.limit_kbps = self.limit_kbps.min(CAUTIOUS_KBPS);
        }
        if let Phase::Draining { since_us } = self.phase {
            // As long as there is a queue, the line does what it can.
            let queue = self
                .queue(now, WINDOW / 2)
                .filter(|q| q.late_us >= 2 * EMPTY_US + self.slowly_us());
            if let Some(q) = queue.filter(|_| now - since_us >= 100_000) {
                let current = now / SLICE_US;
                let since = (since_us / SLICE_US).max(current.saturating_sub(SLICES as u64));
                self.carried_kbps = self.rate(since, now).min(self.cap_kbps);
                // It may have become slower still.
                let lately = self.rate(since.max(current.saturating_sub(20)), now);
                let trouble = Trouble {
                    late_us: q.now_us,
                    ..Trouble::default()
                };
                let limit = self.drained(&trouble, rtt_us, lately, now);
                if limit < self.limit_kbps * 0.8 {
                    self.limit_kbps = limit;
                }
            }
        }
        // Whether the host has obeyed the last time does not matter for that.
        let least = self.phase != Phase::Free && self.limit_kbps <= LEAST_KBPS;
        if let Some(trouble) = self.stuck(now).filter(|_| !least) {
            self.lower(now, rtt_us, trouble);
            return;
        }
        let Some(fresh_us) = self.fresh_us else {
            if now >= self.settled_us + 3_000_000 {
                self.fresh_us = Some(now);
            }
            return;
        };
        // Older packets would spoil the picture.
        let clear = now >= fresh_us + WINDOW * SLICE_US;
        if self.doubt.is_some_and(|d| d.refuted) {
            self.doubt = None;
            (self.sure_us, self.wrong_us) = ((self.sure_us * 2).min(60_000), now);
        } else if clear && self.doubt.is_none() && !matches!(self.phase, Phase::Draining { .. }) {
            self.doubt = self.trickle(now).map(|trouble| Doubt {
                trouble,
                since_us: now,
                made_us: self.picture.made_us,
                limit_kbps: self.drained(&trouble, rtt_us, trouble.carries, now),
                refuted: false,
            });
        }
        if let Some(trouble) = clear.then(|| self.look_for_trouble(now)).flatten() {
            self.lower(now, rtt_us, trouble);
        } else if let Phase::Draining { .. } = self.phase {
            if self.empty(now) || now >= self.last_us + SILENT_US {
                self.phase = Phase::Limited;
                self.limit_kbps = self.limit_for(self.carried_kbps * SHARE, now);
                self.raise_us = now + 1_000_000;
            }
        } else if self.phase == Phase::Limited {
            self.raise(now);
        } else if self.phase == Phase::Starting {
            if let Some(speed) = self.speed(now) {
                self.phase = Phase::Limited;
                self.limit_kbps = self.limit_for(speed.usual * AT_ONCE, now);
                self.raise_us = now + 500_000;
                self.try_us = now + PATIENCE_US;
            } else if self.first_us.is_some_and(|at| now - at > START_US) {
                // A quiet desktop says little about capacity. On a long path
                // probe gradually when motion resumes instead of lifting the cap.
                self.phase = if slow_feedback {
                    Phase::Limited
                } else {
                    Phase::Free
                };
            }
        }
        if self.phase != Phase::Free && self.limit_kbps >= most {
            self.phase = Phase::Free;
        }
        if now - self.wrong_us > WARY_US {
            self.sure_us = COLLAPSED_US;
        }
    }

    fn lower(&mut self, now: u64, rtt_us: u64, trouble: Trouble) {
        let before = self.trouble.filter(|(at, _)| now - at < 5_000_000);
        self.trouble = Some((now, trouble));
        // What was lost before comes in again on top of the limit.
        let since = self.fresh_us.unwrap_or(now) / SLICE_US;
        let obeyed = self.rates(since, now).0 < self.limit_kbps * 1.2;
        let no_better = (trouble.late_us < EMPTY_US || trouble.late_us * 5 >= self.peak_us * 4)
            && trouble.lost * 10 >= self.first.lost * 6;
        self.in_vain = match before {
            Some(_) if obeyed && no_better => self.in_vain + 1,
            _ => 0,
        };
        if before.is_none() {
            // The last try for more came too early.
            let tried = self.tried_us.is_some_and(|at| now - at < 10_000_000);
            let longest = 2.0 * PATIENCE_US as f64 * (self.limit_kbps / LOW_KBPS).powi(2).max(1.0);
            self.patience_us = if tried {
                (self.patience_us * 2).min(MAX_PATIENCE_US.min(longest as u64))
            } else {
                PATIENCE_US
            };
            self.first = trouble;
        }
        if let Some(at) = self.trusted_us.take() {
            self.hold_us = if now - at < SOON_AGAIN_US {
                (self.hold_us * 2).clamp(HOLD_US, LONGEST_HOLD_US)
            } else {
                0
            };
            self.trust_us = now + self.hold_us;
        }
        let limited =
            before.is_some() && matches!(self.phase, Phase::Limited | Phase::Draining { .. });
        self.cap_kbps = if limited {
            self.all_with(self.limit_kbps, now)
        } else {
            f64::INFINITY
        };
        self.carried_kbps = trouble.carries.min(self.cap_kbps);
        self.try_us = now + self.patience_us;
        if self.in_vain >= 2 {
            // Others fill the line, or it has become a longer one: whatever this
            // side does without does not help.
            self.in_vain = 0;
            self.carried_kbps = self.first.carries.max(trouble.carries);
            self.tolerated = trouble.lost * 3 / 2;
            if let Some(age) = self.empty.get() {
                self.empty.restart(now, age + trouble.late_us);
            }
            self.phase = Phase::Limited;
            self.limit_kbps = self.limit_for(self.carried_kbps * SHARE, now);
        } else if trouble.late_us < EMPTY_US {
            self.phase = Phase::Limited;
            self.limit_kbps = self.limit_for(self.carried_kbps * SHARE, now);
        } else {
            self.phase = Phase::Draining { since_us: now };
            self.limit_kbps = self.drained(&trouble, rtt_us, self.carried_kbps, now);
        }
        self.then_kbps = self.carried_kbps;
        log::debug!(
            "line: {trouble:?}, again {}, in vain {}: {:?} at {:.0} kbit/s",
            before.is_some(),
            self.in_vain,
            self.phase,
            self.limit_kbps
        );
        self.slow.clear();
        self.pictures.clear();
        // Until the host obeys.
        let told_us = self.doubt.take().map_or(now, |d| d.since_us);
        self.settled_us = now.max(told_us + rtt_us + REACTION_US as u64);
        self.fresh_us = None;
        self.peak_us = trouble.late_us;
        self.raise_us = self.settled_us + 1_000_000;
    }

    /// The limit until the queue is gone. The longer it is, the lower.
    fn drained(&self, trouble: &Trouble, rtt_us: u64, carries: f64, now: u64) -> f64 {
        // It goes on growing until the host obeys.
        let growth = trouble.growth.clamp(0.0, 0.9);
        let more_us = growth / (1.0 - growth) * (rtt_us as f64 + REACTION_US);
        let share = (1.0 - (trouble.late_us as f64 + more_us) / DREADFUL_US).clamp(0.25, 0.8);
        self.limit_for(carries * share, now)
    }

    /// Allow more if the line carries it and there is a use for it.
    fn raise(&mut self, now: u64) {
        if !self.empty(now) {
            return;
        }
        let speed = self.speed(now);
        let surely = speed.and_then(|s| s.low).unwrap_or(0.0);
        let at_once = self.limit_for(surely * AT_ONCE, now);
        if at_once >= self.limit_kbps * 1.2 && now >= self.raised_us + 100_000 {
            // Not the same line any more, by the looks of it.
            self.limit_kbps = at_once;
            self.carried_kbps = self.carried_kbps.max(surely);
            self.patience_us = PATIENCE_US;
            self.trusted_us = Some(now);
            self.tried_us = Some(now);
            self.raised_us = now;
            self.raise_us = now + 500_000;
            return;
        }
        let used = self.rates((now / SLICE_US).saturating_sub(100), now).0 >= self.limit_kbps * 0.7;
        let calm = now.saturating_sub(self.trouble.map_or(0, |(at, _)| at));
        if now < self.raise_us || !(used || calm > 60_000_000) {
            return;
        }
        if used {
            // It carries what it has now.
            self.carried_kbps = self
                .carried_kbps
                .max(self.all_with(self.limit_kbps, now) / SHARE);
        }
        let known = speed
            .map_or(f64::INFINITY, |s| s.usual)
            .min(self.carried_kbps);
        let good = self.limit_for(known * SHARE, now);
        let (factor, wait_us) = if self.limit_kbps * 1.03 < good {
            ((good / self.limit_kbps).min(1.25), 1_000_000)
        } else if now < self.try_us
            || speed.is_some_and(|s| self.all_with(self.limit_kbps * 1.15, now) > s.high * SHARE)
        {
            // Too early, or even the fast pictures say that this is all.
            return;
        } else {
            self.tried_us = Some(now);
            // It is a better one now if this is not the first time.
            if self.carried_kbps > self.then_kbps * 1.2 {
                (1.25, 1_000_000)
            } else {
                (1.1, 2_000_000)
            }
        };
        self.limit_kbps *= factor;
        self.raised_us = now;
        self.raise_us = now + if used { wait_us } else { 10_000_000 };
    }

    fn look_at_loss(&mut self, now: u64) {
        let fresh = std::mem::take(&mut self.fresh_loss);
        // What a full queue throws away is another matter.
        if self.trouble.is_some_and(|(at, _)| now - at < 2_000_000) {
            return;
        }
        let (loss, keep) = (&mut self.loss, KEEP_LOSS);
        loss.all = loss.all * keep + fresh.all;
        loss.lost = loss.lost * keep + fresh.lost.max(0.0);
        loss.weighted = loss.weighted * keep + fresh.weighted.max(0.0);
        if fresh.lost > 0.0 {
            self.lost_us = Some(now);
        }
    }

    /// Lost packets of a thousand, over some seconds.
    fn lost_usually(&self) -> f64 {
        self.loss.lost * 1000.0 / self.loss.all.max(1.0)
    }

    /// The loss that the host should have something in reserve for.
    fn loss_to_tell(&self, now: u64, rtt_us: u64) -> u16 {
        let said = self.said.map_or(0, |s| s.loss_permille);
        // The more get lost in a row, the more it takes to make up for that.
        let row = (self.loss.weighted / self.loss.lost.max(1.0)).clamp(1.0, 4.0);
        let loss = if rtt_us >= LONG_WAY_US {
            let lossy = match self.lost_us {
                Some(at) => now - at < LOSSY_US,
                None => self.first_us.is_none_or(|at| now - at < UNSURE_US),
            };
            if !lossy {
                return 0;
            }
            (self.loss.lost + 1.0) * 1000.0 / (self.loss.all + FIRST_LOSS) * row
        } else {
            let loss = self.lost_usually();
            if loss < if said > 0 { RARE_LOSS / 2.0 } else { RARE_LOSS } {
                return 0;
            }
            loss * row
        };
        // Only if it differs, or there would be something new all the time.
        if said > 0 && (loss - f64::from(said)).abs() <= f64::from(said) * 0.3 {
            return said;
        }
        loss.round().clamp(1.0, 300.0) as u16
    }

    /// What the host has to know now, if it is time to tell it.
    pub fn news(&mut self, now: u64, rtt_us: u64, most_kbps: u32) -> Option<Network> {
        self.think(
            now,
            rtt_us,
            if most_kbps > 0 {
                most_kbps.into()
            } else {
                f64::INFINITY
            },
        );
        if now.saturating_sub(self.loss_us) >= 500_000 {
            self.loss_us = now;
            self.look_at_loss(now);
        }
        let limit_kbps = self.told();
        let loss_permille = self.loss_to_tell(now, rtt_us);
        let same = self
            .said
            .is_some_and(|s| (s.limit_kbps, s.loss_permille) == (limit_kbps, loss_permille));
        if same && now.saturating_sub(self.said_us) < TELL_AGAIN_US {
            return None;
        }
        self.said_us = now;
        let number = self.said.map_or(0, |s| s.number.wrapping_add(1));
        self.said = Some(Network {
            number,
            limit_kbps,
            loss_permille,
        });
        self.said
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line carries at a time in seconds, in kbit/s.
    type Carries = fn(f64) -> f64;

    /// A line with one queue, and a host that obeys the limit a moment later.
    struct Way {
        /// Nothing gets through at 0.
        kbps: Carries,
        queue_bytes: f64,
        /// Propagation time in each direction and bytes outside the UDP payload.
        delay_us: u64,
        overhead: f64,
        /// What the pictures take without a limit.
        natural_kbps: f64,
        /// No picture can be smaller than this, in bytes.
        smallest: f64,
        /// Only every so manieth of 60 pictures a second is sent.
        every: u64,
        /// Added to the way of every packet at a time in seconds.
        extra_us: fn(f64) -> f64,
        /// Lost packets of a thousand.
        loss: u64,
        /// The radio keeps leaving, and the router keeps a few packets for it.
        hops: bool,
        seconds: u64,
    }

    const WAY: Way = Way {
        kbps: |_| 100_000.0,
        queue_bytes: 200_000.0,
        delay_us: 10_000,
        overhead: 0.0,
        natural_kbps: 8_000.0,
        smallest: 500.0,
        every: 1,
        extra_us: |_| 0.0,
        loss: 0,
        hops: false,
        seconds: 40,
    };
    const MOST: u32 = 15_000;

    #[derive(Default)]
    struct Course {
        /// Every new limit and when it came, in seconds.
        limits: Vec<(f64, u32)>,
        /// The last news.
        news: Option<Network>,
        /// For each packet that came: when, how long it waited in ms, bytes.
        packets: Vec<(f64, f64, u32)>,
        sent: u32,
        overflow: u32,
        hops: bool,
    }

    impl Course {
        /// The longest wait in ms that 95 of 100 packets stay below, and the kbit/s.
        fn between(&self, from: f64, to: f64) -> (f64, f64) {
            let mut waits: Vec<_> = self
                .packets
                .iter()
                .filter(|p| (from..to).contains(&p.0))
                .map(|p| (p.1, p.2))
                .collect();
            waits.sort_by(|a, b| a.0.total_cmp(&b.0));
            let bytes: u32 = waits.iter().map(|w| w.1).sum();
            (
                waits[waits.len() * 95 / 100].0,
                f64::from(bytes) / 125.0 / (to - from),
            )
        }

        /// There was no limit but that of the first moment.
        fn is_free(&self) {
            let [(_, first), (at, then)] = self.limits[..] else {
                panic!("{:?}", self.limits)
            };
            assert!(first > 0 && then == 0 && at < 0.3, "{:?}", self.limits);
        }

        fn limit_at(&self, at: f64) -> u32 {
            self.limits
                .iter()
                .rev()
                .find(|l| l.0 <= at)
                .map_or(0, |l| l.1)
        }
    }

    impl Way {
        fn run(&self) -> Course {
            let mut line = Line::default();
            let mut course = Course::default();
            let mut random = 1u64;
            let mut dice = move |n: u64| {
                random = random
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (random >> 33) % n
            };
            let (mut free, mut last) = (0.0f64, 0.0f64);
            let mut on_the_way: VecDeque<(u64, FeedbackRecord, f64)> = VecDeque::new();
            let mut orders: VecDeque<(u64, u32)> = VecDeque::new();
            // The first limit goes with the request to start the stream.
            let mut limit = line.news(0, 2 * self.delay_us, MOST).unwrap().limit_kbps;
            course.limits.push((0.0, limit));
            let (mut seq, mut owed, mut kept) = (0, 0.0f64, 0);
            for ms in 0..self.seconds * 1000 {
                let (now, at) = (ms * 1000, ms as f64 / 1000.0);
                while orders.front().is_some_and(|o| o.0 <= now) {
                    limit = orders.pop_front().unwrap().1;
                }
                let shown = [0, 17, 34].iter().position(|&n| n == ms % 50);
                let is_sent = |n: usize| (ms / 50 * 3 + n as u64).is_multiple_of(self.every);
                if shown.is_some_and(is_sent) {
                    let most = if limit > 0 {
                        f64::from(limit) * 0.9
                    } else {
                        f64::INFINITY
                    };
                    // One picture of six is large.
                    let large = ms % (100 * self.every) == 0;
                    let part = if large { 2.0 } else { 0.8 };
                    let fps = 60.0 / self.every as f64;
                    let kbps =
                        self.natural_kbps.min(most) * part * (0.8 + dice(400) as f64 / 1000.0);
                    let mut bytes = (kbps * 1000.0 / 8.0 / fps).max(self.smallest);
                    // What was too large before is left out now.
                    owed = (owed - most * 1000.0 / 8.0 / fps).max(0.0);
                    if owed > most * 1000.0 / 8.0 / 10.0 {
                        continue;
                    }
                    owed += bytes;
                    let rate = (self.kbps)(at);
                    while bytes > 0.0 {
                        let size = bytes.min(1150.0) + 50.0;
                        bytes -= size - 50.0;
                        seq += 1;
                        course.sent += 1;
                        let waiting = (free - now as f64).max(0.0) * rate / 8e3;
                        if waiting > self.queue_bytes {
                            course.overflow += 1;
                            continue;
                        }
                        if dice(1000) < self.loss || rate == 0.0 {
                            continue;
                        }
                        let away = (now + 300_000) % HOP_US;
                        kept = if self.hops && away < 72_000 {
                            kept + 1
                        } else {
                            0
                        };
                        if kept > 64 {
                            continue;
                        }
                        if kept > 0 {
                            free = free.max((now - away + 72_000) as f64);
                        }
                        free = free.max(now as f64) + (size + self.overhead) * 8e3 / rate;
                        let delay = self.delay_us as f64;
                        last = last.max(free + delay + (self.extra_us)(at) + dice(300) as f64);
                        let p = FeedbackRecord {
                            seq,
                            arrival_us: last as u64,
                            size: size as u32,
                            channel: 0,
                            made_us: now + 5_000_000,
                        };
                        on_the_way.push_back((last as u64, p, last - now as f64 - delay));
                    }
                }
                while on_the_way.front().is_some_and(|p| p.0 <= now) {
                    let (_, p, wait) = on_the_way.pop_front().unwrap();
                    line.packet(&p);
                    course.packets.push((at, wait / 1000.0, p.size));
                }
                if let Some(news) = line.news(now, 2 * self.delay_us, MOST) {
                    course.news = Some(news);
                    if news.limit_kbps != course.limits.last().map_or(0, |l| l.1) {
                        course.limits.push((at, news.limit_kbps));
                    }
                    orders.push_back((now + self.delay_us + 30_000, news.limit_kbps));
                }
            }
            course.hops = line.hops();
            course
        }
    }

    #[test]
    fn a_radio_that_keeps_leaving_is_no_slow_line() {
        let course = Way {
            hops: true,
            natural_kbps: 15_000.0,
            ..WAY
        }
        .run();
        assert!(
            course.packets.len() as u32 * 100 < course.sent * 97,
            "nothing got lost"
        );
        course.is_free();
        assert_eq!(course.news.unwrap().loss_permille, 0);
        assert!(course.hops);
        // Coming to a stop now and then is something else.
        let stops = |t: f64| {
            if t % 0.7 < 0.08 {
                (0.08 - t % 0.7) * 1e6
            } else {
                0.0
            }
        };
        assert!(
            !Way {
                extra_us: stops,
                ..WAY
            }
            .run()
            .hops
        );
    }

    #[test]
    fn a_line_with_room_to_spare_has_no_limit() {
        let ways = [
            WAY,
            // Every three seconds everything comes to a stop for a moment.
            Way {
                extra_us: |t| {
                    if t % 3.0 < 0.15 {
                        (0.15 - t % 3.0) * 1e6
                    } else {
                        0.0
                    }
                },
                ..WAY
            },
            Way {
                extra_us: |t| ((t * 977.0).sin() + 1.0) * 10_000.0,
                loss: 10,
                ..WAY
            },
        ];
        for way in ways {
            way.run().is_free();
        }
    }

    #[test]
    fn a_slow_line_is_filled_but_not_overfilled() {
        for (kbps, queue_bytes) in [
            (|_| 8_000.0, 200_000.0),
            (|_| 5_000.0, 125_000.0),
            (|_| 5_000.0, 2e6),
            (|_| 3_000.0, 100_000.0),
            (|_| 1_000.0, 100_000.0),
        ] as [(Carries, f64); 5]
        {
            let course = Way {
                kbps,
                queue_bytes,
                natural_kbps: 15_000.0,
                ..WAY
            }
            .run();
            let (first, rate) = (course.limits[0], kbps(0.0));
            assert!(first.0 < 0.3, "{rate}: {first:?}");
            let (wait, used) = course.between(2.0, 40.0);
            assert!(
                wait < 50.0 && used > rate * 0.75,
                "{rate}: {used} kbit/s, {wait} ms"
            );
        }
    }

    #[test]
    fn a_two_megabit_vpn_does_not_fill_its_queue() {
        let vpn = Way {
            kbps: |_| 2_000.0,
            delay_us: 50_000,
            overhead: 88.0,
            queue_bytes: 32_000.0,
            ..WAY
        };
        let noisy = Way {
            loss: 10,
            extra_us: |t| ((t * 977.0).sin() + 1.0) * 5_000.0,
            ..vpn
        };
        for course in [vpn.run(), noisy.run()] {
            let (startup, _) = course.between(0.0, 1.0);
            let (wait, used) = course.between(2.0, 40.0);
            assert_eq!(course.overflow, 0, "{:?}", course.limits);
            assert!(startup < 50.0, "startup: {startup:.1} ms");
            assert!(
                wait < 50.0 && used > 1_200.0,
                "{used:.0} kbit/s, {wait:.1} ms"
            );
        }
    }

    #[test]
    fn a_long_round_trip_alone_does_not_limit_a_fast_line() {
        Way {
            delay_us: 50_000,
            ..WAY
        }
        .run()
        .is_free();
    }

    #[test]
    fn no_burst_after_a_quiet_start_on_a_long_path() {
        let mut line = Line::default();
        line.begin_with(800.0);
        assert_eq!(line.news(0, 100_000, MOST).unwrap().limit_kbps, 800);
        line.packet(&FeedbackRecord {
            arrival_us: 50_000,
            made_us: 0,
            size: 400,
            channel: 0,
            seq: 1,
        });
        line.news(START_US + 60_000, 100_000, MOST);
        assert_eq!(line.limit(), Some(800));
        line.begin_with(f64::INFINITY);
        line.new_way(100_000);
        assert_eq!(
            line.news(2_000_000, 100_000, MOST).unwrap().limit_kbps,
            1_500
        );
        line.new_way(1_000);
        assert_eq!(line.news(3_000_000, 1_000, MOST).unwrap().limit_kbps, 0);
    }

    #[test]
    fn a_line_that_has_recovered_is_used_again() {
        let kbps = |t| {
            if (10.0..20.0).contains(&t) {
                3_000.0
            } else {
                50_000.0
            }
        };
        let course = Way {
            kbps,
            seconds: 30,
            ..WAY
        }
        .run();
        assert_eq!(course.limit_at(10.0), 0);
        let (wait, used) = course.between(12.0, 20.0);
        assert!(wait < 50.0 && used > 2_200.0, "{used} kbit/s, {wait} ms");
        assert_eq!(course.limit_at(24.0), 0, "{:?}", course.limits);
    }

    #[test]
    fn a_tunnel_is_no_slow_line() {
        fn hole(t: f64, seconds: f64, before: f64, after: f64) -> f64 {
            match t - 10.0 {
                t if t < 0.0 => before,
                t if t < seconds => 0.0,
                _ => after,
            }
        }
        let run = |kbps, natural_kbps, every| {
            Way {
                kbps,
                natural_kbps,
                every,
                seconds: 22,
                ..WAY
            }
            .run()
        };
        // With room to spare nothing has changed soon after it.
        for kbps in [
            |t| hole(t, 0.3, 50_000.0, 50_000.0),
            |t| hole(t, 4.0, 50_000.0, 50_000.0),
        ] as [Carries; 2]
        {
            for (natural_kbps, every) in [(8_000.0, 1), (1_400.0, 2)] {
                let course = run(kbps, natural_kbps, every);
                assert_eq!(course.limit_at(10.4), 0, "{:?}", course.limits);
                assert_eq!(course.limit_at(14.6), 0, "{:?}", course.limits);
            }
        }
        // A slow line is filled as before, and so is one that has become slower.
        for (kbps, rate) in [
            (|t| hole(t, 0.3, 5_000.0, 5_000.0), 5_000.0),
            (|t| hole(t, 4.0, 5_000.0, 5_000.0), 5_000.0),
            (|t| hole(t, 4.0, 5_000.0, 900.0), 900.0),
            (|t| hole(t, 4.0, 50_000.0, 900.0), 900.0),
            (|t| hole(t, 4.0, 700.0, 700.0), 700.0),
        ] as [(Carries, f64); 5]
        {
            let course = run(kbps, 8_000.0, 1);
            let (wait, used) = course.between(15.0, 22.0);
            assert!(
                wait < 60.0 && used > rate * 0.7,
                "{rate}: {used} kbit/s, {wait} ms, {:?}",
                course.limits
            );
        }
    }

    #[test]
    fn a_line_that_becomes_fast_is_noticed_with_little_data_as_well() {
        // The most sparing levels: so few pictures and so small ones that a second of
        // them says little.
        let ways: [(Carries, f64, u64); 4] = [
            (|t| if t < 20.0 { 300.0 } else { 50_000.0 }, 600.0, 3),
            (|t| if t < 20.0 { 500.0 } else { 50_000.0 }, 600.0, 3),
            (|t| if t < 20.0 { 900.0 } else { 8_000.0 }, 1_400.0, 2),
            (|t| if t < 20.0 { 1_200.0 } else { 6_000.0 }, 1_400.0, 2),
        ];
        for (kbps, natural_kbps, every) in ways {
            let course = Way {
                kbps,
                natural_kbps,
                every,
                seconds: 30,
                ..WAY
            }
            .run();
            let (before, limits) = (kbps(0.0), &course.limits);
            let (_, used) = course.between(5.0, 20.0);
            assert!(used > before * 0.7, "{before}: {used} kbit/s, {limits:?}");
            // What came before the change has not waited, although it took longer.
            let since = |at: f64| limits.iter().filter(move |l| l.0 >= at);
            let least = since(20.0).map(|l| l.1).filter(|&l| l > 0).min();
            let last = course.limit_at(19.99);
            assert!(least.is_none_or(|l| l >= last), "{before}: {limits:?}");
            // It may take as much as those levels are ever going to need.
            let enough = |&(_, l): &(f64, u32)| l == 0 || l > 3_000;
            let soon = since(20.0).find(|l| enough(l)).map(|l| l.0);
            assert!(soon.is_some_and(|at| at < 22.0), "{before}: {limits:?}");
        }
    }

    /// Two seconds of 1.5 Mbit/s without a queue, then what `later` says: when each
    /// packet comes after that, and how long it has waited, in ms. Returns the limits.
    fn after_a_calm_start(later: impl Iterator<Item = (u64, u64)>) -> Vec<(u64, u32)> {
        let calm = (0..320).map(|k| (k * 25 / 4, 0));
        let mut packets = calm
            .chain(later.map(|(ms, waited)| (2_000 + ms, waited)))
            .peekable();
        let (mut line, mut seq, mut limits) = (Line::default(), 0, Vec::new());
        for ms in 0..4_000u64 {
            while let Some((_, waited)) = packets.next_if(|p| p.0 <= ms) {
                seq += 1;
                line.packet(&FeedbackRecord {
                    seq,
                    arrival_us: ms * 1000,
                    size: 1200,
                    channel: 0,
                    made_us: 5_000_000 + (ms - waited) * 1000,
                });
            }
            if let Some(news) = line.news(ms * 1000, 50_000, 0) {
                if limits
                    .last()
                    .is_none_or(|l: &(u64, u32)| l.1 != news.limit_kbps)
                {
                    limits.push((ms, news.limit_kbps));
                }
            }
        }
        limits
    }

    #[test]
    fn hardly_any_reception_is_noticed_although_hardly_anything_comes() {
        // A packet every 160 ms, which is 60 kbit/s, and each has waited longer.
        let limits = after_a_calm_start((1..12).map(|k| (k * 160, k * 150)));
        let (at, least) = limits.last().copied().unwrap();
        assert_eq!(f64::from(least), LEAST_KBPS);
        assert!(at < 2_900, "{limits:?}");
        // Nothing at all for a moment, and then all of it at once.
        let calm = after_a_calm_start((0..0).map(|k| (k, k)));
        let burst = (0..80).map(|k| (500 + k / 8, 500 - k * 25 / 4));
        let on = (0..200).map(|k| (520 + k * 25 / 4, 0));
        assert_eq!(after_a_calm_start(burst.chain(on)), calm);
    }

    #[test]
    fn a_picture_that_trickles_in_alone_means_nothing() {
        let kbps = |t| if t % 2.0 > 1.98 { 3_000.0 } else { 50_000.0 };
        let course = Way { kbps, ..WAY }.run();
        let limited: Vec<f64> = course.limits[1..]
            .windows(2)
            .filter(|l| l[0].1 > 0)
            .map(|l| l[1].0 - l[0].0)
            .collect();
        assert!(
            !limited.is_empty() && limited.iter().all(|&s| s < 0.06),
            "{limited:?}"
        );
    }

    #[test]
    fn a_line_that_comes_and_goes_gets_a_steady_limit() {
        let kbps = |t| if t % 2.0 > 1.7 { 4_000.0 } else { 50_000.0 };
        let course = Way { kbps, ..WAY }.run();
        let freed: Vec<f64> = course
            .limits
            .iter()
            .filter(|l| l.1 == 0)
            .map(|l| l.0)
            .collect();
        assert!((2..=6).contains(&freed.len()), "{freed:?}");
        let (wait, _) = course.between(0.0, 40.0);
        assert!(wait < 40.0, "{wait} ms");
    }

    #[test]
    fn what_a_lower_limit_does_not_change_is_accepted() {
        let ways = [
            // Others fill the line.
            Way {
                extra_us: |t| if t > 5.0 { 70_000.0 } else { 0.0 },
                ..WAY
            },
            Way { loss: 150, ..WAY },
        ];
        for way in ways {
            let course = way.run();
            let (_, used) = course.between(20.0, 40.0);
            assert!(used > 6_500.0, "{used} kbit/s, {:?}", course.limits);
        }
    }

    #[test]
    fn loss_matters_where_sending_again_takes_too_long() {
        let course = Way {
            loss: 30,
            seconds: 10,
            ..WAY
        }
        .run();
        let loss = course.news.unwrap().loss_permille;
        assert!((20..45).contains(&loss), "{loss}");
        course.is_free();
        // Over a short way it has to be more than a little.
        let told = |lost: f64, in_a_row: f64, rtt_us| {
            let loss = Loss {
                all: 10_000.0,
                lost,
                weighted: lost * in_a_row,
            };
            Line {
                loss,
                lost_us: Some(1),
                ..Line::default()
            }
            .loss_to_tell(1_000_000, rtt_us)
        };
        assert_eq!(told(20.0, 1.0, LONG_WAY_US - 1), 0);
        assert_eq!(told(20.0, 1.0, LONG_WAY_US), 2);
        assert_eq!(told(100.0, 1.0, LONG_WAY_US - 1), 10);
        assert_eq!(told(100.0, 3.0, LONG_WAY_US), 30);
    }

    #[test]
    fn a_long_way_is_taken_for_lossy_until_it_has_shown_better() {
        let mut line = Line::default();
        line.packet(&FeedbackRecord {
            seq: 1,
            arrival_us: 1_000,
            size: 1_000,
            channel: 0,
            made_us: 500,
        });
        assert_eq!(line.loss_to_tell(1_000, LONG_WAY_US - 1), 0);
        assert!(line.loss_to_tell(1_000, LONG_WAY_US) > 0);
        assert_eq!(line.loss_to_tell(1_000 + UNSURE_US, LONG_WAY_US), 0);
        // One is enough to stay careful for a while.
        line.lost_us = Some(10_000_000);
        line.loss.all = 1e6;
        assert_eq!(line.loss_to_tell(20_000_000, LONG_WAY_US), 1);
        assert_eq!(line.loss_to_tell(10_000_000 + LOSSY_US, LONG_WAY_US), 0);
    }

    #[test]
    fn a_line_with_room_to_spare_may_still_have_to_carry_less() {
        let mut line = Line {
            phase: Phase::Free,
            ..Line::default()
        };
        let mut told = |kbps, at_ms: u64| {
            line.keep_below(kbps);
            (
                line.news(at_ms * 1000, 5_000, 90_000).map(|n| n.limit_kbps),
                line.limit(),
            )
        };
        assert_eq!(told(None, 0), (Some(0), None));
        assert_eq!(told(Some(25_000.0), 10), (Some(25_000), None));
        assert_eq!(told(Some(25_000.0), 20), (None, None));
        assert_eq!(told(Some(60_000.0), 30), (Some(60_000), None));
        assert_eq!(told(None, 40), (Some(0), None));
        // What the line cannot carry stays the limit.
        let mut weak = Line {
            phase: Phase::Limited,
            limit_kbps: 9_000.0,
            ..Line::default()
        };
        weak.keep_below(Some(25_000.0));
        assert_eq!((weak.told(), weak.limit()), (9_000, Some(9_000)));
    }

    #[test]
    fn a_host_that_missed_a_message_gets_another_one() {
        let mut line = Line::default();
        let news =
            (0..5_000).filter_map(|ms| Some((ms, line.news(ms * 1000, 2_000, MOST)?.number)));
        assert_eq!(news.collect::<Vec<_>>(), [(0, 0), (2_000, 1), (4_000, 2)]);
    }
}
