//! Tells a client that draws the mouse pointer itself what it looks like here.
//!
//! A pointer that is part of the picture follows the mouse only once the picture
//! has come all the way back. One that the client draws moves at once. All it has
//! to know is the pointer's shape, whether it is hidden, and where it is if that is
//! not where the client's own mouse is: because a program has moved it, or because
//! the client only said how far to move it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sr_core::CursorShape;
use sr_proto::control::{
    ControlMessage, Pointer, PointerShape, MAX_POINTER_PART, MAX_POINTER_SIDE,
};
use sr_proto::cursor::pack_pixels;

use crate::config::Config;
use crate::transport::SharedTransport;

/// So often the pointer is looked at, more often than displays show it.
const TICK: Duration = Duration::from_millis(6);
/// The same after a while without news.
const CALM_TICK: Duration = Duration::from_millis(25);
const CALM: Duration = Duration::from_secs(1);
/// A pointer that is not where the client put it has that long to get there. It
/// takes Windows a moment.
const ON_ITS_WAY: Duration = Duration::from_millis(50);
/// A shape may change without getting another name, so it is read again this often.
const READ_AGAIN: Duration = Duration::from_secs(1);
/// Shapes that the client still knows. It keeps some more.
const KEPT: usize = 64;
/// Messages about a shape that go out at once. Most shapes take one or two.
const PARTS_AT_ONCE: usize = 4;

/// The pointer as the system sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The system's name for its shape; 0 while it is hidden.
    pub handle: u64,
    /// Where it is on the display (0..=65535).
    pub at: (u16, u16),
    /// Size of that display in pixels.
    pub display: (u16, u16),
}

/// The pointer of this machine.
pub trait Source {
    /// Look at it. `None` if the system does not say.
    fn look(&mut self) -> Option<Seen>;
    /// What this shape looks like.
    fn shape(&mut self, handle: u64) -> Option<CursorShape>;
}

/// What the client did with the mouse last.
#[derive(Debug, Default)]
pub struct Hand(Mutex<Held>);

#[derive(Debug, Clone, Copy, Default)]
struct Held {
    /// Where it put the pointer (0..=65535).
    put: (u16, u16),
    /// How far it has moved it since, in pixels.
    moved: (i32, i32),
    /// Whether it must still be where it was put.
    sure: bool,
    when: Option<Instant>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hand {
    /// It put the pointer there.
    pub fn put(&self, x: u16, y: u16) {
        let when = Some(Instant::now());
        *lock(&self.0) = Held {
            put: (x, y),
            moved: (0, 0),
            sure: true,
            when,
        };
    }

    /// It only said how far to move it.
    pub fn moved(&self, dx: i16, dy: i16) {
        let mut held = lock(&self.0);
        held.moved.0 = held.moved.0.saturating_add(i32::from(dx));
        held.moved.1 = held.moved.1.saturating_add(i32::from(dy));
        held.sure = false;
        held.when = Some(Instant::now());
    }

    /// It tried to, but the system did not let it.
    pub fn failed(&self) {
        lock(&self.0).sure = false;
    }

    fn held(&self) -> Held {
        *lock(&self.0)
    }
}

/// Finds out what the client does not know yet.
#[derive(Default)]
struct News {
    /// What it has been told.
    told: Option<Pointer>,
    /// Counts what it was told, also in earlier streams of the same session.
    number: u32,
    /// The shapes it knows, the latest last.
    shapes: VecDeque<(u32, CursorShape)>,
    latest_shape: u32,
    /// Messages about the last of them that have not been sent yet, and how much
    /// each may hold.
    parts: VecDeque<PointerShape>,
    room: usize,
    /// The shape seen last: the system's name, ours, and when it was read.
    read: Option<(u64, u32, Instant)>,
    /// Since when the pointer is not where the client has put it.
    strayed: Option<Instant>,
}

impl News {
    /// The client may have missed anything it was told: begin again.
    fn forget(&mut self) {
        let (number, latest_shape, room) = (self.number, self.latest_shape, self.room);
        *self = News {
            number,
            latest_shape,
            room,
            ..News::default()
        };
    }

    /// Look at the pointer and send what is new. `send` returns whether a message
    /// can go out now; what cannot is not repeated but looked at anew next time.
    /// Returns whether anything was.
    fn look(
        &mut self,
        source: &mut dyn Source,
        put: Option<(u16, u16)>,
        now: Instant,
        send: &mut dyn FnMut(&ControlMessage) -> bool,
    ) -> bool {
        if !self.parts.is_empty() {
            self.send_parts(send);
            return true;
        }
        let Some(seen) = source.look() else {
            return false;
        };
        let shape = self.shape(source, seen.handle, now);
        let at = if shape == 0 {
            None
        } else {
            self.place(&seen, put, now)
        };
        let news = Pointer {
            number: self.number,
            shape,
            at,
            display: seen.display,
        };
        if self.told == Some(news) {
            return false;
        }
        self.send_parts(send);
        let news = Pointer {
            number: self.number.wrapping_add(1),
            ..news
        };
        if send(&ControlMessage::Pointer(news)) {
            self.number = news.number;
            self.told = Some(news);
        }
        true
    }

    fn send_parts(&mut self, send: &mut dyn FnMut(&ControlMessage) -> bool) {
        for _ in 0..PARTS_AT_ONCE {
            let Some(part) = self.parts.pop_front() else {
                return;
            };
            let part = ControlMessage::PointerShape(part);
            if !send(&part) {
                if let ControlMessage::PointerShape(part) = part {
                    self.parts.push_front(part);
                }
                return;
            }
        }
    }

    /// Our name for the shape with this handle. If the client does not know it, the
    /// messages that change this are ready afterwards.
    fn shape(&mut self, source: &mut dyn Source, handle: u64, now: Instant) -> u32 {
        if handle == 0 {
            return 0;
        }
        let before = match self.read {
            Some((seen, shape, at)) if seen == handle && now - at < READ_AGAIN => return shape,
            Some((_, shape, _)) => shape,
            None => 0,
        };
        // It may be gone already.
        let Some(shape) = source.shape(handle).and_then(presentable) else {
            return before;
        };
        let known = self
            .shapes
            .iter()
            .find(|(_, known)| *known == shape)
            .map(|(name, _)| *name);
        let name = known.unwrap_or_else(|| {
            self.latest_shape = self.latest_shape.wrapping_add(1).max(1);
            self.parts = split(self.latest_shape, &shape, self.room);
            if self.shapes.len() >= KEPT {
                self.shapes.pop_front();
            }
            self.shapes.push_back((self.latest_shape, shape));
            self.latest_shape
        });
        self.read = Some((handle, name, now));
        name
    }

    /// Where the pointer is, if the client cannot know that.
    fn place(&mut self, seen: &Seen, put: Option<(u16, u16)>, now: Instant) -> Option<(u16, u16)> {
        // Windows puts it on a whole pixel, and not always on the nearest one.
        let close = |a: u16, b: u16, pixels: u16| {
            u32::from(a.abs_diff(b)) <= 2 * 65_536 / u32::from(pixels.max(1))
        };
        let Some(put) = put else {
            return Some(seen.at);
        };
        if close(seen.at.0, put.0, seen.display.0) && close(seen.at.1, put.1, seen.display.1) {
            self.strayed = None;
            return None;
        }
        let since = *self.strayed.get_or_insert(now);
        let known_to_stray = self.told.is_some_and(|told| told.at.is_some());
        (known_to_stray || now - since >= ON_ITS_WAY).then_some(seen.at)
    }
}

/// The shape as it can be sent, if it is one at all.
fn presentable(shape: CursorShape) -> Option<CursorShape> {
    if !shape.is_valid() || shape.width == 0 {
        return None;
    }
    let step = shape.width.max(shape.height).div_ceil(MAX_POINTER_SIDE);
    if step == 1 {
        return Some(shape);
    }
    // Larger than any system's own. A coarse one is better than none.
    let (width, height) = (shape.width / step, shape.height / step);
    let pixel = |x: u16, y: u16| {
        let at = (usize::from(y * step) * usize::from(shape.width) + usize::from(x * step)) * 4;
        &shape.rgba[at..at + 4]
    };
    let rows = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let rgba: Vec<u8> = rows.flat_map(|(x, y)| pixel(x, y).to_vec()).collect();
    (width > 0 && height > 0).then(|| CursorShape {
        width,
        height,
        hotspot_x: (shape.hotspot_x / step).min(width - 1),
        hotspot_y: (shape.hotspot_y / step).min(height - 1),
        rgba: rgba.into(),
    })
}

/// The messages that tell a client about a shape, with at most `room` bytes of it
/// in each.
fn split(name: u32, shape: &CursorShape, room: usize) -> VecDeque<PointerShape> {
    let packed = pack_pixels(&shape.rgba);
    let room = room.clamp(400, MAX_POINTER_PART);
    let parts = packed.len().div_ceil(room) as u16;
    let part = |(part, data): (usize, &[u8])| PointerShape {
        shape: name,
        width: shape.width,
        height: shape.height,
        hot_x: shape.hotspot_x,
        hot_y: shape.hotspot_y,
        part: part as u16,
        parts,
        data: data.to_vec(),
    };
    packed.chunks(room).enumerate().map(part).collect()
}

/// The pixels of a pointer that Windows keeps as one or two bitmaps, each with a
/// row of `width` after the other, as 0xAARRGGBB. `mask` says where the pointer is
/// not, and `color` what it looks like elsewhere. Without `color`, the lower half of
/// `mask` stands for it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pixels(width: usize, mask: &[u32], color: Option<&[u32]>) -> Vec<u8> {
    const OPAQUE: u32 = 0xFF00_0000;
    const WHITE: u32 = 0xFFFF_FFFF;
    let rgba = |argb: &[u32]| {
        let bytes = |p: &u32| {
            let [b, g, r, a] = p.to_le_bytes();
            [r, g, b, a]
        };
        argb.iter().flat_map(bytes).collect::<Vec<u8>>()
    };
    // One that says itself how transparent it is.
    if let Some(color) = color.filter(|color| color.iter().any(|p| p & OPAQUE != 0)) {
        return rgba(color);
    }
    let (mask, color) = match color {
        Some(color) => (mask, color),
        None => mask.split_at(mask.len() / 2),
    };
    let (mut out, mut inverts) = (Vec::new(), Vec::new());
    for (mask, color) in mask.iter().zip(color) {
        let (outside, color) = (mask & !OPAQUE != 0, color & !OPAQUE);
        // It turns whatever is below it into its opposite, which nobody else can
        // do. Black with a white edge can be seen everywhere, too.
        inverts.push(outside && color != 0);
        out.push(match (outside, color) {
            (false, color) => OPAQUE | color,
            (true, 0) => 0,
            (true, _) => OPAQUE,
        });
    }
    let width = width.max(1);
    for (i, _) in inverts.iter().enumerate().filter(|(_, inverts)| **inverts) {
        let (x, y) = (i % width, i / width);
        for y in y.saturating_sub(1)..=y + 1 {
            for x in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                if let Some(pixel) = out.get_mut(y * width + x).filter(|pixel| **pixel == 0) {
                    *pixel = WHITE;
                }
            }
        }
    }
    rgba(&out)
}

/// Whether the pointer can be left out of the picture, which is no use without
/// knowing where it is.
pub fn can_be_apart(config: &Config) -> bool {
    #[cfg(windows)]
    if config.ffmpeg_args.is_none() && !config.test_pattern {
        return config.pointer_test || crate::windows::Cursor::new(config.display).look().is_some();
    }
    config.pointer_test
}

/// Follows the pointer while the client draws it.
pub struct Follower {
    hand: Arc<Hand>,
    news: Arc<Mutex<News>>,
    thread: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Follower {
    /// For one session, with what its client does with the mouse.
    pub fn new(hand: Arc<Hand>) -> Follower {
        Follower {
            hand,
            news: Arc::default(),
            thread: None,
        }
    }

    /// The session's video is now like this.
    pub fn adapt(&mut self, config: &Config, shared: &SharedTransport) {
        if !config.pointer_apart {
            return self.stop();
        }
        if self.thread.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (config, hand, shared) = (config.clone(), Arc::clone(&self.hand), shared.clone());
        let (news, stopped) = (Arc::clone(&self.news), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name("sr-pointer".into())
            .spawn(move || follow(&config, &hand, &mut lock(&news), &shared, &stopped));
        match thread {
            Ok(thread) => self.thread = Some((stop, thread)),
            Err(e) => log::warn!("the client will not see the mouse pointer: {e}"),
        }
    }

    fn stop(&mut self) {
        if let Some((stop, thread)) = self.thread.take() {
            stop.store(true, Ordering::Release);
            let _ = thread.join();
        }
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.stop();
    }
}

fn follow(
    config: &Config,
    hand: &Arc<Hand>,
    news: &mut News,
    shared: &SharedTransport,
    stop: &AtomicBool,
) {
    let mut source = source(config, hand);
    // Whatever the client was told before, it may not have listened.
    news.told = None;
    // The transport's header and the encryption have to fit in as well.
    news.room = (config.max_mtu as usize).saturating_sub(100);
    let mut last_news = Instant::now();
    let mut given_up = shared.given_up();
    while !stop.load(Ordering::Acquire) {
        if std::mem::replace(&mut given_up, shared.given_up()) != given_up {
            news.forget();
        }
        let (held, now) = (hand.held(), Instant::now());
        // Somebody who may only watch does not move it.
        let sure = held.sure && (!config.view_only || config.pointer_test);
        let put = sure.then_some(held.put);
        if news.look(&mut *source, put, now, &mut |message| {
            shared.send_patient(message)
        }) {
            last_news = now;
        }
        let busy = held
            .when
            .max(Some(last_news))
            .is_some_and(|t| t.elapsed() < CALM);
        std::thread::sleep(if busy { TICK } else { CALM_TICK });
    }
}

fn source(config: &Config, hand: &Arc<Hand>) -> Box<dyn Source> {
    #[cfg(windows)]
    if !config.pointer_test {
        return Box::new(crate::windows::Cursor::new(config.display));
    }
    Box::new(TestPointer::new(config, Arc::clone(hand)))
}

/// Stands in for a system's pointer (`pointer = test`): it goes where the client
/// moves it and changes its shape all the time. Now and then it is somewhere else,
/// as if a program had moved it.
struct TestPointer {
    hand: Arc<Hand>,
    start: Instant,
    display: (u16, u16),
}

impl TestPointer {
    fn new(config: &Config, hand: Arc<Hand>) -> TestPointer {
        let (w, h) = crate::platform::capture_size(config);
        let short = |v: u32| v.min(u32::from(u16::MAX)) as u16;
        TestPointer {
            hand,
            start: Instant::now(),
            display: (short(w), short(h)),
        }
    }
}

impl Source for TestPointer {
    fn look(&mut self) -> Option<Seen> {
        let turn = (self.start.elapsed().as_millis() / TEST_TURN.as_millis()) as u64;
        let held = self.hand.held();
        let along = |put: u16, moved: i32, pixels: u16| {
            let moved = i64::from(moved) * 65_536 / i64::from(pixels.max(1));
            (i64::from(put) + moved).clamp(0, 65_535) as u16
        };
        let at = match turn % 10 {
            9 => (16_384, 16_384),
            _ => (
                along(held.put.0, held.moved.0, self.display.0),
                along(held.put.1, held.moved.1, self.display.1),
            ),
        };
        Some(Seen {
            handle: turn % TEST_SHAPES,
            at,
            display: self.display,
        })
    }

    fn shape(&mut self, handle: u64) -> Option<CursorShape> {
        test_shape(handle)
    }
}

/// So long the test pointer keeps a shape.
const TEST_TURN: Duration = Duration::from_millis(600);
/// How many it has, and hidden it is one of them.
const TEST_SHAPES: u64 = 5;

/// Hidden, an arrow, a text cursor, a disc with a soft edge, a large coloured square.
fn test_shape(handle: u64) -> Option<CursorShape> {
    let shape = |side: u16, hot: u16, rgba: Vec<u8>| CursorShape {
        width: side,
        height: side,
        hotspot_x: hot,
        hotspot_y: hot,
        rgba: rgba.into(),
    };
    let draw = |side: u16, color: &dyn Fn(i32, i32) -> u32| {
        let side = i32::from(side);
        (0..side * side)
            .map(|i| color(i % side, i / side))
            .collect::<Vec<u32>>()
    };
    let argb = |colors: &[u32]| pixels(1, &[], Some(colors));
    Some(match handle {
        1 => {
            let arrow = |x, y| match (x <= y && y < 20 && x + y < 26, x == 0 || x == y) {
                (true, true) => 0xFF00_0000,
                (true, false) => 0xFFFF_FFFF,
                _ => 0,
            };
            shape(32, 0, argb(&draw(32, &arrow)))
        }
        2 => {
            let bar = |x: i32, y: i32| {
                let inside = (6..26).contains(&(y % 32));
                let (lower, stem) = (y >= 32, x == 16 && inside);
                if stem || !lower {
                    0xFF_FFFF
                } else {
                    0
                }
            };
            let both: Vec<u32> = (0..32 * 64).map(|i| bar(i % 32, i / 32)).collect();
            shape(32, 16, pixels(32, &both, None))
        }
        3 => {
            let disc = |x: i32, y: i32| {
                let far = f64::from((x - 24).pow(2) + (y - 24).pow(2)).sqrt();
                let alpha = ((20.0 - far) * 32.0).clamp(0.0, 255.0) as u32;
                alpha << 24 | 0x20_80F0
            };
            shape(48, 24, argb(&draw(48, &disc)))
        }
        4 => {
            let colors = |x: i32, y: i32| 0xFF00_0000 | (x as u32 * 2) << 16 | (y as u32 * 2) << 8;
            shape(128, 0, argb(&draw(128, &colors)))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_proto::cursor::unpack_pixels;

    /// A pointer that is wherever the test puts it, and what the client hears of it.
    struct Desk {
        seen: Option<Seen>,
        shapes: Vec<Option<CursorShape>>,
        /// How often a shape was read.
        reads: usize,
    }

    impl Source for Desk {
        fn look(&mut self) -> Option<Seen> {
            self.seen
        }

        fn shape(&mut self, handle: u64) -> Option<CursorShape> {
            self.reads += 1;
            self.shapes[handle as usize].clone()
        }
    }

    fn plain(side: u16, color: u8) -> Option<CursorShape> {
        let rgba = vec![color; usize::from(side) * usize::from(side) * 4];
        Some(CursorShape {
            width: side,
            height: side,
            hotspot_x: 1,
            hotspot_y: 2,
            rgba: rgba.into(),
        })
    }

    fn noisy(side: u16) -> CursorShape {
        let pixels = u32::from(side) * u32::from(side);
        let rgba: Vec<u8> = (0..pixels).flat_map(|i| (i * 7919).to_le_bytes()).collect();
        CursorShape {
            width: side,
            height: side,
            hotspot_x: side - 1,
            hotspot_y: 0,
            rgba: rgba.into(),
        }
    }

    fn desk() -> Desk {
        let shapes = vec![None, plain(8, 10), plain(8, 20), None, plain(8, 10)];
        let seen = Seen {
            handle: 1,
            at: (1000, 2000),
            display: (1920, 1080),
        };
        Desk {
            seen: Some(seen),
            shapes,
            reads: 0,
        }
    }

    /// Looks once. What the client is told: names of new shapes and the pointer.
    fn tell(
        news: &mut News,
        desk: &mut Desk,
        put: Option<(u16, u16)>,
        now: Instant,
    ) -> (Vec<u32>, Option<Pointer>) {
        let (mut shapes, mut pointer) = (Vec::new(), None);
        news.look(desk, put, now, &mut |message| {
            match message {
                ControlMessage::PointerShape(part) => shapes.push(part.shape),
                ControlMessage::Pointer(p) => pointer = Some(*p),
                other => panic!("{other:?}"),
            }
            true
        });
        (shapes, pointer)
    }

    #[test]
    fn every_shape_is_sent_once() {
        let (mut news, mut desk, now) = (News::default(), desk(), Instant::now());
        let put = Some((1000, 2000));
        let mut show = |handle, now| {
            desk.seen.as_mut().unwrap().handle = handle;
            let (shapes, pointer) = tell(&mut news, &mut desk, put, now);
            (shapes, pointer.map(|p| (p.number, p.shape)))
        };
        assert_eq!(show(1, now), (vec![1], Some((1, 1))));
        assert_eq!(show(1, now), (vec![], None), "nothing new");
        assert_eq!(show(0, now), (vec![], Some((2, 0))), "hidden");
        assert_eq!(show(2, now), (vec![2], Some((3, 2))));
        assert_eq!(show(1, now), (vec![], Some((4, 1))), "known already");
        assert_eq!(show(3, now), (vec![], None), "gone before it could be read");
        assert_eq!(show(4, now), (vec![], None), "looks the same");
        // The same handle with another picture, as after a change in the settings.
        desk.shapes[4] = plain(8, 30);
        let mut show = |now| tell(&mut news, &mut desk, put, now).0;
        assert_eq!(show(now + READ_AGAIN / 2), []);
        assert_eq!(show(now + READ_AGAIN), [3]);
        assert_eq!(desk.reads, 6);
    }

    #[test]
    fn a_client_that_missed_something_hears_it_all_again() {
        let (mut news, mut desk, now) = (News::default(), desk(), Instant::now());
        let put = Some((1000, 2000));
        assert_eq!(tell(&mut news, &mut desk, put, now).0, [1]);
        assert_eq!(tell(&mut news, &mut desk, put, now), (vec![], None));
        news.forget();
        let (shapes, pointer) = tell(&mut news, &mut desk, put, now);
        // Under another name, for it may have a part of the first one.
        assert_eq!(shapes, [2]);
        assert_eq!(pointer.map(|p| (p.number, p.shape)), Some((2, 2)));
    }

    #[test]
    fn a_shape_from_long_ago_is_sent_again() {
        let (mut news, mut desk, now) = (News::default(), desk(), Instant::now());
        desk.shapes = (0..=KEPT + 1).map(|i| plain(8, i as u8)).collect();
        let mut sent = |handle| {
            desk.seen.as_mut().unwrap().handle = handle;
            tell(&mut news, &mut desk, None, now).0.len()
        };
        assert!((1..=KEPT as u64 + 1).all(|handle| sent(handle) == 1));
        assert_eq!(sent(2), 0);
        assert_eq!(sent(1), 1);
    }

    #[test]
    fn the_client_learns_where_the_pointer_is_only_if_it_cannot_know() {
        let (mut news, mut desk, start) = (News::default(), desk(), Instant::now());
        let mut at = |x: u16, put: Option<u16>, ms: u64| {
            desk.seen.as_mut().unwrap().at.0 = x;
            let now = start + Duration::from_millis(ms);
            tell(&mut news, &mut desk, put.map(|x| (x, 2000)), now)
                .1
                .map(|p| p.at.map(|at| at.0))
        };
        assert_eq!(
            at(1000, None, 0),
            Some(Some(1000)),
            "nobody has moved it yet"
        );
        assert_eq!(
            at(1030, Some(1010), 6),
            Some(None),
            "put there, but for half a pixel"
        );
        // Windows is slow to follow.
        assert_eq!(at(1030, Some(9000), 12), None);
        assert_eq!(at(9000, Some(12_000), 18), None);
        assert_eq!(at(12_000, Some(12_000), 24), None);
        assert_eq!(at(12_000, Some(20_000), 30), None);
        assert_eq!(at(12_000, Some(20_000), 79), None);
        assert_eq!(
            at(12_000, Some(20_000), 80),
            Some(Some(12_000)),
            "it does not follow"
        );
        assert_eq!(
            at(13_000, Some(20_000), 86),
            Some(Some(13_000)),
            "a program moves it"
        );
        assert_eq!(
            at(20_000, Some(20_000), 92),
            Some(None),
            "and lets go of it"
        );
        assert_eq!(
            at(20_500, None, 98),
            Some(Some(20_500)),
            "the client moved it by some way"
        );
        desk.seen.as_mut().unwrap().handle = 0;
        let hidden = tell(&mut news, &mut desk, None, start).1.unwrap();
        assert_eq!((hidden.shape, hidden.at), (0, None));
        desk.seen.as_mut().unwrap().at.0 = 5;
        assert_eq!(
            tell(&mut news, &mut desk, None, start).1,
            None,
            "nobody sees it move"
        );
        desk.seen = None;
        assert_eq!(tell(&mut news, &mut desk, None, start), (vec![], None));
    }

    #[test]
    fn what_cannot_go_out_now_goes_out_later() {
        let (mut news, mut desk, now) = (News::default(), desk(), Instant::now());
        desk.shapes[1] = Some(noisy(64));
        news.room = MAX_POINTER_PART;
        let mut heard = Vec::new();
        // There is room for two messages, and none at all every second time.
        for round in 0..40 {
            let mut room = if round % 2 == 0 { 2 } else { 0 };
            desk.seen.as_mut().unwrap().at.0 = round;
            news.look(&mut desk, None, now, &mut |message| {
                if room == 0 {
                    return false;
                }
                room -= 1;
                heard.push(message.clone());
                true
            });
        }
        let (mut parts, mut last) = (Vec::new(), None);
        for message in heard {
            match message {
                ControlMessage::PointerShape(part) => {
                    assert_eq!(
                        (part.shape, usize::from(part.part)),
                        (1, parts.len()),
                        "in order"
                    );
                    parts.push(part);
                }
                ControlMessage::Pointer(pointer) => {
                    assert!(last.is_none_or(|last: Pointer| last.number < pointer.number));
                    last = Some(pointer);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(parts.len(), usize::from(parts[0].parts));
        assert!(parts.len() > 4, "{}", parts.len());
        let packed: Vec<u8> = parts.iter().flat_map(|part| part.data.clone()).collect();
        assert_eq!(
            unpack_pixels(&packed, 64 * 64).unwrap(),
            noisy(64).rgba.to_vec()
        );
        assert_eq!(last.unwrap().at.unwrap().0, 38);
    }

    #[test]
    fn any_shape_fits_into_its_messages() {
        for (side, room) in [(1, 1100), (256, 1100), (256, 476)] {
            let shape = presentable(noisy(side)).unwrap();
            let mut buf = [0u8; MAX_POINTER_PART + 32];
            for part in split(7, &shape, room) {
                assert!(part.data.len() <= room);
                ControlMessage::PointerShape(part).encode(&mut buf).unwrap();
            }
        }
        // Too large ones become coarser.
        let shape = presentable(noisy(600)).unwrap();
        assert!(shape.is_valid());
        assert_eq!((shape.width, shape.hotspot_x), (200, 199));
        assert_eq!(shape.rgba[4..8], noisy(600).rgba[12..16]);
        let empty = CursorShape {
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: vec![].into(),
        };
        assert_eq!(presentable(empty), None);
        assert_eq!(
            presentable(CursorShape {
                width: 9,
                ..noisy(8)
            }),
            None
        );
    }

    #[test]
    fn windows_bitmaps_become_pixels() {
        let argb = |width, mask: &[u32], color: Option<&[u32]>| {
            let rgba = pixels(width, mask, color);
            let argb = |&[r, g, b, a]: &[u8; 4]| u32::from_be_bytes([a, r, g, b]);
            rgba.as_chunks().0.iter().map(argb).collect::<Vec<u32>>()
        };
        let soft = [0x8012_3456, 0, 0xFFAB_CDEF];
        assert_eq!(argb(3, &[1; 3], Some(&soft)), soft, "transparent by itself");
        let (on, black, white) = (0xFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF);
        // Colours without transparency of their own: the mask decides.
        assert_eq!(
            argb(3, &[0, on, 0], Some(&[0x12_3456, 0, 0])),
            [0xFF12_3456, 0, black]
        );
        // Black, white and nothing at all, from one bitmap with two halves.
        assert_eq!(argb(3, &[0, 0, on, 0, on, 0], None), [black, white, 0]);
        // What inverts the picture is black with a white edge, which stays inside.
        let mut both = [on; 25].to_vec();
        both.extend([0; 25]);
        both[25 + 5] = on;
        both[25 + 13] = on;
        let expected = [
            [white, white, 0, 0, 0],
            [black, white, white, white, white],
            [white, white, white, black, white],
            [0, 0, white, white, white],
            [0; 5],
        ];
        assert_eq!(argb(5, &both, None), expected.concat());
    }

    #[test]
    fn the_test_pointer_goes_where_the_client_moves_it() {
        let config = Config {
            display: u32::MAX,
            pattern_width: 1000,
            pattern_height: 500,
            ..Config::default()
        };
        let hand = Arc::new(Hand::default());
        let mut pointer = TestPointer::new(&config, Arc::clone(&hand));
        hand.put(10_000, 20_000);
        assert_eq!(pointer.look().unwrap().at, (10_000, 20_000));
        hand.moved(100, -50);
        hand.moved(0, -1000);
        assert_eq!(pointer.look().unwrap().at, (16_553, 0));
        assert!(!hand.held().sure);
        hand.put(1, 2);
        assert!(hand.held().sure);
        hand.failed();
        assert!(!hand.held().sure);
        for handle in 1..TEST_SHAPES {
            assert!(
                presentable(test_shape(handle).unwrap()).is_some(),
                "{handle}"
            );
        }
    }
}
