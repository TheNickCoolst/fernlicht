//! Pictures between those of the stream.
//!
//! A game that makes 60 pictures a second moves in 60 steps, on a display that could
//! show 144. This Mac's graphics card draws the missing ones: for every refresh what
//! belongs exactly there.
//!
//! Until the next picture of the stream is here, things go on as they did before it. As
//! long as they move steadily, all of them are drawn that way, up to where things are by
//! now: that is the lead. For restless ones that would often be wrong. Then only the first
//! half of the way is, and the second half is drawn out of both. So nobody has to wait, and
//! what is on screen is at least no older than without all this.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::NonNull;
use std::sync::Mutex;

use sr_core::{DecodedFrame, NativeSurface, Resolution};
use sr_viewer::course::{Course, Place, BEGIN, GO_ON, KEPT};
use sr_viewer::pacer::Pacer;

use crate::gui::lock;

/// Below so many, what is seen would be older than without them if a picture of the stream
/// and one in between took longer than this part of a refresh.
const FEW: f64 = 1.5;
const SOON: f64 = 0.5;
/// A graphics card that takes longer for one picture than this part of the time there
/// is for it is too slow.
const BUSY: f64 = 0.6;
/// Then it is tried again after so many refreshes, and if that was no good either, after
/// twice as many, up to some minutes.
const REST: u32 = 300;
const REST_MOST: u32 = 128 * REST;
/// How many of the latest pictures in between tell how early to begin with one, and how
/// many there have to be to say that it is too slow.
const REMEMBERED: u32 = 120;
const ENOUGH: u32 = 30;
/// This part of them would have been ready in time.
const IN_TIME: f64 = 0.97;
/// If there is something new less often than this, be it late, it looks no better than
/// without them.
const MOSTLY: f64 = 0.6;
/// To begin, and to hand it to the display, in microseconds.
const MARGIN_US: f64 = 400.0;
/// So much of the speed changes from one picture to the next while things move steadily: a
/// camera that follows a stick. And so much when nobody can say how they go on: a mouse.
/// Over about so long, and less than this is not worth a thought, in small pixels.
const STEADY: f64 = 0.18;
const RESTLESS: f64 = 0.45;
const LATELY_US: f64 = 3_000_000.0;
const LITTLE: f64 = 0.1;
/// Before anything is known.
const FIRST_US: f64 = 4_000.0;

extern "C" {
    fn sr_between_new(shader: *const c_char) -> *mut c_void;
    fn sr_between_free(between: *mut c_void);
    fn sr_between_push(between: *mut c_void, surface: *mut c_void, number: u64) -> c_int;
    fn sr_between_draw(between: *mut c_void, number: u64, phase: f32, trust: f32) -> c_int;
    fn sr_between_drawn(between: *mut c_void, wait: f64, older: *mut c_int) -> *mut c_void;
    fn sr_between_stale(between: *mut c_void);
    fn sr_between_took(
        between: *mut c_void,
        search_ns: *mut u64,
        draw_ns: *mut u64,
        lasted_ns: *mut u64,
    );
    fn sr_between_moved(between: *mut c_void, speed: *mut f32, change: *mut f32, count: *mut c_int);
}

/// The graphics card's part, see between.m.
struct Card(NonNull<c_void>);

// SAFETY: a retained object that locks what more than one thread uses.
unsafe impl Send for Card {}
// SAFETY: as above.
unsafe impl Sync for Card {}

impl Card {
    fn new() -> Option<Card> {
        const SHADER: &str = concat!(include_str!("between.metal"), "\0");
        let shader = CStr::from_bytes_until_nul(SHADER.as_bytes())
            .map(CString::from)
            .ok()?;
        // SAFETY: NUL-terminated, and only read during the call.
        NonNull::new(unsafe { sr_between_new(shader.as_ptr()) }).map(Card)
    }

    /// How long a picture of the stream and one in between take, in microseconds. And how
    /// long the last one lasted until it was ready, if that is new.
    fn took(&self) -> [f64; 3] {
        let mut ns = [0; 3];
        let [search, draw, lasted] = &mut ns;
        // SAFETY: valid out-parameters.
        unsafe { sr_between_took(self.0.as_ptr(), search, draw, lasted) };
        ns.map(|ns| ns as f64 / 1e3)
    }

    /// How things have moved in the pictures since the last time.
    fn moved(&self) -> Moves {
        let (mut speed, mut change, mut count) = (0.0, 0.0, 0);
        // SAFETY: valid out-parameters.
        unsafe { sr_between_moved(self.0.as_ptr(), &mut speed, &mut change, &mut count) };
        Moves {
            speed: speed.into(),
            change: change.into(),
            count: count.into(),
        }
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: made by `sr_between_new` and not used afterwards.
        unsafe { sr_between_free(self.0.as_ptr()) };
    }
}

/// What to show, once the time has come.
enum Plan {
    Picture(DecodedFrame),
    /// The graphics card is at it.
    Drawing(Resolution),
}

/// Whether the graphics card is quick enough, and how early it has to begin.
#[derive(Debug, Default)]
struct Speed {
    /// There are pictures in between.
    on: bool,
    /// How many were wanted, and how often there was something new.
    wanted: u32,
    new: f64,
    /// On average, see [`Card::took`].
    took_us: (f64, f64),
    /// The latest ones in between from start to end.
    lasted_us: VecDeque<f64>,
    /// So many refreshes until it gets another chance.
    rest: u32,
    /// How many it was the last time, and how many it was quick enough for since then.
    rested: u32,
    good: u32,
}

impl Speed {
    /// Another one was wanted.
    fn add(&mut self, new: bool, [search, draw, lasted]: [f64; 3]) {
        self.wanted = (self.wanted + 1).min(REMEMBERED);
        let part = 1.0 / f64::from(self.wanted);
        self.new += (f64::from(u8::from(new)) - self.new) * part;
        self.took_us.0 += (search - self.took_us.0) * part;
        self.took_us.1 += (draw - self.took_us.1) * part;
        if lasted > 0.0 {
            self.lasted_us.push_front(lasted);
            self.lasted_us.truncate(REMEMBERED as usize);
        }
    }

    /// `part` of the latest pictures in between were ready so soon.
    fn ready_us(&self, part: f64) -> Option<f64> {
        let mut lasted: Vec<f64> = self.lasted_us.iter().copied().collect();
        lasted.sort_unstable_by(f64::total_cmp);
        lasted.get((lasted.len() as f64 * part) as usize).copied()
    }

    /// Once for every refresh.
    fn worth(&mut self, refreshes_each: Option<f64>, lasts_us: f64) -> bool {
        let each = refreshes_each.unwrap_or(0.0);
        let room = each >= if self.on { GO_ON } else { BEGIN };
        let (search, draw) = self.took_us;
        let busy = search + each * draw > BUSY * each * lasts_us;
        let late = each < FEW && search + draw > SOON * lasts_us;
        if room && self.wanted >= ENOUGH && (busy || late || self.new < MOSTLY) {
            // If all was well for a while, something else had kept it busy.
            let rest = if self.good > self.rested {
                REST
            } else {
                (2 * self.rested).min(REST_MOST)
            };
            let new = self.new * 100.0;
            log::warn!(
                "no time for pictures in between: {search:.0}, {draw:.0} µs, {new:.0} %, {rest}"
            );
            *self = Speed {
                rest,
                rested: rest,
                ..Speed::default()
            };
        }
        self.rest = self.rest.saturating_sub(1);
        self.on = room && self.rest == 0;
        self.good = self.good.saturating_add(self.on.into());
        self.on
    }

    /// How long before the display takes a picture it has to be begun, in microseconds.
    fn ahead_us(&self, lasts_us: f64) -> f64 {
        let ready = self
            .ready_us(IN_TIME)
            .filter(|_| self.wanted > REMEMBERED / 10);
        ready
            .map_or(FIRST_US, |ready| ready + MARGIN_US)
            .min(lasts_us - MARGIN_US)
    }
}

/// How things move from picture to picture, over the latest ones.
#[derive(Debug, Default, Clone, Copy)]
struct Moves {
    /// Sums of the squares of how fast they go, and of how much faster or slower all of them
    /// together than from the picture before.
    speed: f64,
    change: f64,
    /// Of so many pictures.
    count: f64,
}

impl Moves {
    fn add(&mut self, more: Moves, passed_us: f64) {
        let keep = (-passed_us / LATELY_US).exp();
        self.speed = self.speed * keep + more.speed;
        self.change = self.change * keep + more.change;
        self.count = self.count * keep + more.count;
    }

    /// How far ahead it is worth to draw them, from 0 to 1.
    fn lead(&self) -> f64 {
        let little = self.count.max(1.0) * LITTLE;
        let restless = (self.change / (self.speed + little)).sqrt();
        ((RESTLESS - restless) / (RESTLESS - STEADY)).clamp(0.0, 1.0)
    }
}

#[derive(Default)]
struct State {
    course: Course,
    moves: Moves,
    /// The pictures the graphics card may still read.
    kept: VecDeque<(u64, DecodedFrame)>,
    plan: Option<Plan>,
    /// What the latest drawings stand for, the last one at the front.
    moments: VecDeque<u64>,
    speed: Speed,
    counts: Counts,
}

/// Since the last time somebody asked.
#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    /// Pictures of the stream and pictures in between that were shown.
    pub given: u32,
    pub drawn: u32,
    /// Of those in between: not done in time, but for the next refresh.
    pub older: u32,
    /// The one before stayed on screen: not done in time, or the next picture of the
    /// stream was not here yet.
    pub late: u32,
    pub missing: u32,
}

pub struct Between {
    card: Card,
    state: Mutex<State>,
}

/// Something new for the display.
pub enum Next {
    /// As the pacer says.
    Pacer,
    Nothing,
    Picture(DecodedFrame),
    /// An IOSurface that stays as it is while it is on screen, and the moment it shows by
    /// the host's clock.
    Drawn(*mut c_void, Resolution, u64),
}

impl Between {
    /// `None` if this Mac cannot. Takes a moment.
    pub fn new() -> Option<Between> {
        Some(Between {
            card: Card::new()?,
            state: Mutex::default(),
        })
    }

    /// The stream's next picture, which belongs on screen at `even` by the host's clock.
    pub fn push(&self, number: u64, even: i64, picture: &DecodedFrame) {
        let NativeSurface::IoSurface(surface) = &picture.surface else {
            return;
        };
        // SAFETY: the surface is alive, and `kept` holds it for as long as it is read.
        unsafe { sr_between_push(self.card.0.as_ptr(), surface.as_ptr(), number) };
        let mut state = lock(&self.state);
        if state.kept.len() >= KEPT {
            state.kept.pop_front();
        }
        state.kept.push_back((number, picture.clone()));
        state.course.push(number, even);
    }

    /// Whether there shall be pictures in between: there is room for them, and the
    /// graphics card is quick enough.
    pub fn worth(&self, refreshes_each: Option<f64>, lasts_us: f64) -> bool {
        lock(&self.state).speed.worth(refreshes_each, lasts_us)
    }

    /// Whether the pictures of the stream are needed here.
    pub fn on(&self) -> bool {
        let state = lock(&self.state);
        state.speed.on || state.course.moment().is_some()
    }

    /// How long before the display takes a picture it has to be begun, in microseconds.
    pub fn ahead_us(&self, lasts_us: f64) -> f64 {
        lock(&self.state).speed.ahead_us(lasts_us)
    }

    /// Begins with what belongs on screen at `at_us`.
    pub fn plan<T>(&self, at_us: i64, pacer: &Pacer<T>, lasts_us: f64, ahead_us: f64) {
        let mut state = lock(&self.state);
        state.moves.add(self.card.moved(), lasts_us);
        let lead = state.moves.lead();
        let best = state
            .speed
            .on
            .then(|| pacer.delay_between(ahead_us as i64, lead));
        let place = state
            .course
            .place(at_us, pacer.pace(at_us, lasts_us), best, lead);
        let picture = |state: &State, number| {
            state
                .kept
                .iter()
                .find(|(n, _)| *n == number)
                .map(|(_, p)| Plan::Picture(p.clone()))
        };
        state.plan = match place {
            Place::Off | Place::Keep => None,
            Place::Picture(number) => picture(&state, number),
            Place::Towards(number, phase) => {
                let trust = state.course.trust();
                // SAFETY: the pictures it reads are in `kept`.
                let drawing =
                    unsafe { sr_between_draw(self.card.0.as_ptr(), number, phase, trust) };
                if drawing == 1 {
                    let moment = state.course.moment().unwrap_or(0);
                    state.moments.push_front(moment);
                    state.moments.truncate(KEPT);
                }
                match picture(&state, number) {
                    Some(Plan::Picture(p)) if drawing != 0 => Some(Plan::Drawing(p.size)),
                    // They do not belong together: another size, or one is missing.
                    _ => picture(&state, if phase < 0.5 { number - 1 } else { number }),
                }
            }
        };
        if !matches!(state.plan, Some(Plan::Drawing(_))) {
            // SAFETY: only what is not on screen yet is given up.
            unsafe { sr_between_stale(self.card.0.as_ptr()) };
        }
        if place == Place::Off && !state.speed.on {
            state.kept.clear();
        }
    }

    /// What was planned, now that the display takes it. Waits for `wait` seconds at most.
    pub fn next(&self, wait: f64) -> Next {
        let mut state = lock(&self.state);
        if state.course.moment().is_none() && state.plan.is_none() {
            return Next::Pacer;
        }
        match state.plan.take() {
            None => {
                state.counts.missing += 1;
                Next::Nothing
            }
            Some(Plan::Picture(picture)) => {
                state.counts.given += 1;
                Next::Picture(picture)
            }
            Some(Plan::Drawing(size)) => {
                let mut older = 0;
                // SAFETY: a valid out-parameter. Nobody else asks for a picture or begins
                // with one meanwhile: `state` is locked.
                let surface = unsafe { sr_between_drawn(self.card.0.as_ptr(), wait, &mut older) };
                state.speed.add(!surface.is_null(), self.card.took());
                if surface.is_null() {
                    state.counts.late += 1;
                    return Next::Nothing;
                }
                state.counts.drawn += 1;
                state.counts.older += u32::from(older > 0);
                let moment = state.moments.get(older as usize).copied();
                Next::Drawn(surface, size, moment.unwrap_or(0))
            }
        }
    }

    /// The moment on screen, by the host's clock, while there are pictures in between.
    pub fn moment(&self) -> Option<u64> {
        lock(&self.state).course.moment()
    }

    /// How far ahead things are drawn at the moment, from 0 to 1.
    pub fn lead(&self) -> f64 {
        lock(&self.state).moves.lead()
    }

    /// Another session: nothing of the last one goes on.
    pub fn forget(&self) {
        *lock(&self.state) = State::default();
    }

    /// And how long the graphics card takes, and until half and almost all are ready.
    pub fn take_counts(&self) -> (Counts, [f64; 4]) {
        let mut state = lock(&self.state);
        let (search, draw) = state.speed.took_us;
        let [half, all] = [0.5, IN_TIME].map(|part| state.speed.ready_us(part).unwrap_or(0.0));
        (std::mem::take(&mut state.counts), [search, draw, half, all])
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    type Ref = *const c_void;
    const W: usize = 640;
    const H: usize = 384;

    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCVPixelBufferIOSurfacePropertiesKey: Ref;
        static kIOSurfaceYCbCrMatrix: Ref;
        static kCVImageBufferYCbCrMatrix_ITU_R_709_2: Ref;
        fn CFDictionaryCreate(
            allocator: Ref,
            keys: *const Ref,
            values: *const Ref,
            count: isize,
            for_keys: Ref,
            for_values: Ref,
        ) -> Ref;
        fn CFEqual(a: Ref, b: Ref) -> u8;
        fn CVPixelBufferCreate(
            allocator: Ref,
            width: usize,
            height: usize,
            format: u32,
            how: Ref,
            buffer: *mut *mut c_void,
        ) -> i32;
        fn CVPixelBufferGetIOSurface(buffer: *mut c_void) -> *mut c_void;
        fn IOSurfaceGetWidth(surface: *mut c_void) -> usize;
        fn IOSurfaceGetHeight(surface: *mut c_void) -> usize;
        fn IOSurfaceLock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBaseAddressOfPlane(surface: *mut c_void, plane: usize) -> *mut u8;
        fn IOSurfaceGetBytesPerRowOfPlane(surface: *mut c_void, plane: usize) -> usize;
        fn IOSurfaceSetValue(surface: *mut c_void, key: Ref, value: Ref);
        fn IOSurfaceCopyValue(surface: *mut c_void, key: Ref) -> Ref;
        fn IOSurfaceIncrementUseCount(surface: *mut c_void);
        fn IOSurfaceDecrementUseCount(surface: *mut c_void);
    }

    /// Calls `f` for each value of the picture: plane, x and y in that plane, where it is.
    fn each(surface: *mut c_void, deep: bool, mut f: impl FnMut(usize, usize, usize, *mut u8)) {
        // SAFETY: a surface with two planes, locked meanwhile.
        unsafe {
            let (width, height) = (IOSurfaceGetWidth(surface), IOSurfaceGetHeight(surface));
            assert_eq!(IOSurfaceLock(surface, 0, std::ptr::null_mut()), 0);
            for plane in 0..2 {
                let base = IOSurfaceGetBaseAddressOfPlane(surface, plane);
                let row = IOSurfaceGetBytesPerRowOfPlane(surface, plane);
                for y in 0..height >> plane {
                    for x in 0..width {
                        f(
                            plane,
                            x,
                            y,
                            base.add(y * row + x * if deep { 2 } else { 1 }),
                        );
                    }
                }
            }
            IOSurfaceUnlock(surface, 0, std::ptr::null_mut());
        }
    }

    /// What there is to see. In the other scene it is houses.
    fn world(x: f32, y: f32, other: bool) -> f32 {
        if other {
            let house = (x / 70.0).floor() * 7.0 + (y / 50.0).floor() * 13.0;
            return 60.0 + (house * house).rem_euclid(11.0) * 14.0;
        }
        let waves = (x * 0.21 + (y * 0.13).sin() * 2.0).sin() * 45.0
            + (y * 0.17 + x * 0.05).sin() * 35.0
            + (x * 0.043 - y * 0.031).sin() * 25.0;
        128.0 + waves
    }

    /// Where a value belongs in the whole picture. Colours have two for each point.
    fn place(plane: usize, x: usize, y: usize) -> (usize, usize) {
        if plane == 0 {
            (x, y)
        } else {
            (x / 2 * 2, y * 2)
        }
    }

    /// The world has moved by so much.
    fn value(plane: usize, x: usize, y: usize, moved: (f32, f32), other: bool) -> f32 {
        let (px, py) = place(plane, x, y);
        let (wx, wy) = (px as f32 - moved.0, py as f32 - moved.1);
        if plane == 0 {
            world(wx, wy, other)
        } else {
            128.0 + (world(wx + 90.0 * (x % 2) as f32, wy, other) - 128.0) / 3.0
        }
    }

    /// The same behind a sign on the glass, which has not.
    fn with_sign(plane: usize, x: usize, y: usize, moved: (f32, f32), other: bool) -> f32 {
        let (px, py) = place(plane, x, y);
        if (240..360).contains(&px) && (160..224).contains(&py) {
            return if (px / 12 + py / 12) % 2 == 0 {
                200.0
            } else {
                60.0
            };
        }
        value(plane, x, y, moved, other)
    }

    /// Whether there is a stroke of a figure. Between those the world is seen.
    fn stroke(x: usize, y: usize, shown: usize) -> bool {
        const FIGURES: [u8; 10] = [0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x07, 0x7F, 0x6F];
        if !(200..392).contains(&x) || !(150..186).contains(&y) || (x - 200) % 32 >= 20 {
            return false;
        }
        let figure = shown / 10usize.pow(5 - (x as u32 - 200) / 32) % 10;
        let (x, y) = ((x - 200) % 32, y - 150);
        let (left, right, above) = (x < 4, x >= 16, y < 18);
        [
            y < 4,
            right && above,
            right && !above,
            y >= 32,
            left && !above,
            left && above,
            (16..20).contains(&y),
        ]
        .iter()
        .enumerate()
        .any(|(i, there)| *there && FIGURES[figure] >> i & 1 == 1)
    }

    /// Never freed, there are few.
    pub fn blank(deep: bool, width: usize, height: usize) -> *mut c_void {
        let format = u32::from_be_bytes(if deep { *b"x420" } else { *b"420v" });
        let null = std::ptr::null();
        let mut buffer = std::ptr::null_mut();
        // SAFETY: valid pointers all the way, and constants of the system.
        unsafe {
            let (keys, values) = (
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            let nothing = CFDictionaryCreate(null, &null, &null, 0, keys, values);
            let how = CFDictionaryCreate(
                null,
                &kCVPixelBufferIOSurfacePropertiesKey,
                &nothing,
                1,
                keys,
                values,
            );
            assert_eq!(
                CVPixelBufferCreate(null, width, height, format, how, &mut buffer),
                0
            );
            CVPixelBufferGetIOSurface(buffer)
        }
    }

    /// `value` says what is where: plane, x and y in that plane.
    fn paint(
        deep: bool,
        width: usize,
        height: usize,
        value: impl Fn(usize, usize, usize) -> f32,
    ) -> *mut c_void {
        let surface = blank(deep, width, height);
        each(surface, deep, |plane, x, y, at| {
            let v = value(plane, x, y);
            // SAFETY: inside the picture.
            unsafe {
                if deep {
                    at.cast::<u16>().write((v * 256.0) as u16);
                } else {
                    at.write(v.round() as u8);
                }
            }
        });
        surface
    }

    pub fn picture(deep: bool, moved: (f32, f32), other: bool) -> *mut c_void {
        paint(deep, W, H, |plane, x, y| {
            with_sign(plane, x, y, moved, other)
        })
    }

    /// How far off brightness and colours are on average, at those places in the picture.
    fn off(
        surface: *mut c_void,
        deep: bool,
        there: impl Fn(usize, usize) -> bool,
        value: impl Fn(usize, usize, usize) -> f32,
    ) -> [f32; 2] {
        let mut sums = [(0.0, 0.0); 2];
        each(surface, deep, |plane, x, y, at| {
            let (px, py) = place(plane, x, y);
            if !there(px, py) {
                return;
            }
            // SAFETY: inside the picture.
            let v = unsafe {
                if deep {
                    f32::from(at.cast::<u16>().read()) / 256.0
                } else {
                    f32::from(at.read())
                }
            };
            sums[plane].0 += (v - value(plane, x, y)).abs();
            sums[plane].1 += 1.0;
        });
        sums.map(|(sum, count)| sum / count)
    }

    /// The graphics card, and how many pictures it has seen.
    struct Game {
        card: Card,
        number: u64,
    }

    impl Game {
        fn new() -> Option<Game> {
            let card = Card::new();
            if card.is_none() {
                eprintln!("skipped: there is no graphics card here");
            }
            Some(Game {
                card: card?,
                number: 0,
            })
        }

        /// Whether there can be something between this one and the one before.
        fn push(&mut self, picture: *mut c_void) -> bool {
            self.number += 1;
            // SAFETY: a surface that is never freed.
            unsafe { sr_between_push(self.card.0.as_ptr(), picture, self.number) != 0 }
        }

        /// So far on the way from the last but one to the last.
        fn draw(&self, phase: f32) -> *mut c_void {
            self.draw_softly(phase, 1.0)
        }

        /// When so much of what the last one has changed is seen already.
        fn draw_softly(&self, phase: f32, trust: f32) -> *mut c_void {
            let (card, mut older) = (self.card.0.as_ptr(), -1);
            // SAFETY: one thread.
            let drawn = unsafe {
                assert_eq!(sr_between_draw(card, self.number, phase, trust), 1);
                sr_between_drawn(card, 5.0, &mut older)
            };
            assert!(!drawn.is_null() && older == 0);
            drawn
        }
    }

    /// So many refreshes of 144 a second with 60 pictures of the stream, and how many of
    /// them were with pictures in between.
    fn go_on(speed: &mut Speed, refreshes: u32, takes: (u32, [f64; 3])) -> u32 {
        go_on_with(60.0, speed, refreshes, takes)
    }

    /// The same with `fps` of them.
    fn go_on_with(
        fps: f64,
        speed: &mut Speed,
        refreshes: u32,
        (each, took): (u32, [f64; 3]),
    ) -> u32 {
        let mut on = 0;
        for _ in 0..refreshes {
            if speed.worth(Some(144.0 / fps), 6_944.0) {
                on += 1;
                speed.add(on % each == 0, took);
            }
        }
        on
    }

    /// Every how many refreshes there is something new, and what it takes.
    const QUICK: (u32, [f64; 3]) = (1, [1_700.0, 1_000.0, 1_500.0]);
    const SLOW: (u32, [f64; 3]) = (2, [9_000.0, 9_000.0, 15_000.0]);
    const LATE: (u32, [f64; 3]) = (1, [2_000.0, 1_500.0, 9_000.0]);
    const TOO_LATE: (u32, [f64; 3]) = (3, [2_000.0, 1_500.0, 20_000.0]);

    /// A camera that follows a stick is drawn ahead, one that follows a mouse is not.
    #[test]
    fn only_what_moves_steadily_is_drawn_ahead() {
        let after = |moves: &mut Moves, seconds: u32, speed: f64, change: f64| {
            for _ in 0..60 * seconds {
                moves.add(
                    Moves {
                        speed,
                        change,
                        count: 1.0,
                    },
                    16_667.0,
                );
            }
            moves.lead()
        };
        let mut moves = Moves::default();
        assert_eq!(moves.lead(), 1.0, "nothing has moved yet");
        assert_eq!(after(&mut moves, 10, 0.0, 0.0), 1.0);
        assert_eq!(after(&mut moves, 1, 100.0, 1.0), 1.0, "a stick");
        assert_eq!(after(&mut moves, 10, 100.0, 30.0), 0.0, "a mouse");
        let some = after(&mut moves, 20, 100.0, 9.0);
        assert!((0.4..0.7).contains(&some), "{some}");
        assert!(after(&mut moves, 2, 100.0, 1.0) > some);
        assert_eq!(after(&mut moves, 10, 100.0, 1.0), 1.0, "that was long ago");
        assert_eq!(
            after(&mut moves, 20, 0.002, 0.002),
            1.0,
            "too little to be seen"
        );
    }

    #[test]
    fn a_short_jam_changes_nothing() {
        let mut speed = Speed::default();
        assert_eq!(go_on(&mut speed, 5, SLOW), 5, "nor does a slow beginning");
        assert_eq!(go_on(&mut speed, 1_000, QUICK), 1_000);
        assert_eq!(speed.ahead_us(6_944.0), 1_900.0);
        for _ in 0..20 {
            assert_eq!(go_on(&mut speed, 15, SLOW), 15);
            assert_eq!(go_on(&mut speed, 285, QUICK), 285);
        }
        // Each one comes a refresh late, but it does come.
        assert_eq!(go_on(&mut speed, 1_000, LATE), 1_000);
        assert_eq!(speed.ahead_us(6_944.0), 6_544.0);
    }

    #[test]
    fn after_a_long_jam_it_soon_goes_on() {
        let mut speed = Speed::default();
        for _ in 0..5 {
            assert_eq!(go_on(&mut speed, 3_000, QUICK), 3_000);
            for jam in [SLOW, TOO_LATE] {
                let on = go_on(&mut speed, 200, jam);
                assert!((20..120).contains(&on), "{on}");
                let on = go_on(&mut speed, 1_000, QUICK);
                assert!(on > 700, "{on}");
            }
        }
    }

    #[test]
    fn too_slow_a_graphics_card_is_left_alone() {
        for slow in [SLOW, TOO_LATE] {
            let mut speed = Speed::default();
            let minute = 60 * 144;
            let on = go_on(&mut speed, 10 * minute, slow);
            assert!(on < 300, "{on}");
            // Quick enough all of a sudden, that is noticed too.
            assert!(go_on(&mut speed, 10 * minute, QUICK) > 5 * minute);
        }
    }

    /// With almost as many pictures as refreshes there is little to win, and it must not
    /// make them older.
    #[test]
    fn a_fast_stream_needs_a_quick_graphics_card() {
        let mut speed = Speed::default();
        assert_eq!(go_on_with(120.0, &mut speed, 3_000, QUICK), 3_000);
        let slower = (1, [2_500.0, 1_500.0, 3_500.0]);
        assert_eq!(go_on_with(60.0, &mut speed, 3_000, slower), 3_000);
        let on = go_on_with(120.0, &mut speed, 3_000, slower);
        assert!(on < 200, "{on}");
        let mut speed = Speed::default();
        assert_eq!(
            go_on_with(140.0, &mut speed, 1_000, QUICK),
            0,
            "one for each refresh"
        );
        assert_eq!(go_on_with(130.0, &mut speed, 1_000, QUICK), 1_000);
        assert_eq!(
            go_on_with(139.0, &mut speed, 1_000, QUICK),
            1_000,
            "not on and off"
        );
    }

    #[test]
    fn what_somebody_still_looks_at_is_left_alone() {
        let Some(card) = Card::new() else {
            eprintln!("skipped: there is no graphics card here");
            return;
        };
        let card = card.0.as_ptr();
        for number in 1..=2 {
            // SAFETY: a surface that is never freed.
            unsafe { sr_between_push(card, picture(false, (0.0, 0.0), false), number) };
        }
        let draw = || {
            let mut older = 0;
            // SAFETY: one thread.
            unsafe {
                sr_between_draw(card, 2, 0.5, 1.0);
                sr_between_drawn(card, 0.5, &mut older)
            }
        };
        // Somebody keeps every one of them.
        let mut kept = Vec::new();
        loop {
            let drawn = draw();
            if drawn.is_null() {
                break;
            }
            assert!(!kept.contains(&drawn), "drawn on although it is in use");
            // SAFETY: a live surface, as below.
            unsafe { IOSurfaceIncrementUseCount(drawn) };
            kept.push(drawn);
        }
        assert_eq!(kept.len(), 16, "but not without end");
        for surface in &kept {
            // SAFETY: as above.
            unsafe { IOSurfaceDecrementUseCount(*surface) };
        }
        for _ in 0..40 {
            assert!(kept.contains(&draw()));
        }
    }

    #[test]
    fn what_is_drawn_belongs_between_the_pictures() {
        let Some(mut game) = Game::new() else {
            return;
        };
        // Nobody knows what comes in from the side, or from behind the sign.
        let sign = |x, y| (248..352).contains(&x) && (168..216).contains(&y);
        let free = |x, y| {
            let near = (220..380).contains(&x) && (144..240).contains(&y);
            (48..W - 48).contains(&x) && (48..H - 48).contains(&y) && !near
        };
        for deep in [false, true] {
            // It moves on evenly, 8 to the right and 4 down.
            assert!(
                !game.push(picture(deep, (0.0, 0.0), false)),
                "there is nothing before it"
            );
            game.push(picture(deep, (8.0, 4.0), false));
            let last = picture(deep, (16.0, 8.0), false);
            // SAFETY: a live surface, a key and what the decoder says there.
            let matrix = unsafe { kCVImageBufferYCbCrMatrix_ITU_R_709_2 };
            unsafe { IOSurfaceSetValue(last, kIOSurfaceYCbCrMatrix, matrix) };
            assert!(game.push(last));
            for phase in [0.25, 0.5, 0.8, 1.4, 1.75] {
                let drawn = game.draw(phase);
                let moved = (8.0 + 8.0 * phase, 4.0 + 4.0 * phase);
                let value = |plane, x, y| with_sign(plane, x, y, moved, false);
                let [world, colours] = off(drawn, deep, free, value);
                let [sign, _] = off(drawn, deep, sign, value);
                println!("{deep} {phase}: {world:.2} {sign:.2} {colours:.2}");
                assert!(
                    world < 1.0 && sign < 0.5 && colours < 1.0,
                    "{deep} {phase}: {world} {sign} {colours}"
                );
                // SAFETY: a live surface and a key.
                let same = unsafe {
                    let colours = IOSurfaceCopyValue(drawn, kIOSurfaceYCbCrMatrix);
                    !colours.is_null() && CFEqual(colours, matrix) != 0
                };
                assert!(same, "shown with other colours than the stream");
            }
            // Something else altogether: no mixture of both, but the nearer one.
            game.push(picture(deep, (0.0, 0.0), true));
            for (phase, moved, other) in [(0.3, (16.0, 8.0), false), (0.7, (0.0, 0.0), true)] {
                let value = |plane, x, y| with_sign(plane, x, y, moved, other);
                let [world, _] = off(game.draw(phase), deep, free, value);
                println!("{deep} {phase}: {world:.2} of another scene");
                assert!(world < 1.0, "{deep} {phase}: {world}");
            }
        }
        // SAFETY: only asks.
        let next = unsafe { sr_between_draw(game.card.0.as_ptr(), game.number + 1, 0.5, 1.0) };
        assert_eq!(next, 0, "nobody knows that one");
    }

    /// The camera suddenly turns twice as fast. What was drawn ahead went on as before, and
    /// goes over from there to where things are.
    #[test]
    fn what_has_changed_comes_in_softly() {
        let Some(mut game) = Game::new() else {
            return;
        };
        for i in [0u8, 1, 2, 4] {
            let moved = (8.0 * f32::from(i), 4.0 * f32::from(i));
            game.push(paint(false, W, H, |plane, x, y| {
                value(plane, x, y, moved, false)
            }));
        }
        let free = |x, y| (48..W - 48).contains(&x) && (48..H - 48).contains(&y);
        for (phase, trust, way) in [
            (1.5, 0.0, 3.5),
            (1.5, 0.5, 4.25),
            (1.5, 1.0, 5.0),
            (0.8, 0.5, 3.2),
        ] {
            let value = |plane, x, y| value(plane, x, y, (8.0 * way, 4.0 * way), false);
            let [world, colours] = off(game.draw_softly(phase, trust), false, free, value);
            println!("{phase} {trust}: {world:.2} {colours:.2}");
            assert!(
                world < 2.0 && colours < 2.0,
                "{phase} {trust}: {world} {colours}"
            );
        }
    }

    /// Somebody seen from behind while the camera turns, drawn ahead: there is only one of
    /// him, and what comes out from behind him looks like the world.
    #[test]
    fn nobody_is_seen_twice() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let him = |x: usize, y: usize, i: f32| {
            let (x, y) = (x as f32 - (280.0 + 0.8 * i), y as f32 - (120.0 + 0.6 * i));
            (0.0..80.0).contains(&x) && (0.0..150.0).contains(&y)
        };
        // He is bright, and the world is dark.
        let look = |i: f32| {
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                match (him(px, py, i), plane) {
                    (true, 0) => {
                        130.0 + 0.45 * value(plane, x, y, (31.0 + 0.8 * i, 77.0 + 0.6 * i), false)
                    }
                    (false, 0) => 0.45 * value(plane, x, y, (-13.0 * i, 0.0), false),
                    _ => 128.0,
                }
            }
        };
        for i in 0..5u8 {
            game.push(paint(false, W, H, look(f32::from(i))));
        }
        for phase in [1.3, 1.7, 2.0, 2.3] {
            let (drawn, now) = (game.draw(phase), 3.0 + phase);
            // The world goes to the left: that is where it comes out.
            let hidden =
                |x: usize| (280.0 - 13.0 * (phase - 1.0) - 6.0..288.0).contains(&(x as f32));
            let near = |x: usize, y: usize| (200..440).contains(&x) && (80..310).contains(&y);
            let [there, _] = off(drawn, false, |x, y| near(x, y) && !hidden(x), look(now));
            let (mut bright, mut all) = (0.0, 0.0);
            each(drawn, false, |plane, x, y, at| {
                if plane == 0 && (130..262).contains(&y) && hidden(x) && !him(x + 5, y, now) {
                    all += 1.0;
                    // SAFETY: inside the picture.
                    bright += f32::from(u8::from(unsafe { at.read() } > 124));
                }
            });
            println!(
                "{phase}: {there:.2}, {:.1} % of him where he is not",
                100.0 * bright / all
            );
            assert!(
                there < 3.0 && bright / all < 0.02,
                "{phase}: {there} {bright} of {all}"
            );
        }
    }

    /// Money or time in front of a world that goes past: no stroke is torn, and a figure
    /// that changes is one or the other.
    #[test]
    fn figures_stay_whole_in_front_of_the_world() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let look = |moved: f32, shown: usize| {
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                match (stroke(px, py, shown), plane) {
                    (true, 0) => 230.0,
                    (true, _) => 128.0,
                    _ => value(plane, x, y, (9.0 * moved, 3.0 * moved), false),
                }
            }
        };
        let (before, after) = (123_456, 123_987);
        for i in 0..24u8 {
            game.push(paint(false, W, H, look(f32::from(i), before)));
        }
        game.push(paint(false, W, H, look(24.0, after)));
        for (phase, shown) in [(0.3, before), (0.7, after), (1.4, after)] {
            let drawn = game.draw(phase);
            let [strokes, _] = off(drawn, false, |x, y| stroke(x, y, shown), look(0.0, shown));
            let around = |x, y| {
                let near = (190..402).contains(&x) && (140..196).contains(&y);
                near && !stroke(x, y, before) && !stroke(x, y, after)
            };
            let [world, _] = off(drawn, false, around, look(23.0 + phase, shown));
            println!("{phase}: {strokes:.2} {world:.2}");
            assert!(strokes < 12.0 && world < 9.0, "{phase}: {strokes} {world}");
        }
    }

    /// A crosshair opens with every shot. It is whole in the first picture that can be drawn.
    #[test]
    fn what_has_just_appeared_is_whole() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let cross = |x: usize, y: usize, gap: usize| {
            let (x, y) = (x.abs_diff(301), y.abs_diff(201));
            x.min(y) < 2 && (gap..gap + 14).contains(&x.max(y))
        };
        let look = |moved: f32, gap: usize| {
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                match (cross(px, py, gap), plane) {
                    (true, 0) => 235.0,
                    (true, _) => 128.0,
                    _ => value(plane, x, y, (11.0 * moved, 7.0 * moved), false),
                }
            }
        };
        let mut moved = 0.0;
        for gap in [1_000, 8, 20, 14] {
            for _ in 0..2 {
                moved += 1.0;
                game.push(paint(false, W, H, look(moved, gap)));
            }
            for phase in [0.3, 0.6, 1.3] {
                let drawn = game.draw(phase);
                let value = look(moved - 1.0 + phase, gap);
                let near = |x: usize, y: usize| (260..342).contains(&x) && (160..242).contains(&y);
                let [world, _] = off(drawn, false, |x, y| near(x, y) && !cross(x, y, gap), value);
                let [lines, _] = off(drawn, false, |x, y| cross(x, y, gap), value);
                println!("{gap} {phase}: {lines:.2} {world:.2}");
                assert!(
                    (gap > W || lines < 9.0) && world < 5.0,
                    "{gap} {phase}: {lines} {world}"
                );
            }
        }
    }

    /// Somebody runs past, and nobody else moves.
    #[test]
    fn the_world_stands_still_behind_what_runs_past() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let inside = |x: usize, y: usize, at: f32| {
            (at..at + 70.0).contains(&(x as f32)) && (120..240).contains(&y)
        };
        let look = |at: f32| {
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                let moved = if inside(px, py, at) {
                    (at + 31.0, 77.0)
                } else {
                    (0.0, 0.0)
                };
                value(plane, x, y, moved, false)
            }
        };
        for step in [6.0, 12.0, 24.0] {
            for i in 0..4u8 {
                game.push(paint(false, W, H, look(60.0 + step * f32::from(i))));
            }
            for phase in [0.25, 0.5, 0.75] {
                let at = 60.0 + step * (2.0 + phase);
                let near = |x: usize, y: usize| {
                    (at - 40.0..at + 110.0).contains(&(x as f32)) && (80..280).contains(&y)
                };
                let [there, _] = off(game.draw(phase), false, near, look(at));
                println!("{step} {phase}: {there:.2}");
                assert!(there < 9.0, "{step} {phase}: {there}");
            }
        }
    }

    /// What leaves the picture is still there until it has left.
    #[test]
    fn the_edges_are_no_exception() {
        let Some(mut game) = Game::new() else {
            return;
        };
        for i in 0..3u8 {
            let moved = (24.0 * f32::from(i), 0.0);
            game.push(paint(false, W, H, |plane, x, y| {
                value(plane, x, y, moved, false)
            }));
        }
        for phase in [0.3, 0.5, 0.7] {
            let value = |plane, x, y| value(plane, x, y, (24.0 + 24.0 * phase, 0.0), false);
            let [left, _] = off(game.draw(phase), false, |x, _| x < 24, value);
            let [right, _] = off(game.draw(phase), false, |x, _| x >= W - 24, value);
            println!("{phase}: {left:.2} {right:.2}");
            assert!(left < 7.0 && right < 7.0, "{phase}: {left} {right}");
        }
    }

    /// Like snow on an old television: there is nothing in between, so one of both is shown.
    #[test]
    fn what_nobody_can_follow_stays_as_it_is() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let look = |i: usize| {
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                if px < W / 2 {
                    return value(plane, x, y, (6.0 * i as f32, 0.0), false);
                }
                let mut grain =
                    (px / 6 + py / 6 * 1_000 + (3 * i + plane * (1 + x % 2)) * 1_000_000) as u32;
                for _ in 0..3 {
                    grain = (grain ^ grain >> 15).wrapping_mul(2_654_435_761);
                }
                (grain >> 24) as f32
            }
        };
        for i in 0..4 {
            game.push(paint(false, W, H, look(i)));
        }
        for (phase, shown) in [(0.3, 2), (0.7, 3), (1.4, 3)] {
            let [snow, colours] = off(game.draw(phase), false, |x, _| x >= W / 2 + 48, look(shown));
            println!("{phase}: {snow:.2} {colours:.2}");
            assert!(snow < 5.0 && colours < 5.0, "{phase}: {snow} {colours}");
        }
    }

    /// It is searched in a picture that is a quarter as wide and high.
    #[test]
    fn a_large_picture_is_no_exception() {
        let Some(mut game) = Game::new() else {
            return;
        };
        let (width, height) = (2880, 1760);
        let some: Vec<f32> = (0..W * H)
            .map(|i| world((i % W) as f32 / 3.0, (i / W) as f32 / 3.0, false))
            .collect();
        let look = |moved: usize| {
            let some = &some;
            move |plane, x, y| {
                let (px, py) = place(plane, x, y);
                some[(py + 2 * H - moved / 2) % H * W + (px + W - moved) % W]
            }
        };
        for i in 0..3 {
            game.push(paint(false, width, height, look(16 * i)));
        }
        for (phase, moved) in [(0.25, 20), (0.5, 24), (1.5, 40)] {
            let free = |x, y| (48..width - 48).contains(&x) && (48..height - 48).contains(&y);
            let [world, colours] = off(game.draw(phase), false, free, look(moved));
            println!("{phase}: {world:.2} {colours:.2}");
            assert!(world < 1.0 && colours < 1.0, "{phase}: {world} {colours}");
        }
    }
}
