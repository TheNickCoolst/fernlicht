//! The native methods of `de.fernlicht.client.Native`.
//!
//! Host lines are `name<TAB>address<TAB>status`; a host is named by the
//! first two parts, like in the Mac client.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use jni::objects::{JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use jni::JNIEnv;
use sr_core::{Codec, Error, GamepadState, InputEvent, MouseButton, Resolution, Result};
use sr_joycon::Side;
use sr_transport::Waker;
use sr_viewer::connect::{connect, explain, refresh};
use sr_viewer::health::summary;
use sr_viewer::hosts::{self, Host, Row};
use sr_viewer::sps::stream_info;
use sr_viewer::trial::Trial;
use sr_viewer::{keys, Controls, Cost, Media, Quality, Remote, Session, Sound};

use crate::decoder::{Decoder, Refresh, Rhythm, Window};
use crate::logcat;

/// The session that is on screen.
struct Live {
    controls: Arc<Controls>,
    stop: Arc<AtomicBool>,
    waker: Waker,
    remote: Remote,
    /// Average time in the video decoder.
    decoding_us: Arc<AtomicU64>,
}

#[derive(Default)]
struct App {
    dir: PathBuf,
    rows: Mutex<Vec<Row>>,
    /// The one connected to last.
    host: Mutex<Host>,
    /// Connected, but not running yet.
    ready: Mutex<Option<Session>>,
    live: Mutex<Option<Live>>,
    quality: Mutex<Quality>,
    cost: Mutex<Cost>,
    /// The best format to ask for.
    codec: Mutex<Codec>,
    /// The number of the one that turned out not to work here, else 0.
    refused: AtomicU8,
    rhythm: Arc<Rhythm>,
    /// The last connection failed in a way that may be over in a moment.
    lost: AtomicBool,
    /// It did because another device is connected.
    busy: AtomicBool,
    /// Keys and buttons that are down, to let go of them all at once.
    held: Mutex<Vec<InputEvent>>,
}

static APP: OnceLock<App> = OnceLock::new();

fn app() -> &'static App {
    APP.get_or_init(App::default)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn text(env: &mut JNIEnv<'_>, s: &JString<'_>) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn java(env: &JNIEnv<'_>, s: &str) -> jstring {
    env.new_string(s)
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

fn bytes(env: &JNIEnv<'_>, data: &JByteArray<'_>) -> Vec<u8> {
    env.convert_byte_array(data).unwrap_or_default()
}

fn controls() -> Option<Arc<Controls>> {
    lock(&app().live).as_ref().map(|l| Arc::clone(&l.controls))
}

fn send(event: InputEvent) {
    if let Some(controls) = controls() {
        controls.send([event]);
    }
}

/// Send a key or button and remember it while it is down.
fn send_held(event: InputEvent, up: InputEvent, down: bool) {
    let mut held = lock(&app().held);
    held.retain(|e| *e != up);
    if down {
        held.push(up);
    }
    send(event);
}

fn side(value: jint) -> Side {
    if value == 0 {
        Side::Left
    } else {
        Side::Right
    }
}

// ---------- hosts ----------

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_init(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    dir: JString<'_>,
) {
    logcat::install();
    let dir = PathBuf::from(text(&mut env, &dir));
    let _ = APP.set(App {
        dir,
        ..App::default()
    });
}

/// The host list; with `scan` after searching the network, which takes a
/// second.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_hosts(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    scan: jboolean,
) -> jstring {
    let saved = hosts::load(&app().dir);
    let rows = if scan != 0 {
        refresh(&saved)
    } else {
        hosts::rows(&saved, &[], &[], |_| None)
    };
    let table = hosts::table(&rows, scan != 0);
    *lock(&app().rows) = rows;
    java(&env, &table)
}

fn row(selection: &str) -> Option<Row> {
    hosts::selected(&lock(&app().rows), selection).cloned()
}

/// The stored key of a host, empty if it has none.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_hostKey(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    selection: JString<'_>,
) -> jstring {
    let selection = text(&mut env, &selection);
    java(&env, &row(&selection).map_or(String::new(), |r| r.host.key))
}

/// Change the selected host or, if it is not saved yet, add one.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_saveHost(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    selection: JString<'_>,
    name: JString<'_>,
    address: JString<'_>,
    key: JString<'_>,
) {
    let selection = text(&mut env, &selection);
    let host = Host {
        name: text(&mut env, &name),
        address: text(&mut env, &address),
        key: text(&mut env, &key),
    };
    let mut saved = hosts::load(&app().dir);
    let index = row(&selection).and_then(|r| r.saved);
    match index.and_then(|i| saved.get_mut(i)) {
        Some(old) => *old = host,
        // The list may be older than the entry, for example when a session
        // with a new host goes on after a break.
        None => match saved.iter_mut().find(|h| h.address == host.address) {
            Some(old) => *old = host,
            None => saved.push(host),
        },
    }
    store(&saved);
}

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_removeHost(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    selection: JString<'_>,
) {
    let selection = text(&mut env, &selection);
    let mut saved = hosts::load(&app().dir);
    if let Some(i) = row(&selection)
        .and_then(|r| r.saved)
        .filter(|&i| i < saved.len())
    {
        saved.remove(i);
        store(&saved);
    }
}

fn store(saved: &[Host]) {
    if let Err(e) = hosts::save(&app().dir, saved) {
        log::error!("host list not saved: {e}");
    }
}

// ---------- session ----------

/// Connect; blocks for up to eight seconds. With `take`, also if another device is
/// connected. Returns what went wrong, or an empty string.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_connect(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    name: JString<'_>,
    address: JString<'_>,
    key: JString<'_>,
    take: jboolean,
) -> jstring {
    let host = Host {
        name: text(&mut env, &name),
        address: text(&mut env, &address),
        key: text(&mut env, &key),
    };
    // Not in the line below, or it would stay locked for as long.
    let codec = *lock(&app().codec);
    let result = connect(&host, codec, take != 0);
    // A wrong key stays wrong.
    let lost = result.as_ref().is_err_and(|e| !e.is_permission_denied());
    app().lost.store(lost, Ordering::Release);
    let busy = result.as_ref().is_err_and(Error::is_busy);
    app().busy.store(busy, Ordering::Release);
    let message = match result {
        Ok(session) => {
            let remote = session.remote();
            remote.set_cost(*lock(&app().cost));
            remote.set_quality(*lock(&app().quality));
            *lock(&app().ready) = Some(session);
            String::new()
        }
        Err(e) => explain(&e, &host),
    };
    *lock(&app().host) = host;
    java(&env, &message)
}

/// Whether [`connect`] just failed because another device is connected.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_busy(_: JNIEnv<'_>, _: JClass<'_>) -> jboolean {
    app().busy.load(Ordering::Acquire).into()
}

/// Whether what [`connect`] or [`run`] just reported is worth another try.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_lost(_: JNIEnv<'_>, _: JClass<'_>) -> jboolean {
    app().lost.load(Ordering::Acquire).into()
}

/// The picture the user wants, 0 where the host may choose. A level of how much data
/// to take is an `mbit` below that. Applies to the running session and to later ones.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_quality(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    height: jint,
    fps: jint,
    mbit: jint,
) {
    let height = height.clamp(0, 4320) as u16;
    let quality = Quality {
        // Only the height counts; the picture keeps its shape.
        width: if height > 0 { 7680 } else { 0 },
        height,
        fps: fps.clamp(0, 240) as u8,
        ..Quality::default()
    }
    .taking(mbit);
    *lock(&app().quality) = quality;
    if let Some(live) = lock(&app().live).as_ref() {
        live.remote.set_quality(quality);
    }
}

/// What the data costs that this device takes: 0 nothing, 1 there is only so much of
/// it, 2 the user wants to save it. Applies to the running session and to later ones.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_cost(_: JNIEnv<'_>, _: JClass<'_>, cost: jint) {
    let cost = Cost::from_number(cost);
    *lock(&app().cost) = cost;
    if let Some(live) = lock(&app().live).as_ref() {
        live.remote.set_cost(cost);
    }
}

/// The best video format this device decodes: 0 H.264, 1 HEVC, 2 AV1. Applies to the
/// running session and to later ones.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_format(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    best: jint,
) {
    let codec = u8::try_from(best)
        .ok()
        .and_then(Codec::from_number)
        .unwrap_or_default();
    *lock(&app().codec) = codec;
    app().refused.store(0, Ordering::Release);
    if let Some(live) = lock(&app().live).as_ref() {
        live.remote.set_codec(codec);
    }
}

/// The format that has not worked since [`format`], so that the one before took its
/// place. 0 if there was none.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_refused(_: JNIEnv<'_>, _: JClass<'_>) -> jint {
    app().refused.load(Ordering::Acquire).into()
}

/// Whether pictures are shown in the rhythm they were made in, or each one at once.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_even(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    on: jboolean,
) {
    app().rhythm.set_even(on != 0);
}

/// One of the screen's refreshes, by `System.nanoTime()`: until when it takes a picture,
/// when that can be seen, and how long it lasts. Now and then is enough.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_refresh(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    taken: jlong,
    seen: jlong,
    lasts: jlong,
) {
    app().rhythm.refreshes(Refresh { taken, seen, lasts });
}

/// How the running session is doing: milliseconds of silence, a tab and what
/// to show to the user. Empty without a session.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_health(
    env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    let state = lock(&app().live)
        .as_ref()
        .map(|l| (l.remote.health(), l.decoding_us.load(Ordering::Relaxed)));
    let line = state.map_or(String::new(), |(health, decoding_us)| {
        format!(
            "{}\t{}",
            health.silent.as_millis(),
            summary(&health, decoding_us)
        )
    });
    java(&env, &line)
}

/// Drop a connection that never got to run.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_abandon(_: JNIEnv<'_>, _: JClass<'_>) {
    let session = lock(&app().ready).take();
    if let Some(session) = session {
        session.close();
    }
}

/// Run the connected session on `surface` until it ends. `listener` gets
/// `onVideoSize(int, int)` on this thread. Returns why it ended, or an empty
/// string after [`stop`].
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_run(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    surface: JObject<'_>,
    listener: JObject<'_>,
) -> jstring {
    let Some(session) = lock(&app().ready).take() else {
        return java(&env, "Keine Verbindung.");
    };
    // SAFETY: both pointers come from the JVM for this very call.
    let window =
        unsafe { Window::from_surface(env.get_native_interface().cast(), surface.as_raw().cast()) };
    let Some(window) = window else {
        return java(&env, "Keine Anzeige.");
    };
    let (tx, rx) = mpsc::channel();
    let decoding_us = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let waker = session.waker();
    lock(&app().held).clear();
    *lock(&app().live) = Some(Live {
        controls: Arc::new(Controls::new(tx, waker.clone())),
        stop: Arc::clone(&stop),
        waker,
        remote: session.remote(),
        decoding_us: Arc::clone(&decoding_us),
    });
    let mut media = AndroidMedia {
        env: &mut env,
        listener: &listener,
        decoder: None,
        window,
        codec: Codec::H264,
        trial: Trial::default(),
        sound: Sound::new(false),
        decoding_us,
    };
    let result = session.run(None, &stop, Some(&rx), &mut media);
    let shown = media.decoder.as_ref().map_or(0, Decoder::shown);
    drop(media);
    *lock(&app().live) = None;
    let message = match result {
        Ok(s) => {
            log::info!(
                "session: {} frames, {shown} shown, {} skipped, {} lost, {} errors, \
                 {} sound packets, rtt {} us",
                s.frames,
                s.skipped,
                s.lost,
                s.decode_errors,
                s.audio_packets,
                s.rtt_us
            );
            if s.taken_over {
                let name = &lock(&app().host).name;
                format!("{name} ist jetzt mit einem anderen Gerät verbunden.")
            } else if s.ended_by_host {
                "Der PC hat die Sitzung beendet. Der Grund steht im Host-Fenster.".to_string()
            } else {
                String::new()
            }
        }
        Err(e) => {
            app().lost.store(true, Ordering::Release);
            explain(&e, &lock(&app().host))
        }
    };
    java(&env, &message)
}

/// End the running session; `run` returns shortly after.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_stop(_: JNIEnv<'_>, _: JClass<'_>) {
    if let Some(live) = lock(&app().live).as_ref() {
        live.stop.store(true, Ordering::Release);
        live.waker.wake();
    }
}

struct AndroidMedia<'a, 'env, 'obj> {
    env: &'a mut JNIEnv<'env>,
    listener: &'a JObject<'obj>,
    // Before the window: the decoder draws on it until it is gone.
    decoder: Option<Decoder>,
    window: Window,
    codec: Codec,
    trial: Trial,
    sound: Sound,
    decoding_us: Arc<AtomicU64>,
}

impl AndroidMedia<'_, '_, '_> {
    /// `e` broke the decoder after `shown` pictures. The next keyframe gets a fresh one,
    /// unless this format is hopeless.
    fn broke(&mut self, e: Error, shown: u64) -> Error {
        self.decoder = None;
        if self.trial.broke(shown) {
            self.hopeless(e)
        } else {
            e
        }
    }

    fn hopeless(&mut self, why: impl std::fmt::Display) -> Error {
        self.decoder = None;
        if let Some(simpler) = self.codec.simpler() {
            // For the next connection as well.
            *lock(&app().codec) = simpler;
            app().refused.store(self.codec as u8, Ordering::Release);
        }
        Error::unsupported(why)
    }
}

impl Media for AndroidMedia<'_, '_, '_> {
    fn start(&mut self, codec: Codec) -> Result<()> {
        self.codec = codec;
        self.trial = Trial::default();
        Ok(())
    }

    fn video(&mut self, data: &[u8], pts_us: u64, keyframe: bool) -> Result<Option<Resolution>> {
        if keyframe {
            if let Some(info) = stream_info(self.codec, data) {
                if !self.decoder.as_ref().is_some_and(|d| d.fits(&info)) {
                    // One at a time: the surface has room for one.
                    self.decoder = None;
                    let size = info.size;
                    log::info!("video {}x{}", size.width, size.height);
                    let delay = Arc::clone(&self.decoding_us);
                    let rhythm = Arc::clone(&app().rhythm);
                    match Decoder::new(self.codec, info, &self.window, rhythm, delay) {
                        Ok(decoder) => self.decoder = Some(decoder),
                        Err(e) => return Err(self.broke(e, 0)),
                    }
                    self.trial.begins();
                    let args = [
                        JValue::Int(size.width as jint),
                        JValue::Int(size.height as jint),
                    ];
                    let told = self
                        .env
                        .call_method(self.listener, "onVideoSize", "(II)V", &args);
                    if told.is_err() {
                        let _ = self.env.exception_clear();
                    }
                }
            }
        }
        let decoder = self
            .decoder
            .as_ref()
            .ok_or_else(|| Error::invalid_state("no stream headers yet"))?;
        let (size, shown) = (decoder.size(), decoder.shown());
        // There is nothing simpler than H.264.
        let trouble = decoder.trouble().filter(|_| self.codec.simpler().is_some());
        let result = decoder.decode(data, pts_us);
        if let Some(e) = result.as_ref().err().filter(|_| decoder.failed()) {
            let e = Error::platform(e);
            return Err(self.broke(e, shown));
        }
        let now = Instant::now();
        if self.trial.given(result.is_ok(), shown, now) {
            return Err(self.hopeless("the decoder shows nothing"));
        }
        if self.trial.stuck(now) {
            return Err(self.broke(Error::platform("the video decoder is stuck"), shown));
        }
        match trouble {
            Some(trouble) => Err(self.hopeless(trouble)),
            None => result.map(|()| Some(size)),
        }
    }

    fn sound(&mut self) -> Option<&mut Sound> {
        Some(&mut self.sound)
    }
}

// ---------- mouse and keyboard ----------

/// Pointer position as a fraction of the picture.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_moveTo(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    x: f32,
    y: f32,
) {
    // `as` saturates, so positions beside the picture end at its edge.
    let norm = |v: f32| (v * f32::from(u16::MAX)).round() as u16;
    send(InputEvent::MouseMoveAbs {
        x: norm(x),
        y: norm(y),
    });
}

fn short(v: jint) -> i16 {
    v.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_moveBy(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    dx: jint,
    dy: jint,
) {
    send(InputEvent::MouseMoveRel {
        dx: short(dx),
        dy: short(dy),
    });
}

/// `button`: 0 left, 1 right, 2 middle, 3 back, 4 forward.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_button(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    button: jint,
    down: jboolean,
) {
    let btn = MouseButton::from_u8(button.clamp(0, 4) as u8);
    let event = |down| InputEvent::MouseButton { btn, down };
    send_held(event(down != 0), event(false), down != 0);
}

/// 120 units are one notch of a wheel; positive is up and right.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_scroll(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    dx: jint,
    dy: jint,
) {
    send(InputEvent::Scroll {
        dx: short(dx),
        dy: short(dy),
    });
}

/// USB HID usage of an Android scan code, 0 if there is none.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_hidOf(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    scan_code: jint,
) -> jint {
    let hid = u16::try_from(scan_code).ok().and_then(keys::hid_from_linux);
    hid.map_or(0, jint::from)
}

/// `hid`: USB HID keyboard usage.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_key(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    hid: jint,
    down: jboolean,
) {
    if let Ok(hid) = u16::try_from(hid) {
        let down = down != 0;
        send_held(
            InputEvent::key(hid, down),
            InputEvent::key(hid, false),
            down,
        );
    }
}

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_text(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    value: JString<'_>,
) {
    let value = text(&mut env, &value);
    if !value.is_empty() {
        send(InputEvent::Text(value));
    }
}

/// Let go of every key and button, for example when the app loses the focus.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_releaseAll(_: JNIEnv<'_>, _: JClass<'_>) {
    let held = std::mem::take(&mut *lock(&app().held));
    if let Some(controls) = controls() {
        controls.send(held);
        controls.release_joycons();
    }
}

// ---------- controllers ----------

/// State of an ordinary controller. `buttons` are the bits of
/// `GamepadButton`; sticks count down and right as positive, triggers from 0.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
extern "system" fn Java_de_fernlicht_client_Native_pad(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    device: jint,
    buttons: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
    lt: jint,
    rt: jint,
) {
    if let Some(controls) = controls() {
        let state = GamepadState {
            buttons: buttons as u32,
            axes: [lx, ly, rx, ry, lt, rt].map(short),
        };
        controls.pad(device.into(), state);
    }
}

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_padGone(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    device: jint,
) {
    if let Some(controls) = controls() {
        controls.pad_gone(device.into());
    }
}

/// Which Joy-Con 2 advertises this name and manufacturer data: 0 left,
/// 1 right, -1 none.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_joyconSide(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    name: JString<'_>,
    data: JByteArray<'_>,
) -> jint {
    let name = text(&mut env, &name);
    let data = bytes(&env, &data);
    match sr_joycon::side_of(&name, &data) {
        Some(side) if sr_joycon::is_joycon(&data) => side as jint,
        _ => -1,
    }
}

/// UUIDs of the input and the command characteristic.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_joyconUuid(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    command: jboolean,
) -> jstring {
    java(
        &env,
        if command != 0 {
            sr_joycon::COMMAND_UUID
        } else {
            sr_joycon::INPUT_UUID
        },
    )
}

/// The `index`th command after connecting: two bytes with the pause before it
/// in milliseconds (little endian), then the bytes to write. Null at the end.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_joyconCommand(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    index: jint,
) -> jbyteArray {
    let command = usize::try_from(index)
        .ok()
        .and_then(|i| sr_joycon::setup_commands().into_iter().nth(i));
    let Some((pause, command)) = command else {
        return std::ptr::null_mut();
    };
    let packet = [&(pause as u16).to_le_bytes()[..], &command].concat();
    env.byte_array_from_slice(&packet)
        .map_or(std::ptr::null_mut(), |a| a.into_raw())
}

/// One report. Returns whether the Joy-Cons act as a mouse.
#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_joycon(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    side_value: jint,
    report: JByteArray<'_>,
) -> jboolean {
    controls()
        .is_some_and(|c| c.joycon(side(side_value), &bytes(&env, &report)))
        .into()
}

#[no_mangle]
extern "system" fn Java_de_fernlicht_client_Native_joyconGone(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    side_value: jint,
) {
    if let Some(controls) = controls() {
        controls.joycon_gone(side(side_value));
    }
}
