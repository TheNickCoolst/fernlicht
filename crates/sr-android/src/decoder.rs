//! Hardware video decoding straight onto a surface (MediaCodec).

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Instant;

use sr_core::{Codec, Error, Resolution, Result};
use sr_viewer::pacer::Pacer;
use sr_viewer::sps::StreamInfo;
use sr_viewer::trial::Inside;

const OK: i32 = 0;
const FORMAT_CHANGED: isize = -2;
const BUFFERS_CHANGED: isize = -3;
const TRY_AGAIN: isize = -1;
/// Room for the largest keyframe the transport delivers.
const MAX_FRAME: i32 = 4 * 1024 * 1024;
/// How long a frame may wait for the decoder.
const INPUT_TIMEOUT_US: i64 = 20_000;
/// It takes the screen's side less than this to notice a picture.
const HAND_OVER_US: u64 = 1_500;
/// What is known about the screen's refreshes is good for that long.
const FRESH_NS: i64 = 1_000_000_000;
/// So many times the decoder may have no room for a frame.
const OFTEN: u32 = 3;

#[repr(C)]
struct BufferInfo {
    offset: i32,
    size: i32,
    pts_us: i64,
    flags: u32,
}

#[link(name = "mediandk")]
extern "C" {
    fn AMediaFormat_new() -> *mut c_void;
    fn AMediaFormat_delete(format: *mut c_void) -> i32;
    fn AMediaFormat_setInt32(format: *mut c_void, name: *const c_char, value: i32);
    fn AMediaFormat_setString(format: *mut c_void, name: *const c_char, value: *const c_char);
    fn AMediaFormat_setBuffer(
        format: *mut c_void,
        name: *const c_char,
        data: *const c_void,
        size: usize,
    );
    fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut c_void;
    fn AMediaCodec_delete(codec: *mut c_void) -> i32;
    fn AMediaCodec_configure(
        codec: *mut c_void,
        format: *const c_void,
        window: *mut c_void,
        crypto: *mut c_void,
        flags: u32,
    ) -> i32;
    fn AMediaCodec_start(codec: *mut c_void) -> i32;
    fn AMediaCodec_stop(codec: *mut c_void) -> i32;
    fn AMediaCodec_dequeueInputBuffer(codec: *mut c_void, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(codec: *mut c_void, index: usize, size: *mut usize) -> *mut u8;
    fn AMediaCodec_queueInputBuffer(
        codec: *mut c_void,
        index: usize,
        offset: i64,
        size: usize,
        pts_us: u64,
        flags: u32,
    ) -> i32;
    fn AMediaCodec_dequeueOutputBuffer(
        codec: *mut c_void,
        info: *mut BufferInfo,
        timeout_us: i64,
    ) -> isize;
    fn AMediaCodec_releaseOutputBuffer(codec: *mut c_void, index: usize, render: bool) -> i32;
    fn AMediaCodec_releaseOutputBufferAtTime(codec: *mut c_void, index: usize, at_ns: i64) -> i32;
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

/// The surface pictures are shown on.
pub struct Window(*mut c_void);

impl Window {
    /// # Safety
    /// `env` and `surface` must be the valid JNI environment of this thread
    /// and a `android.view.Surface`.
    pub unsafe fn from_surface(env: *mut c_void, surface: *mut c_void) -> Option<Window> {
        let window = ANativeWindow_fromSurface(env, surface);
        (!window.is_null()).then_some(Window(window))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: this holds the reference taken in `from_surface`.
        unsafe { ANativeWindow_release(self.0) };
    }
}

/// The time as Android's screen knows it, in nanoseconds.
fn now_ns() -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is there to be written to; this clock always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec * 1_000_000_000 + now.tv_nsec
}

/// One refresh of the screen, in nanoseconds of the same clock as [`now_ns`].
#[derive(Debug, Clone, Copy)]
pub struct Refresh {
    /// It shows the pictures that are there by then.
    pub taken: i64,
    /// When they can be seen.
    pub seen: i64,
    /// Until the next one.
    pub lasts: i64,
}

/// When pictures go on screen. The Java side knows its refreshes.
#[derive(Default)]
pub struct Rhythm {
    refresh: Mutex<Option<Refresh>>,
    /// Every picture at once, no matter how unevenly they come.
    at_once: AtomicBool,
    /// How often the decoder had no room.
    crowded: AtomicU32,
}

impl Rhythm {
    pub fn set_even(&self, even: bool) {
        self.at_once.store(!even, Ordering::Relaxed);
        self.crowded.store(0, Ordering::Relaxed);
    }

    /// The decoder has no room for another frame. Pictures that wait for the screen take
    /// some of it, and it may have less than others.
    fn crowded(&self) {
        if self.crowded.fetch_add(1, Ordering::Relaxed) + 1 == OFTEN {
            log::warn!("the decoder has no room for pictures that wait");
            self.at_once.store(true, Ordering::Relaxed);
        }
    }

    /// The screen has refreshed or is about to. Nonsense is worse than nothing.
    pub fn refreshes(&self, refresh: Refresh) {
        let known = (2_000_000..=100_000_000).contains(&refresh.lasts)
            && (0..=100_000_000).contains(&(refresh.seen - refresh.taken))
            && (refresh.taken - now_ns()).abs() < FRESH_NS;
        *self.refresh.lock().unwrap_or_else(|e| e.into_inner()) = known.then_some(refresh);
    }

    /// A refresh to go by, if pictures are to be shown evenly.
    fn known(&self) -> Option<Refresh> {
        if self.at_once.load(Ordering::Relaxed) {
            return None;
        }
        let refresh = *self.refresh.lock().unwrap_or_else(|e| e.into_inner());
        refresh.filter(|r| now_ns() - r.taken < FRESH_NS)
    }
}

/// The codec object, shared by the thread that feeds it and the one that
/// shows pictures. MediaCodec allows exactly that.
struct Handle(*mut c_void);

// SAFETY: AMediaCodec's buffer functions may be called from any thread.
unsafe impl Send for Handle {}
// SAFETY: see above.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the last user is gone; stopping a codec that never started
        // only returns an error.
        unsafe {
            AMediaCodec_stop(self.0);
            AMediaCodec_delete(self.0);
        }
    }
}

#[derive(Default)]
struct Status {
    stop: AtomicBool,
    failed: AtomicBool,
    shown: AtomicU64,
    inside: Mutex<Inside>,
    delay_us: Arc<AtomicU64>,
}

impl Status {
    fn inside(&self) -> MutexGuard<'_, Inside> {
        self.inside.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn came_out(&self, pts_us: u64) {
        let Some(took) = self.inside().came_out(pts_us, Instant::now()) else {
            return;
        };
        let took = took.as_micros() as u64;
        let average = match self.delay_us.load(Ordering::Relaxed) {
            0 => took,
            before => (before * 15 + took) / 16,
        };
        self.delay_us.store(average.max(1), Ordering::Relaxed);
    }
}

/// A running decoder.
pub struct Decoder {
    codec: Arc<Handle>,
    status: Arc<Status>,
    rhythm: Arc<Rhythm>,
    output: Option<JoinHandle<()>>,
    info: StreamInfo,
}

impl Decoder {
    /// Decoder for the stream described by `info`, showing on `window` in this
    /// `rhythm`. `delay_us` gets the average time a picture takes.
    pub fn new(
        codec: Codec,
        info: StreamInfo,
        window: &Window,
        rhythm: Arc<Rhythm>,
        delay_us: Arc<AtomicU64>,
    ) -> Result<Decoder> {
        // The hints cost nothing where they are unknown, but a few old
        // decoders refuse them.
        let handle = configure(codec, &info, window, true)
            .or_else(|_| configure(codec, &info, window, false))?;
        let handle = Arc::new(handle);
        let status = Arc::new(Status {
            delay_us,
            ..Status::default()
        });
        let output = {
            let (handle, status) = (Arc::clone(&handle), Arc::clone(&status));
            let rhythm = Arc::clone(&rhythm);
            std::thread::Builder::new()
                .name("fernlicht-video".into())
                .spawn(move || show_pictures(&handle, &status, &rhythm))
                .map_err(Error::Io)?
        };
        Ok(Decoder {
            codec: handle,
            status,
            rhythm,
            output: Some(output),
            info,
        })
    }

    /// Whether the decoder was made for exactly this stream.
    pub fn fits(&self, info: &StreamInfo) -> bool {
        self.info == *info
    }

    /// Visible size of the pictures.
    pub fn size(&self) -> Resolution {
        self.info.size
    }

    /// Pictures shown so far.
    pub fn shown(&self) -> u64 {
        self.status.shown.load(Ordering::Relaxed)
    }

    /// Hand one frame to the decoder.
    pub fn decode(&self, data: &[u8], pts_us: u64) -> Result<()> {
        if self.failed() {
            return Err(Error::platform("the video decoder failed"));
        }
        let codec = self.codec.0;
        // SAFETY: the codec runs until `self` is dropped; the buffer belongs
        // to us between dequeue and queue and is `room` bytes long.
        unsafe {
            let index = AMediaCodec_dequeueInputBuffer(codec, INPUT_TIMEOUT_US);
            let Ok(index) = usize::try_from(index) else {
                if index == TRY_AGAIN {
                    self.rhythm.crowded();
                    return Err(Error::platform("the video decoder is too slow"));
                }
                return Err(self.fail(index));
            };
            let mut room = 0;
            let buffer = AMediaCodec_getInputBuffer(codec, index, &mut room);
            let fits = !buffer.is_null() && data.len() <= room;
            let size = if fits { data.len() } else { 0 };
            if fits {
                std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, size);
            }
            if fits {
                self.status.inside().went_in(pts_us, Instant::now());
            }
            // Also returned empty, otherwise the buffer would be lost.
            let queued = AMediaCodec_queueInputBuffer(codec, index, 0, size, pts_us, 0);
            if !fits {
                return Err(Error::platform("the frame is too large for the decoder"));
            }
            if queued != OK {
                return Err(self.fail(queued as isize));
            }
        }
        Ok(())
    }

    /// What is wrong with this decoder, so that a simpler format is worth a try.
    pub fn trouble(&self) -> Option<&'static str> {
        self.status.inside().trouble()
    }

    /// Whether only a new decoder can go on. One that was merely too slow
    /// continues with the next keyframe.
    pub fn failed(&self) -> bool {
        self.status.failed.load(Ordering::Acquire)
    }

    fn fail(&self, code: isize) -> Error {
        self.status.failed.store(true, Ordering::Release);
        Error::platform(format!("video decoder error {code}"))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.status.stop.store(true, Ordering::Release);
        if let Some(thread) = self.output.take() {
            let _ = thread.join();
        }
    }
}

fn configure(codec: Codec, info: &StreamInfo, window: &Window, hints: bool) -> Result<Handle> {
    let mime: &CStr = match codec {
        Codec::H264 => c"video/avc",
        Codec::Hevc => c"video/hevc",
        Codec::Av1 => c"video/av01",
    };
    // SAFETY: plain C calls on objects created right here; all strings are
    // NUL-terminated, the format copies the header bytes.
    unsafe {
        let handle = AMediaCodec_createDecoderByType(mime.as_ptr());
        if handle.is_null() {
            return Err(Error::platform("this device has no decoder for the video"));
        }
        let handle = Handle(handle);
        let format = AMediaFormat_new();
        AMediaFormat_setString(format, c"mime".as_ptr(), mime.as_ptr());
        let set = |name: &CStr, value: i32| {
            AMediaFormat_setInt32(format, name.as_ptr(), value);
        };
        set(c"width", info.size.width as i32);
        set(c"height", info.size.height as i32);
        set(c"max-input-size", MAX_FRAME);
        if hints {
            // Realtime, and out with every picture as soon as it is done.
            set(c"priority", 0);
            set(c"low-latency", 1);
            // The makers' own switches: Qualcomm and MediaTek (Galaxy Tab S11).
            set(c"vendor.qti-ext-dec-low-latency.enable", 1);
            set(c"vdec-lowlatency", 1);
        }
        // For AV1 that is not asked for, the stream says it all.
        if codec != Codec::Av1 {
            AMediaFormat_setBuffer(
                format,
                c"csd-0".as_ptr(),
                info.headers.as_ptr().cast(),
                info.headers.len(),
            );
        }
        let configured = AMediaCodec_configure(handle.0, format, window.0, std::ptr::null_mut(), 0);
        AMediaFormat_delete(format);
        if configured != OK {
            return Err(Error::platform(format!("video decoder error {configured}")));
        }
        let started = AMediaCodec_start(handle.0);
        if started != OK {
            return Err(Error::platform(format!("video decoder error {started}")));
        }
        Ok(handle)
    }
}

/// Shows every picture when it belongs on screen. While that is unknown, or not
/// wanted, as soon as it is ready, or only the newest if the decoder catches up.
fn show_pictures(codec: &Handle, status: &Status, rhythm: &Rhythm) {
    let mut pacer = Pacer::for_plans();
    let next = |timeout_us: i64| loop {
        let mut info = BufferInfo {
            offset: 0,
            size: 0,
            pts_us: 0,
            flags: 0,
        };
        // SAFETY: `codec` is alive while this thread runs.
        let index = unsafe { AMediaCodec_dequeueOutputBuffer(codec.0, &mut info, timeout_us) };
        if index != FORMAT_CHANGED && index != BUFFERS_CHANGED {
            if index >= 0 {
                status.came_out(info.pts_us as u64);
            }
            return (index, info.pts_us as u64);
        }
    };
    // SAFETY: only called with indices from `next`, each once.
    let release = |index: usize, render| unsafe {
        AMediaCodec_releaseOutputBuffer(codec.0, index, render);
    };
    // SAFETY: the same.
    let release_at = |index: usize, at_ns| unsafe {
        AMediaCodec_releaseOutputBufferAtTime(codec.0, index, at_ns);
    };
    while !status.stop.load(Ordering::Acquire) {
        let (index, pts_us) = next(50_000);
        let Ok(mut newest) = usize::try_from(index) else {
            if index == TRY_AGAIN {
                continue;
            }
            log::error!("video decoder error {index}");
            status.failed.store(true, Ordering::Release);
            return;
        };
        status.shown.fetch_add(1, Ordering::Relaxed);
        if let Some(refresh) = rhythm.known() {
            let there = now_ns() as u64 / 1000 + HAND_OVER_US;
            pacer.refreshes(refresh.taken as f64 / 1e3, refresh.lasts as f64 / 1e3);
            pacer.push(newest, pts_us, there);
            while let Some((picture, taken)) = pacer.ahead(there) {
                // The screen shows it when this time is over. Halfway from the refresh
                // before, it does not matter if the times are a little off.
                let seen = (taken * 1e3) as i64 + refresh.seen - refresh.taken;
                release_at(picture, seen - refresh.lasts / 2);
            }
            continue;
        }
        while let Ok(newer) = usize::try_from(next(0).0) {
            release(newest, false);
            newest = newer;
        }
        release(newest, true);
    }
}
