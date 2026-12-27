//! On the road: the client measures what the line carries, and the host looks for
//! the level that fits it. Both are the real ones; the line, the game and the
//! encoder between them are made up.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sr_core::{Codec, Level};
use sr_host::level::{Chooser, Shape};
use sr_proto::control::Thrift;
use sr_transport::FeedbackRecord;
use sr_viewer::line::Line;

const SHAPE: Shape = Shape {
    width: 1920,
    height: 1080,
    fps: 60,
    codec: Codec::Av1,
};
/// One way, and how long the encoder takes to obey, in microseconds.
const DELAY_US: u64 = 25_000;
const OBEY_US: u64 = 40_000;
/// What the host would send at most, as it tells the client.
const MOST_KBPS: u32 = 15_000;
/// What does not fit is lost, in bytes.
const QUEUE: f64 = 400_000.0;

/// What a usual game takes, in kbit/s.
fn usual(level: Level) -> f64 {
    match level {
        Level::Quality => 9_000.0,
        Level::Balanced => 6_000.0,
        Level::Saving => 3_500.0,
        Level::Ultra => 1_400.0,
        Level::Extreme => 600.0,
    }
}

/// What a line carries at a time in seconds, in kbit/s. 0 is a hole.
type Carries = fn(f64) -> f64;

struct Trip {
    carries: Carries,
    /// Lost packets of a thousand.
    loss: u64,
    /// The best level the client wants.
    best: Level,
    seconds: u64,
}

/// What the traveller got to see.
struct Diary {
    /// The level in each second.
    levels: Vec<Level>,
    /// How long the pictures waited in each second at worst, in ms.
    waits: Vec<f64>,
    /// Megabytes of video.
    megabytes: f64,
}

impl Diary {
    fn count(&self, level: Level) -> usize {
        self.levels.iter().filter(|&&l| l == level).count()
    }

    fn changes(&self) -> usize {
        self.levels.windows(2).filter(|w| w[0] != w[1]).count()
    }

    /// How many of a thousand seconds had pictures that waited longer than `ms`.
    fn stuck(&self, ms: f64) -> usize {
        self.waits.iter().filter(|&&w| w > ms).count() * 1000 / self.waits.len()
    }
}

impl Trip {
    fn go(&self) -> Diary {
        let begin = Instant::now();
        let wanted = Thrift {
            level: self.best,
            automatic: true,
            ..Thrift::default()
        };
        let mut chooser = Chooser::new(None, Some(wanted), true, SHAPE, begin);
        let mut line = Line::default();
        let mut diary = Diary {
            levels: Vec::new(),
            waits: Vec::new(),
            megabytes: 0.0,
        };
        let mut random = 7u64;
        let mut dice = move |n: u64| {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (random >> 33) % n
        };
        let mut orders: VecDeque<(u64, u32)> = VecDeque::new();
        let mut way: VecDeque<(FeedbackRecord, f64)> = VecDeque::new();
        // Packets in front of the line with their numbers, sizes and when they were
        // made, how much that is, and what the line can take at once.
        let mut queue: VecDeque<(u32, f64, u64)> = VecDeque::new();
        let (mut queued, mut ready) = (0.0f64, 0.0f64);
        let (mut limit, mut seq) = (0u32, 0u32);
        let (mut due, mut owed) = (0.0f64, 0.0f64);
        let (mut pictures, mut bytes_sent, mut worst) = (0u32, 0.0f64, 0.0f64);
        // Milliseconds without any reception so far.
        let mut hole = 0;
        for ms in 0..self.seconds * 1000 {
            let (now, at) = (ms * 1000, ms as f64 / 1000.0);
            let clock = begin + Duration::from_millis(ms);
            while orders.front().is_some_and(|o| o.0 <= now) {
                limit = orders.pop_front().unwrap().1;
            }
            let rate = (self.carries)(at).max(1.0);
            let level = chooser.level();
            let fps = f64::from(SHAPE.paced(level));
            if ms as f64 >= due && hole < 1000 {
                due = due.max(ms as f64 - 1000.0 / fps) + 1000.0 / fps;
                let most = [limit, chooser.most(clock)]
                    .into_iter()
                    .filter(|&m| m > 0)
                    .map(|m| f64::from(m) * 0.9)
                    .fold(f64::INFINITY, f64::min);
                // The scene changes all the time, and one picture of six is large.
                let scene = 1.0 + 0.4 * (at / 7.0).sin();
                let part = if pictures.is_multiple_of(6) { 2.0 } else { 0.8 };
                let kbps = (usual(level) * scene).min(most) * part;
                let mut bytes = kbps * 125.0 / fps * (0.85 + dice(300) as f64 / 1000.0);
                // The encoder leaves out a picture when those before were too large.
                owed = (owed - most * 125.0 / fps).max(0.0);
                if owed <= most * 125.0 / 10.0 {
                    owed += bytes;
                    pictures += 1;
                    bytes_sent += bytes;
                    diary.megabytes += bytes / 1e6;
                    while bytes > 0.0 {
                        let size = bytes.min(1150.0) + 50.0;
                        bytes -= size - 50.0;
                        seq += 1;
                        if queued <= QUEUE && dice(1000) >= self.loss {
                            queued += size;
                            queue.push_back((seq, size, now));
                        }
                    }
                }
            }
            // Without any reception everything gets lost. The host notices after a second.
            if (self.carries)(at) == 0.0 {
                queue.clear();
                (queued, hole) = (0.0, hole + 1);
            } else if std::mem::take(&mut hole) >= 1000 {
                chooser.resume();
            }
            // The line takes from the queue what it carries at this moment.
            ready = (ready + rate / 8.0).min(if queue.is_empty() { 0.0 } else { f64::MAX });
            while queue.front().is_some_and(|p| p.1 <= ready) {
                let (seq, size, made) = queue.pop_front().unwrap();
                (ready, queued) = (ready - size, queued - size);
                let here = now + DELAY_US + dice(2_000);
                let here = here.max(way.back().map_or(0, |p| p.0.arrival_us));
                let packet = FeedbackRecord {
                    seq,
                    arrival_us: here,
                    size: size as u32,
                    channel: 0,
                    made_us: made + 5_000_000,
                };
                way.push_back((packet, (now - made) as f64 / 1000.0));
            }
            while way.front().is_some_and(|p| p.0.arrival_us <= now) {
                let (packet, wait) = way.pop_front().unwrap();
                line.packet(&packet);
                worst = worst.max(wait);
            }
            if ms % 5 == 0 {
                let news = line.news(now, 2 * DELAY_US, MOST_KBPS);
                if let Some(news) = news.filter(|_| hole == 0) {
                    orders.push_back((now + DELAY_US + OBEY_US, news.limit_kbps));
                }
            }
            if ms % 1000 == 999 {
                let used =
                    (pictures > 0).then(|| (bytes_sent / 125.0 / f64::from(pictures) * fps) as u32);
                let limited = if limit < MOST_KBPS { limit } else { 0 };
                chooser.look(limited, used, clock);
                diary.levels.push(chooser.level());
                diary.waits.push(std::mem::take(&mut worst));
                (pictures, bytes_sent) = (0, 0.0);
            }
        }
        diary
    }
}

#[test]
fn at_home_the_picture_gets_as_good_as_it_can() {
    let diary = Trip {
        carries: |_| 80_000.0,
        loss: 0,
        best: Level::Quality,
        seconds: 300,
    }
    .go();
    assert_eq!(diary.levels[30], Level::Quality);
    assert_eq!(diary.changes(), 1);
    assert_eq!(diary.stuck(50.0), 0);
}

#[test]
fn each_line_gets_its_level_and_keeps_it() {
    let lines: [(Carries, u64, Level); 5] = [
        (|_| 5_000.0, 0, Level::Balanced),
        (|_| 3_000.0, 0, Level::Saving),
        (|_| 1_500.0, 0, Level::Ultra),
        (|_| 1_500.0, 10, Level::Ultra),
        (|_| 500.0, 0, Level::Extreme),
    ];
    let look = |(carries, loss, expected): (Carries, u64, Level)| {
        let diary = Trip {
            carries,
            loss,
            best: Level::Quality,
            seconds: 600,
        }
        .go();
        let kbps = carries(0.0);
        let there = diary.count(expected);
        println!(
            "{kbps} kbit/s, loss {loss}: {expected} in {there} of 600 s, {} changes, \
             {} of 1000 s stuck, {:.1} MB",
            diary.changes(),
            diary.stuck(250.0),
            diary.megabytes
        );
        assert!(there > 480, "{kbps}: {there}");
        assert!(diary.changes() < 30, "{kbps}: {}", diary.changes());
        assert!(diary.stuck(250.0) < 20, "{kbps}: {}", diary.stuck(250.0));
    };
    std::thread::scope(|threads| {
        for line in lines {
            threads.spawn(move || look(line));
        }
    });
}

/// A train: good reception, then bad one, holes, and good reception again.
fn train(at: f64) -> f64 {
    let part = at % 180.0;
    match part {
        ..60.0 => 20_000.0,
        ..100.0 => 1_800.0,
        ..104.0 => 60.0,
        ..140.0 => 700.0,
        _ => 6_000.0,
    }
}

#[test]
fn a_tunnel_costs_no_more_than_its_own_time() {
    // Holes of different lengths, some of them in the middle of a step up.
    fn carries(at: f64) -> f64 {
        let hole = [
            (9.0, 4.0),
            (30.0, 2.5),
            (50.0, 0.4),
            (70.0, 5.0),
            (90.0, 1.2),
        ];
        if hole.iter().any(|h| (h.0..h.0 + h.1).contains(&at)) {
            0.0
        } else {
            12_000.0
        }
    }
    let diary = Trip {
        carries,
        loss: 2,
        best: Level::Quality,
        seconds: 120,
    }
    .go();
    let worst = diary.levels.iter().max().unwrap();
    assert!(*worst <= Level::Balanced, "{:?}", diary.levels);
    assert!(diary.count(Level::Quality) > 100, "{:?}", diary.levels);
    assert!(diary.stuck(250.0) <= 20, "{:?}", diary.waits);
}

fn by_train(best: Level) -> Diary {
    Trip {
        carries: train,
        loss: 2,
        best,
        seconds: 5 * 180,
    }
    .go()
}

#[test]
fn on_a_train_it_follows_the_line() {
    let diary = by_train(Level::Quality);
    println!(
        "train: {:?}, {} changes, {} of 1000 s stuck, {:.1} MB",
        Level::ALL.map(|l| (l.as_str(), diary.count(l))),
        diary.changes(),
        diary.stuck(250.0),
        diary.megabytes
    );
    for lap in diary.levels.chunks(180) {
        let most = |from: usize, to: usize, level: Level| {
            let there = lap[from..to].iter().filter(|&&l| l >= level).count();
            assert!(
                there * 2 > to - from,
                "{from} to {to} s: {:?}",
                &lap[from..to]
            );
        };
        most(64, 100, Level::Ultra);
        most(106, 140, Level::Extreme);
        // Back on a good line there is soon a good picture again: all pictures at
        // first, and then good ones.
        let after = &lap[140..];
        let until = |level| after.iter().position(|&l| l <= level).unwrap_or(999);
        let (all, good) = (until(Level::Saving), until(Level::Balanced));
        println!("all pictures again after {all} s, good ones after {good} s");
        assert!(all <= 5 && good <= 9, "{after:?}");
        assert!(lap[170] <= Level::Balanced, "{}", lap[170]);
        assert_eq!(lap[50], Level::Quality);
    }
    // Five holes of four seconds, and what has queued up in them.
    assert!(diary.stuck(1_000.0) <= 50, "{}", diary.stuck(1_000.0));
}

#[test]
fn mobile_data_stays_little_however_good_the_line_is() {
    let most = [Level::Quality, Level::Ultra, Level::Extreme].map(|best| {
        std::thread::spawn(move || {
            let diary = by_train(best);
            assert!(diary.levels.iter().all(|&l| l >= best));
            println!("best {best}: {:.1} MB in 15 minutes", diary.megabytes);
            diary.megabytes
        })
    });
    let [all, ultra, extreme] = most.map(|trip| trip.join().unwrap());
    assert!(ultra < all * 0.4 && extreme < ultra * 0.7);
}
