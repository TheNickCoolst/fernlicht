//! The few Windows calls the host needs itself.

use std::os::windows::io::AsRawHandle;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sr_core::CursorShape;

use crate::ffmpeg::{Seen, Stillness};
use crate::pointer;

use windows_sys::core::{s, w};
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL,
    D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, DeleteObject, EnumDisplayDevicesW, EnumDisplaySettingsW, GetDC,
    GetDIBits, GetMonitorInfoW, GetObjectW, MonitorFromPoint, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CDS_FULLSCREEN, DEVMODEW, DIB_RGB_COLORS, DISPLAY_DEVICEW,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISP_CHANGE_SUCCESSFUL, ENUM_CURRENT_SETTINGS, HBITMAP,
    HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE,
    STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, SetPriorityClass, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetCursorInfo, GetIconInfo, PeekMessageW,
    SetLayeredWindowAttributes, ShowWindow, CURSORINFO, CURSOR_SHOWING, HCURSOR, ICONINFO,
    LWA_ALPHA, PM_REMOVE, SW_HIDE, SW_SHOWNOACTIVATE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Name and device id of the graphics card that drives the primary display,
/// which is the one Desktop Duplication captures from.
pub fn graphics_card() -> Option<(String, String)> {
    let text = |utf16: &[u16]| {
        let end = utf16.iter().position(|&c| c == 0).unwrap_or(utf16.len());
        String::from_utf16_lossy(&utf16[..end])
    };
    for index in 0..64 {
        // SAFETY: a plain C struct for which all zeroes is valid.
        let mut device: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: `device` is writable and carries its own size.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            return Some((text(&device.DeviceString), text(&device.DeviceID)));
        }
    }
    None
}

/// A mode of the display with this device name (`\\\\.\\DISPLAY1`).
fn display_mode(name: &str, number: u32) -> Option<DEVMODEW> {
    let name = wide(name);
    // SAFETY: a plain C struct for which all zeroes is valid.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: `name` ends with a zero, `mode` is writable and carries its size.
    let known = unsafe { EnumDisplaySettingsW(name.as_ptr(), number, &mut mode) };
    (known != 0).then_some(mode)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Refresh rate of the display with this device name.
pub fn refresh_rate(name: &str) -> Option<u32> {
    display_mode(name, ENUM_CURRENT_SETTINGS).map(|mode| mode.dmDisplayFrequency)
}

/// A display that shows more pictures a second than its owner chose.
struct Raised {
    name: String,
    /// What it showed before, and what it was told to show.
    from: u32,
    to: u32,
}

static RAISED: Mutex<Option<Raised>> = Mutex::new(None);

/// The modes of a display that differ from `now` in the refresh rate only.
fn modes_like(name: &str, now: &DEVMODEW) -> Vec<DEVMODEW> {
    let size = |mode: &DEVMODEW| (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmBitsPerPel);
    (0..4096)
        .map_while(|i| display_mode(name, i))
        .filter(|mode| size(mode) == size(now))
        .collect()
}

/// Switch a display to one of its modes. This is not stored, so at worst it
/// lasts until the next logon.
fn show_mode(name: &str, mode: &DEVMODEW) -> i32 {
    // SAFETY: the name ends with a zero and the mode is one of this display's.
    unsafe {
        ChangeDisplaySettingsExW(
            wide(name).as_ptr(),
            mode,
            std::ptr::null_mut(),
            CDS_FULLSCREEN,
            std::ptr::null(),
        )
    }
}

/// Let the display with this device name show `fps` pictures a second if it
/// can, until [`Streaming`] ends. More than it shows cannot be captured.
pub fn raise_refresh_rate(name: &str, fps: u32) {
    let Some(now) = display_mode(name, ENUM_CURRENT_SETTINGS) else {
        return;
    };
    let modes = modes_like(name, &now);
    let rates: Vec<u32> = modes.iter().map(|mode| mode.dmDisplayFrequency).collect();
    let Some(better) = crate::tuning::better_rate(now.dmDisplayFrequency, &rates, fps) else {
        return;
    };
    let (from, to) = (now.dmDisplayFrequency, rates[better]);
    let done = show_mode(name, &modes[better]);
    if done != DISP_CHANGE_SUCCESSFUL {
        return log::info!("the display stays at {from} Hz, {to} was refused ({done})");
    }
    log::info!("display: {from} -> {to} Hz while somebody is connected");
    let mut raised = RAISED.lock().unwrap_or_else(|e| e.into_inner());
    // Raised a second time: its owner chose what it showed before the first.
    let from = match raised.take() {
        Some(before) if before.name == name && before.to == from => before.from,
        _ => from,
    };
    *raised = Some(Raised {
        name: name.to_string(),
        from,
        to,
    });
}

/// Undo [`raise_refresh_rate`], unless somebody chose another rate since.
fn restore_refresh_rate() {
    let raised = RAISED.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(Raised { name, from, to }) = raised else {
        return;
    };
    let Some(now) = display_mode(&name, ENUM_CURRENT_SETTINGS) else {
        return;
    };
    if now.dmDisplayFrequency != to {
        return log::info!("display: stays at {} Hz", now.dmDisplayFrequency);
    }
    let before = modes_like(&name, &now)
        .into_iter()
        .find(|mode| mode.dmDisplayFrequency == from);
    match before.map(|mode| show_mode(&name, &mode)) {
        Some(DISP_CHANGE_SUCCESSFUL) => log::info!("display: back to {from} Hz"),
        refused => log::info!("display: stays at {to} Hz instead of {from} ({refused:?})"),
    }
}

/// Handle of a display.
pub fn monitor(display: u32) -> usize {
    let (x, y) = position(display);
    // SAFETY: takes its argument by value.
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTOPRIMARY) as usize }
}

/// Top left corner of a display on the desktop.
fn position(display: u32) -> (i32, i32) {
    let displays = sr_capture_windows::list_displays().unwrap_or_default();
    displays
        .get(display as usize)
        .map_or((0, 0), |d| (d.x, d.y))
}

/// Build number of this Windows; Windows 11 starts at 22000.
pub fn build() -> u32 {
    // SAFETY: a plain C struct for which all zeroes is valid.
    let mut version: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    version.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
    // SAFETY: `version` is writable and carries its own size.
    unsafe { RtlGetVersion(&mut version) };
    version.dwBuildNumber
}

/// Let `child` go first on the graphics card. Otherwise a game that uses all of
/// it starves the capture and the stream stutters. The highest class takes an
/// administrator.
pub fn raise_gpu_priority(child: &Child) {
    let set = |class| {
        // SAFETY: the handle is valid for as long as `child` is borrowed.
        unsafe { D3DKMTSetProcessSchedulingPriorityClass(child.as_raw_handle().cast(), class) }
    };
    let high = set(D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH);
    if high >= 0 {
        return log::info!("graphics priority of the stream: high");
    }
    let above_normal = set(D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL);
    if above_normal >= 0 {
        log::info!(
            "graphics priority of the stream: above normal ({high:#x} for high); if games \
             make it stutter, run the host as administrator"
        );
    } else {
        log::info!(
            "no graphics priority for the stream ({high:#x}, {above_normal:#x}); if games \
             make it stutter, run the host as administrator"
        );
    }
}

/// Let `child` have the processor whenever it needs it, also while a game uses
/// all of it. Without this a picture comes too late now and then.
pub fn raise_priority(child: &Child) {
    // SAFETY: the handle is valid for as long as `child` is borrowed.
    if unsafe { SetPriorityClass(child.as_raw_handle().cast(), HIGH_PRIORITY_CLASS) } == 0 {
        log::info!(
            "no processor priority for the stream: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// Clicking into a console window normally pauses the program at its next
/// output, which would freeze the stream.
pub fn keep_console_running() {
    // SAFETY: only this process's own console mode is read and changed.
    unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(input, &mut mode) != 0 {
            SetConsoleMode(
                input,
                (mode | ENABLE_EXTENDED_FLAGS) & !ENABLE_QUICK_EDIT_MODE,
            );
        }
    }
}

/// Refreshes a still display after changes and on request.
///
/// Windows hands out a picture only when something changes. But the last one
/// before a pause is still coarse, and one that got lost has to be sent again.
/// So a single, practically invisible pixel changes when nothing else does. It
/// is gone while a game or a video runs, because a window on top of them would
/// cost them speed.
pub struct Nudge {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Nudge {
    /// `seen` tells which pictures come.
    pub fn new(display: u32, seen: Arc<Seen>) -> Nudge {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("sr-nudge".into())
            .spawn(move || nudge(display, &seen, &stopped))
            .ok();
        Nudge { stop, thread }
    }
}

impl Drop for Nudge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn nudge(display: u32, seen: &Seen, stop: &AtomicBool) {
    let (x, y) = position(display);
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a class of Windows itself; the strings are valid or null.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            x,
            y,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    if window.is_null() {
        return log::warn!(
            "no pictures while the display is still: {}",
            std::io::Error::last_os_error()
        );
    }
    let (mut visible, mut alpha) = (false, 1);
    let mut stillness = Stillness::default();
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(25));
        let now = crate::pipeline::mono_us();
        let due = stillness.nudge(now, seen);
        // SAFETY: the window belongs to this thread.
        unsafe {
            let mut message = std::mem::zeroed();
            while PeekMessageW(&mut message, window, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
            if visible && stillness.hide(now) {
                ShowWindow(window, SW_HIDE);
                visible = false;
            } else if due {
                alpha = 3 - alpha; // of 255
                SetLayeredWindowAttributes(window, 0, alpha, LWA_ALPHA);
                if !visible {
                    ShowWindow(window, SW_SHOWNOACTIVATE);
                    visible = true;
                }
            }
        }
    }
    // SAFETY: as above.
    unsafe { DestroyWindow(window) };
}

/// The steps of an animated pointer. Windows itself uses this function, but does
/// not describe it: `step` picks one, which is returned as a pointer of its own.
/// The other two tell how long each is shown, in sixtieths of a second, and how many
/// there are.
type FrameInfo = unsafe extern "system" fn(
    pointer: HCURSOR,
    reserved: *const u16,
    step: u32,
    lasts: *mut u32,
    steps: *mut u32,
) -> HCURSOR;

/// The mouse pointer.
pub struct Cursor {
    display: u32,
    monitor: HMONITOR,
    frame_info: Option<FrameInfo>,
}

impl Cursor {
    /// On this display.
    pub fn new(display: u32) -> Cursor {
        // SAFETY: both names end with a zero. user32.dll is part of this program.
        let frame_info =
            unsafe { GetProcAddress(GetModuleHandleW(w!("user32.dll")), s!("GetCursorFrameInfo")) };
        Cursor {
            display,
            monitor: monitor(display) as HMONITOR,
            // SAFETY: this is how Windows declares that function.
            frame_info: frame_info.map(|f| unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, FrameInfo>(f)
            }),
        }
    }

    /// Where the display is on the desktop.
    fn area(&mut self) -> Option<RECT> {
        for _ in 0..2 {
            // SAFETY: a plain C struct for which all zeroes is valid.
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            // SAFETY: `info` is writable and carries its own size.
            if unsafe { GetMonitorInfoW(self.monitor, &mut info) } != 0 {
                return Some(info.rcMonitor);
            }
            // A display may get another handle when its mode changes.
            self.monitor = monitor(self.display) as HMONITOR;
        }
        None
    }

    /// The step that an animated `pointer` is at.
    fn frame(&self, pointer: HCURSOR) -> HCURSOR {
        let Some(frame_info) = self.frame_info else {
            return pointer;
        };
        let (mut lasts, mut steps) = (0, 0);
        let mut at = |step| {
            // SAFETY: two valid out-parameters; Windows checks the handle.
            unsafe { frame_info(pointer, std::ptr::null(), step, &mut lasts, &mut steps) }
        };
        if at(0).is_null() || steps < 2 {
            return pointer;
        }
        let sixtieths = crate::pipeline::mono_us() * 60 / 1_000_000;
        let step = sixtieths / u64::from(lasts.max(1)) % u64::from(steps);
        // SAFETY: as above.
        let frame = unsafe {
            frame_info(
                pointer,
                std::ptr::null(),
                step as u32,
                &mut lasts,
                &mut steps,
            )
        };
        if frame.is_null() {
            pointer
        } else {
            frame
        }
    }
}

impl pointer::Source for Cursor {
    fn look(&mut self) -> Option<pointer::Seen> {
        let area = self.area()?;
        // SAFETY: a plain C struct for which all zeroes is valid.
        let mut info: CURSORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
        // SAFETY: `info` is writable and carries its own size.
        if unsafe { GetCursorInfo(&mut info) } == 0 {
            return None;
        }
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let (x, y) = (
            info.ptScreenPos.x - area.left,
            info.ptScreenPos.y - area.top,
        );
        let here = (0..width).contains(&x) && (0..height).contains(&y);
        // A program can hide it, and so does Windows after a touch.
        let visible = here && info.flags == CURSOR_SHOWING && !info.hCursor.is_null();
        // The middle of its pixel.
        let along = |v: i32, of: i32| ((f64::from(v) + 0.5) / f64::from(of) * 65_536.0) as u16;
        Some(pointer::Seen {
            handle: if visible {
                self.frame(info.hCursor) as u64
            } else {
                0
            },
            at: (along(x, width), along(y, height)),
            display: (width as u16, height as u16),
        })
    }

    fn shape(&mut self, handle: u64) -> Option<CursorShape> {
        // SAFETY: a plain C struct for which all zeroes is valid.
        let mut icon: ICONINFO = unsafe { std::mem::zeroed() };
        // SAFETY: `icon` is writable, and Windows checks the handle.
        if unsafe { GetIconInfo(handle as HCURSOR, &mut icon) } == 0 {
            return None;
        }
        let (mask, color) = (Bitmap(icon.hbmMask), Bitmap(icon.hbmColor));
        let (width, rows, mask) = mask.read()?;
        let color = if color.0.is_null() {
            None
        } else {
            Some(color.read()?.2)
        };
        let height = if color.is_some() { rows } else { rows / 2 };
        Some(CursorShape {
            width: width as u16,
            height: height as u16,
            hotspot_x: icon.xHotspot.min(width as u32 - 1) as u16,
            hotspot_y: icon.yHotspot.min((height as u32).saturating_sub(1)) as u16,
            rgba: pointer::pixels(width, &mask, color.as_deref()).into(),
        })
    }
}

/// A bitmap that is ours to throw away.
struct Bitmap(HBITMAP);

impl Bitmap {
    /// Its width and height, and its pixels as 0xAARRGGBB.
    fn read(&self) -> Option<(usize, usize, Vec<u32>)> {
        const MOST: i32 = 2 * CursorShape::MAX_DIMENSION as i32;
        // SAFETY: plain C structs for which all zeroes is valid.
        let (mut about, mut format): (BITMAP, BITMAPINFO) = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<BITMAP>() as i32;
        // SAFETY: `about` has room for that many bytes.
        if unsafe { GetObjectW(self.0, size, std::ptr::from_mut(&mut about).cast()) } != size {
            return None;
        }
        let (width, height) = (about.bmWidth, about.bmHeight);
        if !(1..=MOST).contains(&width) || !(1..=MOST).contains(&height) {
            return None;
        }
        format.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Counted from the top.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..format.bmiHeader
        };
        let mut pixels = vec![0u32; (width * height) as usize];
        // SAFETY: `pixels` has room for all rows at 32 bits per pixel, which need no
        // table of colours behind `format`.
        let rows = unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let to = pixels.as_mut_ptr().cast();
            let rows = GetDIBits(
                screen,
                self.0,
                0,
                height as u32,
                to,
                &mut format,
                DIB_RGB_COLORS,
            );
            ReleaseDC(std::ptr::null_mut(), screen);
            rows
        };
        (rows == height).then_some((width as usize, height as usize, pixels))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: it is ours and no longer used.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// What Windows has to know while somebody is connected: keep the display on,
/// because a display that is off cannot be captured and somebody who only
/// watches gives no sign of life, and run this program without delay. The task
/// scheduler starts programs with less priority than a game has. Create and
/// drop it on the same thread.
pub struct Streaming(());

impl Streaming {
    pub fn new() -> Self {
        // SAFETY: only sets this process's priority and this thread's power
        // requests.
        unsafe {
            SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        }
        Streaming(())
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        restore_refresh_rate();
        // SAFETY: as above.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
            SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        }
    }
}
