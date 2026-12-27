//! Client window: shows decoded frames and turns window events into input.

use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use sr_audio::PcmQueue;
use sr_core::{CursorShape, DecodedFrame, InputEvent, MouseButton, NativeSurface};
use sr_input::keymap::hid_from_mac;
use sr_input::macos::INJECTED_EVENT_TAG;
use sr_transport::Waker;
use sr_viewer::health::{loudness, summary};
use sr_viewer::pacer::Pacer;
use sr_viewer::{Cost, Pointer, Quality, Remote, Session};

use crate::between::{Between, Next};
use crate::media::{age, evenness};

const MOVE: c_int = 1;
const BUTTON: c_int = 2;
const SCROLL: c_int = 3;
const KEY: c_int = 4;
const RELEASE: c_int = 5;
const MOVE_REL: c_int = 6;
const QUALITY: c_int = 7;
const TICK: c_int = 8;
const END: c_int = 9;

/// Silence after which the user is told that something is wrong.
const SILENCE: Duration = Duration::from_secs(2);

type Callback = extern "C" fn(*mut c_void, c_int, c_int, c_int, f64, f64);
type OnRefresh = extern "C" fn(*const c_void, f64, f64);

extern "C" {
    fn sr_win_run(
        title: *const c_char,
        fullscreen: c_int,
        ignore_tag: i64,
        ctx: *mut c_void,
        cb: Callback,
        screen: *const c_void,
        refresh: OnRefresh,
    );
    fn sr_win_show(surface: *mut c_void, width: u32, height: u32);
    fn sr_win_quit();
    fn CACurrentMediaTime() -> f64;
    fn sr_win_text(numbers: c_int, text: *const c_char);
    fn sr_win_shape(rgba: *const u8, width: u32, height: u32, hot_x: u32, hot_y: u32);
    fn sr_win_pointer(apart: c_int, elsewhere: c_int, x: f64, y: f64, across: u32, down: u32);
    fn sr_cost() -> c_int;
    fn sr_quality(height: *mut c_int, fps: *mut c_int, mbit: *mut c_int, pointer: *mut c_int);
    fn sr_boost() -> c_int;
    fn sr_bass() -> c_int;
    fn sr_smooth() -> c_int;
    fn sr_wait_until(at: f64);
    fn sr_punctual(every: f64);
    fn sr_host_form(
        message: *const c_char,
        name: *mut c_char,
        name_cap: usize,
        address: *mut c_char,
        address_cap: usize,
        key: *mut c_char,
        key_cap: usize,
    ) -> c_int;
    fn sr_confirm(question: *const c_char, yes: *const c_char, grave: c_int) -> c_int;
    fn sr_picker_update(rows: *const c_char);
    fn sr_picker_say(number: u64, message: *const c_char);
    fn sr_picker_wait(number: u64) -> c_int;
    fn sr_picker_ready(number: u64);
    fn sr_picker_close();
    fn sr_pick_host(
        message: *const c_char,
        rows: *const c_char,
        selected: *mut c_char,
        cap: usize,
    ) -> c_int;
}

/// The Cmd keys, which are Windows keys for the host.
const COMMAND: [u16; 2] = [0xE3, 0xE7];
/// All keys that do nothing on their own.
const MODIFIERS: std::ops::RangeInclusive<u16> = 0xE0..=0xE7;

/// Turns raw window events into protocol events and remembers what is held.
#[derive(Default)]
pub struct Translator {
    keys: Vec<u16>,
    buttons: u8,
    /// A Cmd key that is down, while it is not clear yet what for: Cmd+Tab and the
    /// like are for this Mac, and the host would only open its start menu.
    command: Option<u16>,
}

impl Translator {
    /// `a`/`b` are the position (0..1) for moves and the amounts for scrolls. For a
    /// key that goes up, `a` tells whether this Mac has used it for a shortcut.
    pub fn translate(
        &mut self,
        kind: c_int,
        code: c_int,
        down: bool,
        a: f64,
        b: f64,
        out: &mut Vec<InputEvent>,
    ) {
        match kind {
            MOVE => {
                // `as` saturates, so out-of-range values cannot wrap around.
                let norm = |v: f64| (v * f64::from(u16::MAX)).round() as u16;
                out.push(InputEvent::MouseMoveAbs {
                    x: norm(a),
                    y: norm(b),
                });
            }
            MOVE_REL => {
                let (dx, dy) = (a.round() as i16, b.round() as i16);
                if dx != 0 || dy != 0 {
                    out.push(InputEvent::MouseMoveRel { dx, dy });
                }
            }
            BUTTON if (0..5).contains(&code) => {
                if down {
                    self.press_command(out);
                    self.buttons |= 1 << code;
                } else {
                    self.buttons &= !(1 << code);
                }
                out.push(InputEvent::MouseButton {
                    btn: MouseButton::from_u8(code as u8),
                    down,
                });
            }
            SCROLL => {
                let (dx, dy) = (a.round() as i16, b.round() as i16);
                if dx != 0 || dy != 0 {
                    out.push(InputEvent::Scroll { dx, dy });
                }
            }
            KEY => {
                let Some(hid_usage) = u16::try_from(code).ok().and_then(hid_from_mac) else {
                    return;
                };
                if COMMAND.contains(&hid_usage) {
                    if down {
                        self.command = Some(hid_usage);
                        return;
                    }
                    if a != 0.0 {
                        self.command = None;
                    }
                    // Pressed alone, it opens the start menu.
                    self.press_command(out);
                    if !self.keys.contains(&hid_usage) {
                        return;
                    }
                } else if down && !MODIFIERS.contains(&hid_usage) {
                    self.press_command(out);
                }
                self.keys.retain(|&k| k != hid_usage);
                if down {
                    self.keys.push(hid_usage);
                }
                out.push(InputEvent::Key { hid_usage, down });
            }
            RELEASE => {
                self.command = None;
                for hid_usage in self.keys.drain(..) {
                    out.push(InputEvent::Key {
                        hid_usage,
                        down: false,
                    });
                }
                for code in 0..5u8 {
                    if self.buttons & (1 << code) != 0 {
                        out.push(InputEvent::MouseButton {
                            btn: MouseButton::from_u8(code),
                            down: false,
                        });
                    }
                }
                self.buttons = 0;
            }
            _ => {}
        }
    }

    /// The Cmd key was meant for the host.
    fn press_command(&mut self, out: &mut Vec<InputEvent>) {
        if let Some(hid_usage) = self.command.take() {
            self.keys.push(hid_usage);
            out.push(InputEvent::Key {
                hid_usage,
                down: true,
            });
        }
    }
}

/// The session behind the window, which changes when it has to reconnect.
#[derive(Clone)]
pub struct Live {
    waker: Waker,
    remote: Remote,
    decoding_us: Arc<AtomicU64>,
    sound: PcmQueue,
}

/// A picture in between that is not ready when the display takes it gets this much more
/// time, in seconds.
const LAST_MOMENT: f64 = 0.0004;

/// How the session is doing goes to the log this often.
const LOG_SECONDS: u64 = 10;

/// What the window and the network thread share.
#[derive(Default)]
pub struct Desk {
    /// The picture to ask a host for, and what menu and screen said last.
    quality: Mutex<Quality>,
    chosen: Mutex<Quality>,
    live: Mutex<Option<Live>>,
    screen: Arc<Screen>,
}

/// Takes the decoded pictures and shows each one when its time has come.
#[derive(Default)]
pub struct Screen {
    pacer: Mutex<Pacer<DecodedFrame>>,
    /// The picture on screen. While it is held, the decoder leaves its memory
    /// alone.
    shown: Mutex<Option<DecodedFrame>>,
    /// Pictures so far.
    pushed: AtomicU64,
    /// Draws others between them, if that is wanted.
    between: OnceLock<(Between, Sender<Refresh>)>,
    smooth: AtomicBool,
    /// What the window believes the PC's pointer looks like.
    shape: Mutex<Option<Arc<CursorShape>>>,
    /// For the log: when each one left the encoder and when it was shown.
    timing: Mutex<Vec<(u64, u64)>>,
    /// And how long the quickest of them took to come here, by two clocks.
    quickest_us: Mutex<Option<i64>>,
    /// Seconds since that was in the log.
    seconds: AtomicU64,
}

impl Screen {
    /// Any thread.
    pub fn push(&self, picture: DecodedFrame) {
        // SAFETY: no arguments. It is the clock of the display's refreshes.
        let now = unsafe { CACurrentMediaTime() };
        let made = picture.pts_us;
        let took = (now * 1e6) as i64 - made as i64;
        let quickest = &mut *lock(&self.quickest_us);
        *quickest = Some(quickest.map_or(took, |quickest| quickest.min(took)));
        let number = self.pushed.fetch_add(1, Ordering::Relaxed) + 1;
        let between = self
            .between()
            .filter(|b| b.on())
            .map(|b| (b, picture.clone()));
        let even = lock(&self.pacer).push(picture, made, (now * 1e6) as u64);
        if let Some((between, picture)) = between {
            between.push(number, even, &picture);
        }
    }

    /// Whether to draw pictures between those of the stream, as chosen in the menu.
    fn choose_smooth(self: &Arc<Self>) {
        // SAFETY: only reads a setting.
        self.set_smooth(unsafe { sr_smooth() } != 0);
    }

    fn set_smooth(self: &Arc<Self>, on: bool) {
        if self.smooth.swap(on, Ordering::Relaxed) || !on || self.between.get().is_some() {
            return;
        }
        let screen = Arc::downgrade(self);
        std::thread::spawn(move || draw_between(&screen));
    }

    fn between(&self) -> Option<&Between> {
        self.between.get().map(|(between, _)| between)
    }

    /// Begins with what belongs on screen at the refresh `next`.
    fn plan(&self, between: &Between, next: &Refresh, ahead_us: f64) {
        let (at_us, lasts_us) = ((next.at * 1e6) as u64, next.lasts * 1e6);
        let pacer = lock(&self.pacer);
        let each = pacer.refreshes_each(at_us);
        between.worth(
            each.filter(|_| self.smooth.load(Ordering::Relaxed)),
            lasts_us,
        );
        between.plan(at_us as i64, &pacer, lasts_us, ahead_us);
    }

    /// How to draw the PC's pointer from now on; `None` while it is in the picture.
    /// Any thread.
    pub fn point(&self, pointer: Option<&Pointer>) {
        let shape = pointer.and_then(|p| p.shape.as_ref());
        let mut known = lock(&self.shape);
        let same = match (&*known, shape) {
            (Some(known), Some(shape)) => Arc::ptr_eq(known, shape),
            (known, shape) => known.is_none() && shape.is_none(),
        };
        if !same {
            let (rgba, [width, height, hot_x, hot_y]) =
                shape.map_or((std::ptr::null(), [0; 4]), |s| {
                    (
                        s.rgba.as_ptr(),
                        [s.width, s.height, s.hotspot_x, s.hotspot_y].map(u32::from),
                    )
                });
            // SAFETY: as many pixels as the size says, which the shim copies.
            unsafe { sr_win_shape(rgba, width, height, hot_x, hot_y) };
            *known = shape.cloned();
        }
        let at = pointer.and_then(|p| p.at);
        let [x, y] = at.map_or([0.0; 2], |(x, y)| [x, y].map(|v| f64::from(v) / 65_536.0));
        let (across, down) = pointer.map_or((0, 0), |p| p.display);
        let (apart, elsewhere) = (pointer.is_some().into(), at.is_some().into());
        // SAFETY: only takes numbers. In the order of these calls.
        unsafe { sr_win_pointer(apart, elsewhere, x, y, across.into(), down.into()) };
    }

    /// The display takes a new picture at `at`. The thread of the display's refreshes.
    fn refresh(&self, at: f64, lasts: f64) {
        // Until the last moment: a picture that comes in meanwhile would lose a whole
        // refresh.
        wait_until(at);
        let (at_us, lasts_us) = ((at * 1e6) as u64, lasts * 1e6);
        let picture = lock(&self.pacer).next(at_us, lasts_us);
        let Some((between, planner)) = self.between.get() else {
            return self.show(picture, None, at_us);
        };
        match between.next(LAST_MOMENT) {
            Next::Pacer => self.show(picture, None, at_us),
            Next::Nothing => {}
            Next::Picture(picture) => self.show(Some(picture), between.moment(), at_us),
            Next::Drawn(surface, size, moment) => {
                // SAFETY: the surface is alive; the shim called this function.
                unsafe { sr_win_show(surface, size.width, size.height) };
                lock(&self.timing).push((moment, at_us));
            }
        }
        let _ = planner.send(Refresh {
            at: at + lasts,
            lasts,
        });
    }

    /// Only while the shim calls `refresh`. `moment` is what the picture stands for, by the
    /// host's clock, if that is not when it was made.
    fn show(&self, picture: Option<DecodedFrame>, moment: Option<u64>, at_us: u64) {
        let Some(picture) = picture else {
            return;
        };
        if let NativeSurface::IoSurface(surface) = &picture.surface {
            // SAFETY: the surface is alive here and the shim's layer keeps it.
            unsafe { sr_win_show(surface.as_ptr(), picture.size.width, picture.size.height) };
        }
        lock(&self.timing).push((moment.unwrap_or(picture.pts_us), at_us));
        *lock(&self.shown) = Some(picture);
    }
}

/// The display takes a picture at `at` and shows it for `lasts` seconds.
struct Refresh {
    at: f64,
    lasts: f64,
}

/// Thread that begins with each picture in between. It cannot be the one of the display's
/// refreshes: that one is called too late for this, and if it is still busy with the next
/// one then, only half as often.
fn draw_between(screen: &Weak<Screen>) {
    let (tx, refreshes): (_, Receiver<Refresh>) = channel();
    // That takes a moment.
    let Some(between) = Between::new() else {
        return;
    };
    if let Some(screen) = screen.upgrade() {
        let _ = screen.between.set((between, tx));
    }
    let mut every = 0.0;
    while let Ok(next) = refreshes.recv() {
        let Some(screen) = screen.upgrade() else {
            return;
        };
        let Some(between) = screen.between() else {
            return;
        };
        if every != next.lasts {
            every = next.lasts;
            // SAFETY: about this thread only.
            unsafe { sr_punctual(every) };
        }
        let ahead_us = between.ahead_us(next.lasts * 1e6);
        wait_until(next.at - ahead_us / 1e6);
        screen.plan(between, &next, ahead_us);
    }
}

/// By the clock of the display's refreshes.
fn wait_until(at: f64) {
    // SAFETY: only waits.
    unsafe { sr_wait_until(at) };
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Desk {
    /// With the picture to ask the first host for. Main thread.
    pub fn new(quality: Quality) -> Desk {
        Desk {
            quality: Mutex::new(quality),
            chosen: Mutex::new(chosen_quality()),
            ..Desk::default()
        }
    }

    /// Where the pictures of the session go.
    pub fn screen(&self) -> Arc<Screen> {
        Arc::clone(&self.screen)
    }

    /// The window now belongs to this session.
    pub fn attach(&self, session: &Session, decoding_us: Arc<AtomicU64>, sound: PcmQueue) {
        let remote = session.remote();
        choose_sound(&sound);
        remote.set_cost(cost());
        remote.set_quality(*lock(&self.quality));
        // The host may have started anew, and its clock with it.
        *lock(&self.screen.pacer) = Pacer::default();
        if let Some(between) = self.screen.between() {
            between.forget();
        }
        self.screen.choose_smooth();
        *lock(&self.live) = Some(Live {
            waker: session.waker(),
            remote,
            decoding_us,
            sound,
        });
    }

    /// The session is over.
    pub fn detach(&self) {
        *lock(&self.live) = None;
    }

    /// End the wait of the session, if there is one.
    pub fn wake(&self) {
        if let Some(live) = lock(&self.live).as_ref() {
            live.waker.wake();
        }
    }

    /// Something was chosen in the menu, or else the window is on another screen.
    /// That is no reason to forget what the command line asked for.
    fn change(&self, chosen: Quality, in_menu: bool) {
        let before = std::mem::replace(&mut *lock(&self.chosen), chosen);
        let quality = {
            let mut quality = lock(&self.quality);
            if in_menu || *quality == before {
                *quality = chosen;
            }
            *quality
        };
        self.screen.choose_smooth();
        if let Some(live) = lock(&self.live).as_ref() {
            live.remote.set_quality(quality);
            choose_sound(&live.sound);
        }
    }

    fn tick(&self) {
        let Some(live) = lock(&self.live).clone() else {
            return;
        };
        live.remote.set_cost(cost());
        let health = live.remote.health();
        say(if health.silent < SILENCE {
            ""
        } else {
            "Verbindung hakt …"
        });
        let mut numbers = summary(&health, live.decoding_us.load(Ordering::Relaxed));
        if let Some((counts, times)) = self.screen.between().map(Between::take_counts) {
            if counts.drawn > 0 {
                let shown = counts.drawn + counts.given;
                numbers += &format!("  ·  mit Zwischenbildern {shown}/s");
                log::debug!("{counts:?}, {times:.0?} µs");
            }
        }
        if self.screen.seconds.fetch_add(1, Ordering::Relaxed) % LOG_SECONDS == LOG_SECONDS - 1 {
            let timing = std::mem::take(&mut *lock(&self.screen.timing));
            let quickest = lock(&self.screen.quickest_us).take().unwrap_or(0);
            let age = age(&timing, quickest);
            let shown = timing.len();
            let lead = self.screen.between().map_or(0.0, Between::lead);
            let even = evenness(&timing);
            log::info!("{numbers}  ·  {shown} shown: {even} age_ms={age:.1} lead={lead:.2}");
        }
        let sound = loudness(live.sound.take_peak());
        write(1, &format!("{numbers}  ·  {sound}"));
    }
}

fn write(numbers: c_int, line: &str) {
    let line = c_string(line);
    // SAFETY: NUL-terminated; the shim copies it before returning.
    unsafe { sr_win_text(numbers, line.as_ptr()) };
}

/// Show a message on top of the picture, or take it away with "". Any thread.
pub fn say(message: &str) {
    write(0, message);
}

/// How much louder and with how much bass to play the sound, as chosen in the menu. Any
/// thread.
fn choose_sound(sound: &PcmQueue) {
    // SAFETY: only read settings.
    let (boost, bass) = unsafe { (sr_boost().clamp(0, 16) as u16, sr_bass() != 0) };
    log::debug!("sound played {}-fold, more bass: {bass}", boost.max(1));
    sound.set_boost(boost);
    sound.set_bass(bass);
}

/// What the data costs at the moment. macOS takes a moment to find out after the first
/// time that it is asked. Any thread.
pub fn cost() -> Cost {
    // SAFETY: no arguments.
    Cost::from_number(unsafe { sr_cost() })
}

/// The picture chosen in the menu. Main thread.
pub fn chosen_quality() -> Quality {
    let (mut height, mut fps, mut mbit, mut pointer) = (0, 0, 0, 0);
    // SAFETY: four valid out-parameters.
    unsafe { sr_quality(&mut height, &mut fps, &mut mbit, &mut pointer) };
    let height = height.clamp(0, 4320) as u16;
    Quality {
        // Only the height counts; the picture keeps its shape.
        width: if height > 0 { 7680 } else { 0 },
        height,
        fps: fps.clamp(0, 240) as u8,
        own_pointer: pointer != 0,
        ..Quality::default()
    }
    .taking(mbit)
}

struct Context<'a> {
    translator: Translator,
    tx: Sender<InputEvent>,
    desk: Arc<Desk>,
    events: Vec<InputEvent>,
    end: &'a dyn Fn(),
}

extern "C" fn on_window_event(
    ctx: *mut c_void,
    kind: c_int,
    code: c_int,
    down: c_int,
    a: f64,
    b: f64,
) {
    // SAFETY: `ctx` is the Context owned by `run`, only used on the main thread
    // while `sr_win_run` is on the stack.
    let ctx = unsafe { &mut *ctx.cast::<Context>() };
    match kind {
        QUALITY => return ctx.desk.change(chosen_quality(), code != 0),
        TICK => return ctx.desk.tick(),
        END => return (ctx.end)(),
        _ => {}
    }
    ctx.translator
        .translate(kind, code, down != 0, a, b, &mut ctx.events);
    if ctx.events.is_empty() {
        return;
    }
    for event in ctx.events.drain(..) {
        let _ = ctx.tx.send(event);
    }
    ctx.desk.wake();
}

extern "C" fn on_refresh(screen: *const c_void, at: f64, lasts: f64) {
    // SAFETY: the `Screen` of `run`, which keeps it alive until the shim is done
    // with it. It is only ever shared.
    unsafe { &*screen.cast::<Screen>() }.refresh(at, lasts);
}

/// Show the window and block until it closes. If the whole app is quit instead,
/// this never returns and `end` is the last thing to run. Must be the main thread.
pub fn run(title: &str, fullscreen: bool, tx: Sender<InputEvent>, desk: Arc<Desk>, end: &dyn Fn()) {
    let title = CString::new(title.replace('\0', "")).unwrap_or_default();
    let screen = desk.screen();
    let mut ctx = Context {
        translator: Translator::default(),
        tx,
        desk,
        events: Vec::new(),
        end,
    };
    // SAFETY: `title`, `ctx` and `screen` outlive the call, which returns after
    // the window, its event monitor and the thread of the refreshes are gone.
    unsafe {
        sr_win_run(
            title.as_ptr(),
            c_int::from(fullscreen),
            INJECTED_EVENT_TAG,
            std::ptr::from_mut(&mut ctx).cast(),
            on_window_event,
            Arc::as_ptr(&screen).cast(),
            on_refresh,
        );
    }
}

fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// A NUL-terminated buffer the shim may overwrite.
fn buffer(value: &str) -> [u8; 256] {
    let mut buf = [0u8; 256];
    let mut n = value.len().min(buf.len() - 1);
    while !value.is_char_boundary(n) {
        n -= 1;
    }
    buf[..n].copy_from_slice(&value.as_bytes()[..n]);
    buf
}

fn text(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// What the user chose in the host list; the text is `name<TAB>address`.
pub enum Choice {
    Quit,
    Connect(String),
    Add,
    Edit(String),
    Remove(String),
}

/// Show the host list (`rows`: one `name<TAB>address<TAB>status` per line), and what went
/// wrong before, if anything did. Blocks until the user acts; the window stays. Main thread.
pub fn pick_host(message: &str, rows: &str) -> Choice {
    let (message, rows) = (c_string(message), c_string(rows));
    let mut selected = [0u8; 512];
    // SAFETY: strings are NUL-terminated and `selected` is passed with its size.
    let action = unsafe {
        sr_pick_host(
            message.as_ptr(),
            rows.as_ptr(),
            selected.as_mut_ptr().cast(),
            selected.len(),
        )
    };
    let selected = text(&selected);
    match action {
        1 => Choice::Connect(selected),
        2 => Choice::Add,
        3 => Choice::Edit(selected),
        4 => Choice::Remove(selected),
        _ => Choice::Quit,
    }
}

/// Refresh the open host list. Any thread.
pub fn update_hosts(rows: &str) {
    let rows = c_string(rows);
    // SAFETY: NUL-terminated; the shim copies it before returning.
    unsafe { sr_picker_update(rows.as_ptr()) };
}

/// How it went with something the user has to wait for.
pub enum Waited<T> {
    Done(T),
    /// The user did not want to wait any longer...
    GaveUp,
    /// ...or closed the window.
    Quit,
}

/// Where the result goes, as long as anybody waits for it.
enum Place<T> {
    Waiting(Option<T>),
    Closed,
}

/// The window that somebody waits at, for what is done meanwhile.
pub struct Wait<T> {
    number: u64,
    place: Arc<Mutex<Place<T>>>,
}

impl<T> Wait<T> {
    /// Whether the user has not given up yet.
    pub fn wanted(&self) -> bool {
        matches!(*lock(&self.place), Place::Waiting(_))
    }

    /// Tell why it takes so long.
    pub fn say(&self, message: &str) {
        let message = c_string(message);
        // SAFETY: NUL-terminated; the shim copies it before returning.
        unsafe { sr_picker_say(self.number, message.as_ptr()) };
    }
}

/// Do something that takes a while for the chosen host, with the list still open. Whoever
/// gives up does not wait for its end: what comes out of it is `unwanted` then. Main thread.
pub fn wait_for<T: Send + 'static>(
    job: impl FnOnce(&Wait<T>) -> T + Send + 'static,
    unwanted: fn(T),
) -> Waited<T> {
    static NUMBER: AtomicU64 = AtomicU64::new(1);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let place = Arc::new(Mutex::new(Place::Waiting(None)));
    let wait = Wait {
        number,
        place: Arc::clone(&place),
    };
    std::thread::spawn(move || {
        let result = job(&wait);
        if let Place::Waiting(empty) = &mut *lock(&wait.place) {
            *empty = Some(result);
            // SAFETY: only a number, of which the shim knows whether it still counts.
            unsafe { sr_picker_ready(number) };
            return;
        }
        unwanted(result);
    });
    // SAFETY: on the main thread, as above.
    let answer = unsafe { sr_picker_wait(number) };
    let result = std::mem::replace(&mut *lock(&place), Place::Closed);
    match (answer, result) {
        (1, Place::Waiting(Some(result))) => return Waited::Done(result),
        // Ready just when the user gave up.
        (_, Place::Waiting(Some(result))) => unwanted(result),
        _ => {}
    }
    if answer < 0 {
        Waited::Quit
    } else {
        Waited::GaveUp
    }
}

/// Nobody has to choose a host any more. Main thread.
pub fn close_hosts() {
    // SAFETY: no arguments.
    unsafe { sr_picker_close() };
}

/// Edit one host's name, address and key; `None` on cancel. Main thread.
pub fn host_form(
    message: &str,
    name: &str,
    address: &str,
    key: &str,
) -> Option<(String, String, String)> {
    let message = c_string(message);
    let (mut name, mut address, mut key) = (buffer(name), buffer(address), buffer(key));
    // SAFETY: all buffers are NUL-terminated and passed with their sizes.
    let ok = unsafe {
        sr_host_form(
            message.as_ptr(),
            name.as_mut_ptr().cast(),
            name.len(),
            address.as_mut_ptr().cast(),
            address.len(),
            key.as_mut_ptr().cast(),
            key.len(),
        )
    };
    (ok != 0).then(|| (text(&name), text(&address), text(&key)))
}

/// Ask before doing something: `yes` is what the button for it says. It is a `grave` one
/// if that cannot be undone. Main thread.
pub fn confirm(question: &str, yes: &str, grave: bool) -> bool {
    let (question, yes) = (c_string(question), c_string(yes));
    // SAFETY: both NUL-terminated.
    unsafe { sr_confirm(question.as_ptr(), yes.as_ptr(), grave.into()) != 0 }
}

/// Close the window. Any thread.
pub fn quit() {
    // SAFETY: no arguments.
    unsafe { sr_win_quit() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::Level;

    fn translate(t: &mut Translator, kind: c_int, code: c_int, down: bool) -> Vec<InputEvent> {
        let mut out = Vec::new();
        t.translate(kind, code, down, 0.0, 0.0, &mut out);
        out
    }

    #[test]
    fn the_command_line_counts_until_something_is_chosen() {
        // The menu leaves the rate to the screen.
        let menu = |fps| Quality {
            fps,
            ..Quality::default()
        };
        let desk = |asked| Desk {
            quality: Mutex::new(asked),
            chosen: Mutex::new(menu(120)),
            ..Desk::default()
        };
        let usual = desk(menu(120));
        usual.change(menu(144), false);
        assert_eq!(*lock(&usual.quality), menu(144));

        let little = Quality {
            level: Some(Level::Ultra),
            ..Quality::default()
        };
        let asked = desk(little);
        asked.change(menu(144), false);
        assert_eq!(*lock(&asked.quality), little);
        asked.change(menu(144), true);
        assert_eq!(*lock(&asked.quality), menu(144));
    }

    /// A game with 60 pictures a second on a display with 144 Hz, for `seconds`. `made`
    /// says when the next one is made.
    #[cfg(target_os = "macos")]
    fn play(screen: &Screen, seconds: f64, made: &mut f64, picture: &dyn Fn(u64) -> DecodedFrame) {
        // SAFETY: no arguments.
        let now = || unsafe { CACurrentMediaTime() };
        let lasts = 1.0 / 144.0;
        let (mut at, end) = (now() + lasts, now() + seconds);
        while at < end {
            // The display asks shortly before it takes a picture.
            while *made < at - 0.003 {
                wait_until(*made);
                screen.push(picture((*made * 1e6) as u64));
                *made += 1.0 / 60.0;
            }
            wait_until(at - 0.003);
            screen.refresh(at, lasts);
            at = (at + lasts).max(now());
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn pictures_in_between_come_and_go() {
        use crate::between::tests::{blank, picture};
        use sr_core::PixelFormat;

        let screen = Arc::new(Screen::default());
        screen.set_smooth(true);
        for _ in 0..200 {
            if screen.between().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        let Some(between) = screen.between() else {
            eprintln!("skipped: there is no graphics card here");
            return;
        };
        let frame = |surface, width, height, made| {
            let size = sr_core::Resolution::new(width, height);
            // SAFETY: a surface that is never freed.
            let surface = unsafe {
                NativeSurface::from_iosurface(surface, width, height, PixelFormat::Nv12).unwrap()
            };
            DecodedFrame::new(0, made, size, PixelFormat::Nv12, surface)
        };
        let some: Vec<usize> = (0..8u8)
            .map(|i| picture(false, (8.0 * f32::from(i), 0.0), false) as usize)
            .collect();
        let game = |made: u64| {
            frame(
                some[(made / 16_667) as usize % 8] as *mut c_void,
                640,
                384,
                made,
            )
        };
        let empty = blank(false, 960, 544) as usize;
        let larger = |made: u64| frame(empty as *mut c_void, 960, 544, made);

        // SAFETY: no arguments.
        let mut made = unsafe { CACurrentMediaTime() };
        play(&screen, 1.2, &mut made, &game);
        let begun = between.take_counts().0;
        println!("begun: {begun:?}");
        assert!(begun.drawn > begun.given, "{begun:?}");

        // Switched off, there is what the stream has.
        screen.set_smooth(false);
        play(&screen, 0.4, &mut made, &game);
        between.take_counts();
        lock(&screen.timing).clear();
        play(&screen, 0.4, &mut made, &game);
        assert_eq!(between.take_counts().0.drawn, 0);
        let shown = lock(&screen.timing).len();
        assert!((16..=32).contains(&shown), "{shown} of 24");

        // And on again, with pictures of another size from some time on.
        screen.set_smooth(true);
        play(&screen, 0.4, &mut made, &game);
        play(&screen, 0.4, &mut made, &larger);
        let resized = between.take_counts().0;
        println!("another size: {resized:?}");
        assert!(resized.drawn > resized.given, "{resized:?}");

        // Another session.
        *lock(&screen.pacer) = Pacer::default();
        between.forget();
        play(&screen, 1.2, &mut made, &game);
        let again = between.take_counts().0;
        println!("another session: {again:?}");
        assert!(again.drawn > again.given, "{again:?}");

        // The game stands still: its last picture stays, as it is.
        let mut never = f64::INFINITY;
        play(&screen, 0.3, &mut never, &game);
        let last = ((made - 1.0 / 60.0) * 1e6) as u64;
        assert_eq!(
            lock(&screen.shown).as_ref().map(|picture| picture.pts_us),
            Some(last)
        );
        between.take_counts();
        lock(&screen.timing).clear();
        play(&screen, 0.1, &mut never, &game);
        assert_eq!(
            (between.take_counts().0.drawn, lock(&screen.timing).len()),
            (0, 0)
        );
    }

    #[test]
    fn positions_and_keys_are_converted() {
        let mut t = Translator::default();
        let mut out = Vec::new();
        t.translate(MOVE, 0, false, 1.0, 0.5, &mut out);
        assert_eq!(out, [InputEvent::mouse_abs(65535, 32768)]);
        // macOS virtual key 0 is "A", HID usage 4.
        assert_eq!(translate(&mut t, KEY, 0, true), [InputEvent::key(4, true)]);
        assert!(translate(&mut t, KEY, 0x3F, true).is_empty(), "unmapped");
    }

    #[test]
    fn losing_focus_releases_everything_held() {
        let mut t = Translator::default();
        translate(&mut t, KEY, 0x37, true);
        assert_eq!(translate(&mut t, BUTTON, 0, true).len(), 2);
        assert_eq!(
            translate(&mut t, RELEASE, 0, false),
            [
                InputEvent::key(0xE3, false),
                InputEvent::MouseButton {
                    btn: MouseButton::Left,
                    down: false
                }
            ]
        );
        assert!(translate(&mut t, RELEASE, 0, false).is_empty());
    }

    #[test]
    fn a_shortcut_of_this_mac_does_not_open_the_start_menu() {
        const CMD: c_int = 0x37;
        const SHIFT: c_int = 0x38;
        let cmd = |down| InputEvent::key(0xE3, down);
        let shift = |down| InputEvent::key(0xE1, down);
        let mut t = Translator::default();
        let mut out = Vec::new();
        // Cmd+Tab: the Tab never comes here, and Cmd goes up here or elsewhere.
        assert!(translate(&mut t, KEY, CMD, true).is_empty());
        t.translate(KEY, CMD, false, 1.0, 0.0, &mut out);
        assert!(translate(&mut t, KEY, CMD, true).is_empty());
        t.translate(RELEASE, 0, false, 0.0, 0.0, &mut out);
        assert!(translate(&mut t, KEY, CMD, false).is_empty());
        assert_eq!(out, []);
        // A picture of the screen.
        t.translate(KEY, CMD, true, 0.0, 0.0, &mut out);
        t.translate(KEY, SHIFT, true, 0.0, 0.0, &mut out);
        t.translate(KEY, SHIFT, false, 0.0, 0.0, &mut out);
        t.translate(KEY, CMD, false, 1.0, 0.0, &mut out);
        assert_eq!(out, [shift(true), shift(false)]);
        // The start menu itself.
        assert!(translate(&mut t, KEY, CMD, true).is_empty());
        assert_eq!(translate(&mut t, KEY, CMD, false), [cmd(true), cmd(false)]);
        // A shortcut of the host.
        assert!(translate(&mut t, KEY, CMD, true).is_empty());
        assert_eq!(
            translate(&mut t, KEY, 0, true),
            [cmd(true), InputEvent::key(4, true)]
        );
        assert_eq!(
            translate(&mut t, KEY, 0, false),
            [InputEvent::key(4, false)]
        );
        assert_eq!(translate(&mut t, KEY, CMD, false), [cmd(false)]);
        assert!(translate(&mut t, RELEASE, 0, false).is_empty());
    }
}
