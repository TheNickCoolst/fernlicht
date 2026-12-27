//! The window itself, drawn with plain Win32 calls so that it costs nothing
//! while a game runs.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use sr_core::Error;
use sr_host::cli::{self, Outcome};
use sr_host::config::Config;
use sr_host::status::{self, Phase};
use sr_host::{logger, platform, session};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{CreateMutexW, CREATE_NEW_CONSOLE};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::view::{self, Area, Button, Machine, Tone, View};

const NIGHT: COLORREF = rgb(0x0A1030);
const CARD: COLORREF = rgb(0x17204A);
const RAISED: COLORREF = rgb(0x26326B);
const PRESSED: COLORREF = rgb(0x33418A);
const WHITE: COLORREF = rgb(0xFFFFFF);
const DIM: COLORREF = rgb(0x9AA5CC);
const BEAM: COLORREF = rgb(0x9CC3FF);
const GOOD: COLORREF = rgb(0x5BE49B);
const BUSY: COLORREF = rgb(0xFFC95B);
const BAD: COLORREF = rgb(0xFF7B7B);

const STYLE: WINDOW_STYLE =
    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;

/// Something happened to the symbol beside the clock.
const TRAY: u32 = WM_APP + 1;
/// An installation ended.
const INSTALLED: u32 = WM_APP + 2;
const TICK: usize = 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Fernlicht";
const CLIPBOARD_TEXT: u32 = 13; // CF_UNICODETEXT

/// `0xRRGGBB` the way Windows wants it.
const fn rgb(hex: u32) -> COLORREF {
    (hex & 0xFF) << 16 | (hex & 0xFF00) | hex >> 16
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct Fonts {
    headline: HFONT,
    value: HFONT,
    key: HFONT,
    body: HFONT,
    small: HFONT,
}

struct App {
    window: HWND,
    dpi: i32,
    icon: HICON,
    fonts: Fonts,
    buttons: Vec<(Button, HWND)>,
    /// Broadcast by a second start of the program.
    show_message: u32,
    /// Broadcast by Explorer after it crashed and came back without symbols.
    taskbar_message: u32,
    /// Whether the configuration names an ffmpeg.
    own_ffmpeg: bool,
    view: RefCell<View>,
    machine: RefCell<Machine>,
    copied: Cell<Option<Instant>>,
    ticks: Cell<u32>,
    explained_tray: Cell<bool>,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

/// Run the host with its window until the user quits.
pub fn run() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let hidden = args.iter().any(|a| a == "--hidden");
    args.retain(|a| a != "--hidden");
    let (config, warnings) = match cli::parse_args(args) {
        Ok(Outcome::Run { config, warnings }) => (config, warnings),
        Ok(Outcome::Help) => return say(null_mut(), cli::HELP, MB_ICONINFORMATION),
        Ok(Outcome::Version) => {
            return say(null_mut(), env!("CARGO_PKG_VERSION"), MB_ICONINFORMATION)
        }
        Err(e) => return say(null_mut(), &e, MB_ICONERROR),
    };

    // SAFETY: the strings end with a zero and live through the calls.
    let show_message = unsafe { RegisterWindowMessageW(wide("FernlichtHostShow").as_ptr()) };
    // The mutex is never closed: it has to last as long as the program.
    // SAFETY: as above; no security attributes.
    let first = unsafe {
        let mutex = CreateMutexW(null(), 0, wide(r"Local\FernlichtHost").as_ptr());
        !mutex.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    };
    if !first {
        // SAFETY: only sends a message without any pointer.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
            PostMessageW(HWND_BROADCAST, show_message, 0, 0);
        }
        return;
    }
    // Not before: the log belongs to the one that runs.
    start_log(&config);
    for warning in &warnings {
        log::warn!("config: {warning}");
    }

    if !open_window(show_message, config.ffmpeg.is_some(), hidden) {
        return say(
            null_mut(),
            "Das Fenster lässt sich nicht öffnen.",
            MB_ICONERROR,
        );
    }
    let host = serve(config);
    // SAFETY: the usual message loop; `message` is writable.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            let window = APP.with(|app| app.get().map_or(null_mut(), |app| app.window));
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    // Let a running session say goodbye and end its ffmpeg.
    session::stop_flag().store(true, Ordering::Release);
    let _ = host.recv_timeout(Duration::from_secs(3));
}

fn log_file() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDATA")?);
    Some(dir.join("Fernlicht").join("host.log"))
}

fn start_log(config: &Config) {
    if let Some(path) = log_file() {
        let _ = logger::log_to(&path);
    }
    logger::init(logger::resolve_level(config.log_level));
    log::info!("---- Fernlicht Host {} started", env!("FERNLICHT_VERSION"));
    std::panic::set_hook(Box::new(|info| log::error!("{info}")));
}

/// Run the host on its own thread. The receiver hears when it has ended.
fn serve(mut config: Config) -> Receiver<()> {
    let (done, ended) = channel();
    if config.key.is_none() {
        config.key = std::env::var("SR_KEY").ok().filter(|k| !k.is_empty());
    }
    std::thread::spawn(move || {
        let stop = session::stop_flag();
        while !stop.load(Ordering::Acquire) {
            if let Err(e) = session::run_daemon(&config, stop) {
                log::error!("host: {e}");
                let why = match &e {
                    Error::Io(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        "Auf diesem PC läuft schon ein anderer Host.".to_string()
                    }
                    e => e.to_string(),
                };
                status::update(|s| s.phase = Phase::Failed(why));
                for _ in 0..50 {
                    if !stop.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        let _ = done.send(());
    });
    ended
}

fn say(owner: HWND, text: &str, icon: MESSAGEBOX_STYLE) {
    // SAFETY: both strings end with a zero and live through the call.
    unsafe {
        MessageBoxW(
            owner,
            wide(text).as_ptr(),
            wide("Fernlicht Host").as_ptr(),
            MB_OK | icon,
        )
    };
}

/// Create the window, its buttons and the symbol beside the clock.
fn open_window(show_message: u32, own_ffmpeg: bool, hidden: bool) -> bool {
    // SAFETY: every pointer handed over is to a live local or to a string that
    // ends with a zero; the class name is registered before it is used.
    unsafe {
        let program = GetModuleHandleW(null());
        let icon = |metric| {
            let size = GetSystemMetrics(metric);
            LoadImageW(
                program,
                std::ptr::without_provenance(1), // the icon's number in the program file
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        };
        let small_icon = icon(SM_CXSMICON);
        let class_name = wide("FernlichtHost");
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(on_message),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: program,
            hIcon: icon(SM_CXICON),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: small_icon,
        };
        if RegisterClassExW(&class) == 0 {
            return false;
        }
        let window = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("Fernlicht Host").as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            view::WIDTH,
            view::WIDTH,
            null_mut(),
            null_mut(),
            program,
            null(),
        );
        if window.is_null() {
            return false;
        }
        // Dark title bar. Older Windows versions ignore what they do not know.
        const DARK_MODE: u32 = 20;
        const CAPTION_COLOR: u32 = 35;
        for (attribute, value) in [(DARK_MODE, 1u32), (CAPTION_COLOR, NIGHT)] {
            DwmSetWindowAttribute(window, attribute, (&raw const value).cast(), 4);
        }

        let mut buttons = Vec::new();
        for button in Button::ALL {
            let handle = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                0,
                0,
                0,
                window,
                button.id() as HMENU,
                program,
                null(),
            );
            if handle.is_null() {
                return false;
            }
            buttons.push((button, handle));
        }

        let dpi = GetDpiForSystem() as i32;
        let font = |size: i32, weight: u32, face: &str| {
            CreateFontW(
                -size * dpi / 96,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide(face).as_ptr(),
            )
        };
        let machine = look_around(own_ffmpeg);
        let taskbar_message = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let app = App {
            window,
            dpi,
            icon: small_icon,
            fonts: Fonts {
                headline: font(22, FW_SEMIBOLD, "Segoe UI"),
                value: font(20, FW_SEMIBOLD, "Segoe UI"),
                key: font(20, FW_SEMIBOLD, "Consolas"),
                body: font(14, FW_NORMAL, "Segoe UI"),
                small: font(12, FW_NORMAL, "Segoe UI"),
            },
            buttons,
            show_message,
            taskbar_message,
            own_ffmpeg,
            view: RefCell::new(View::new(&status::get(), &machine, false)),
            machine: RefCell::new(machine),
            copied: Cell::new(None),
            ticks: Cell::new(0),
            explained_tray: Cell::new(false),
        };
        // A host that runs as administrator hears programs that do not only
        // with this.
        for message in [show_message, taskbar_message] {
            ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, null_mut());
        }
        APP.with(|cell| {
            let app = cell.get_or_init(|| app);
            app.arrange();
            app.tray(NIM_ADD, None);
            if !hidden {
                app.show();
            }
        });
        SetTimer(window, TICK, 500, None);
        true
    }
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    APP.with(|app| app.get()?.handle(message, wparam, lparam))
        // SAFETY: hands on exactly what Windows handed over.
        .unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

/// What only this PC itself can tell. With `own_ffmpeg`, the configuration names
/// one and nothing has to be installed.
fn look_around(own_ffmpeg: bool) -> Machine {
    Machine {
        address: address(),
        ffmpeg: own_ffmpeg || platform::ffmpeg_present(),
        controllers: controller_driver(),
        autostart: autostart_command()
            .is_some_and(|wanted| registry_text(RUN_KEY, RUN_NAME).as_ref() == Some(&wanted)),
        installing: false,
    }
}

fn address() -> String {
    session::lan_ip().map_or_else(String::new, |ip| ip.to_string())
}

fn controller_driver() -> bool {
    let path = wide(r"SYSTEM\CurrentControlSet\Services\ViGEmBus");
    let mut key: HKEY = null_mut();
    // SAFETY: `path` ends with a zero, `key` is writable and closed again.
    unsafe {
        let found = RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut key);
        if found == ERROR_SUCCESS {
            RegCloseKey(key);
        }
        found == ERROR_SUCCESS
    }
}

/// A text the current user's registry holds.
fn registry_text(key: &str, name: &str) -> Option<String> {
    let mut text = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&text) as u32;
    // SAFETY: the names end with a zero; `bytes` is the size of `text`.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let end = text.iter().position(|&c| c == 0)?;
    (result == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..end]))
}

/// What Windows has to run at logon to start this program.
fn autostart_command() -> Option<String> {
    let program = std::env::current_exe().ok()?;
    Some(format!("\"{}\" --hidden", program.display()))
}

/// Start with Windows, or stop doing so.
fn set_autostart(on: bool) -> bool {
    let (path, name) = (wide(RUN_KEY), wide(RUN_NAME));
    let Some(command) = autostart_command() else {
        return false;
    };
    let command = wide(&command);
    // SAFETY: all strings end with a zero, the size is that of `command`, and
    // the key is closed again.
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_SET_VALUE, &mut key)
            != ERROR_SUCCESS
        {
            return false;
        }
        let result = if on {
            let bytes = std::mem::size_of_val(command.as_slice()) as u32;
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                command.as_ptr().cast(),
                bytes,
            )
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        result == ERROR_SUCCESS
    }
}

/// Copy `text`, for example the key.
fn copy(owner: HWND, text: &str) -> bool {
    let text = wide(text);
    // SAFETY: the memory is as large as `text` and belongs to the clipboard
    // once it has accepted it.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(text.as_slice()));
        if memory.is_null() {
            return false;
        }
        let target = GlobalLock(memory).cast::<u16>();
        if !target.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), target, text.len());
            GlobalUnlock(memory);
            if OpenClipboard(owner) != 0 {
                EmptyClipboard();
                let taken = !SetClipboardData(CLIPBOARD_TEXT, memory).is_null();
                CloseClipboard();
                if taken {
                    return true;
                }
            }
        }
        GlobalFree(memory);
        false
    }
}

impl App {
    /// React to a message; `None` leaves it to Windows.
    fn handle(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(1),
            WM_DRAWITEM => {
                // SAFETY: Windows passes a valid pointer with this message.
                self.draw_button(unsafe { &*(lparam as *const DRAWITEMSTRUCT) });
                return Some(1);
            }
            WM_COMMAND => match (wparam & 0xFFFF) as i32 {
                IDCANCEL => self.hide(),
                IDOK => self.press_focused(),
                id => self.click(Button::from_id(id as usize)?),
            },
            WM_TIMER => self.tick(),
            WM_ACTIVATE => {
                if wparam & 0xFFFF != 0 {
                    self.look_again();
                }
                return None;
            }
            WM_CLOSE => self.hide(),
            WM_DESTROY => {
                self.tray(NIM_DELETE, None);
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
            }
            TRAY => match (lparam & 0xFFFF) as u32 {
                WM_LBUTTONUP => self.show(),
                WM_RBUTTONUP => self.tray_menu(),
                _ => {}
            },
            INSTALLED => {
                self.machine.borrow_mut().installing = false;
                self.look_again();
                status::recheck();
            }
            _ if message == self.show_message => self.show(),
            _ if message == self.taskbar_message => self.tray(NIM_ADD, None),
            _ => return None,
        }
        Some(0)
    }

    fn px(&self, logical: i32) -> i32 {
        logical * self.dpi / 96
    }

    fn rect(&self, area: Area) -> RECT {
        RECT {
            left: self.px(area.x),
            top: self.px(area.y),
            right: self.px(area.x + area.w),
            bottom: self.px(area.y + area.h),
        }
    }

    fn tick(&self) {
        let ticks = self.ticks.get().wrapping_add(1);
        self.ticks.set(ticks);
        if ticks % 10 == 0 {
            let address = address();
            self.machine.borrow_mut().address = address;
        }
        self.refresh();
    }

    fn look_again(&self) {
        let found = look_around(self.own_ffmpeg);
        {
            let mut machine = self.machine.borrow_mut();
            let installing = machine.installing;
            *machine = Machine {
                installing,
                ..found
            };
        }
        self.refresh();
    }

    /// Show what has changed, if anything has.
    fn refresh(&self) {
        let copied = self
            .copied
            .get()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
        let view = View::new(&status::get(), &self.machine.borrow(), copied);
        if *self.view.borrow() != view {
            *self.view.borrow_mut() = view;
            self.arrange();
            self.tray(NIM_MODIFY, None);
        }
    }

    /// Put the buttons where the current content wants them.
    fn arrange(&self) {
        let view = self.view.borrow().clone();
        let (height, places) = view::layout(&view);
        // SAFETY: the window and its buttons live as long as the program.
        unsafe {
            let mut frame = RECT {
                left: 0,
                top: 0,
                right: self.px(view::WIDTH),
                bottom: self.px(height),
            };
            AdjustWindowRectExForDpi(&mut frame, STYLE, 0, 0, self.dpi as u32);
            SetWindowPos(
                self.window,
                null_mut(),
                0,
                0,
                frame.right - frame.left,
                frame.bottom - frame.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for &(button, handle) in &self.buttons {
                let Some((_, area)) = places.iter().find(|p| p.0 == button) else {
                    ShowWindow(handle, SW_HIDE);
                    continue;
                };
                // Screen readers read this text; the switch says its state.
                let label = match button {
                    Button::Autostart if view.autostart => "Mit Windows starten: an",
                    Button::Autostart => "Mit Windows starten: aus",
                    _ => view.label(button),
                };
                SetWindowTextW(handle, wide(label).as_ptr());
                let r = self.rect(*area);
                SetWindowPos(
                    handle,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                InvalidateRect(handle, null(), 0);
            }
            InvalidateRect(self.window, null(), 0);
        }
    }

    fn show(&self) {
        // SAFETY: the window lives as long as the program.
        unsafe {
            let how = if IsIconic(self.window) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            ShowWindow(self.window, how);
            SetForegroundWindow(self.window);
        }
    }

    /// Keep running without a window.
    fn hide(&self) {
        // SAFETY: the window lives as long as the program.
        unsafe { ShowWindow(self.window, SW_HIDE) };
        if !self.explained_tray.replace(true) {
            self.tray(
                NIM_MODIFY,
                Some("Der Host läuft weiter. Das Symbol neben der Uhr öffnet das Fenster wieder."),
            );
        }
    }

    /// Add, change or remove the symbol beside the clock.
    fn tray(&self, action: NOTIFY_ICON_MESSAGE, news: Option<&str>) {
        fn put(target: &mut [u16], text: &str) {
            let space = target.len() - 1;
            for (to, from) in target[..space].iter_mut().zip(text.encode_utf16()) {
                *to = from;
            }
        }
        // SAFETY: a plain C struct for which all zeroes is valid.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = self.icon;
        put(&mut data.szTip, &self.view.borrow().tip());
        if let Some(news) = news {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO;
            put(&mut data.szInfoTitle, "Fernlicht");
            put(&mut data.szInfo, news);
        }
        // SAFETY: `data` carries its own size and lives through the call.
        unsafe { Shell_NotifyIconW(action, &data) };
    }

    fn tray_menu(&self) {
        // SAFETY: the menu is destroyed again; the strings end with a zero.
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            AppendMenuW(menu, MF_STRING, MENU_OPEN, wide("Öffnen").as_ptr());
            AppendMenuW(menu, MF_STRING, MENU_QUIT, wide("Beenden").as_ptr());
            SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
            let mut at = POINT { x: 0, y: 0 };
            GetCursorPos(&mut at);
            // Without these two, the menu stays open when one clicks elsewhere.
            SetForegroundWindow(self.window);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let chosen = TrackPopupMenu(menu, flags, at.x, at.y, 0, self.window, null());
            PostMessageW(self.window, WM_NULL, 0, 0);
            DestroyMenu(menu);
            chosen as usize
        };
        match chosen {
            MENU_OPEN => self.show(),
            MENU_QUIT => self.quit(),
            _ => {}
        }
    }

    /// Enter presses the button that has the focus.
    fn press_focused(&self) {
        // SAFETY: only sends a click to one of this window's own buttons.
        unsafe {
            let focus = GetFocus();
            if self.buttons.iter().any(|b| b.1 == focus) {
                SendMessageW(focus, BM_CLICK, 0, 0);
            }
        }
    }

    fn click(&self, button: Button) {
        match button {
            Button::Copy => {
                let key = status::get().key;
                if !key.is_empty() && copy(self.window, &key) {
                    self.copied.set(Some(Instant::now()));
                    self.refresh();
                }
            }
            Button::Ffmpeg => self.install("Gyan.FFmpeg"),
            Button::Controllers => self.install("ViGEm.ViGEmBus"),
            Button::Autostart => {
                let on = !self.view.borrow().autostart;
                if !set_autostart(on) {
                    say(
                        self.window,
                        "Windows hat die Einstellung nicht angenommen.",
                        MB_ICONERROR,
                    );
                }
                self.look_again();
            }
            Button::Log => {
                if let Some(path) = log_file() {
                    let path = wide(&path.display().to_string());
                    // SAFETY: the strings end with a zero and live through it.
                    unsafe {
                        ShellExecuteW(
                            self.window,
                            wide("open").as_ptr(),
                            path.as_ptr(),
                            null(),
                            null(),
                            SW_SHOWNORMAL,
                        )
                    };
                }
            }
            Button::Quit => self.quit(),
        }
    }

    /// Install a package in a console of its own, where winget can ask about
    /// licences and show its progress.
    fn install(&self, package: &str) {
        let console = Command::new("cmd.exe")
            .raw_arg(format!("/c winget install --id {package} -e || pause"))
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn();
        let mut console = match console {
            Ok(console) => console,
            Err(e) => {
                let text = format!("Die Installation startet nicht: {e}");
                return say(self.window, &text, MB_ICONERROR);
            }
        };
        self.machine.borrow_mut().installing = true;
        self.refresh();
        let window = self.window as usize;
        std::thread::spawn(move || {
            let _ = console.wait();
            // SAFETY: a message without pointers; a closed window ignores it.
            unsafe { PostMessageW(window as HWND, INSTALLED, 0, 0) };
        });
    }

    fn quit(&self) {
        let live = self.view.borrow().live;
        // SAFETY: the strings end with a zero; the window is this thread's own.
        unsafe {
            if live {
                let text = "Gerade ist ein Gerät verbunden. Den Host trotzdem beenden?";
                let answer = MessageBoxW(
                    self.window,
                    wide(text).as_ptr(),
                    wide("Fernlicht Host").as_ptr(),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                );
                if answer != IDYES {
                    return;
                }
            }
            DestroyWindow(self.window);
        }
    }

    fn paint(&self) {
        let view = self.view.borrow().clone();
        // SAFETY: begin and end belong together, and everything that is created
        // here is deleted here, after the old bitmap is back in its place.
        unsafe {
            let mut area: PAINTSTRUCT = std::mem::zeroed();
            let screen = BeginPaint(self.window, &mut area);
            let mut all: RECT = std::mem::zeroed();
            GetClientRect(self.window, &mut all);
            // Drawn off screen first, so that nothing flickers.
            let canvas = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, all.right, all.bottom);
            let before = SelectObject(canvas, bitmap);
            self.draw(canvas, &all, &view);
            BitBlt(screen, 0, 0, all.right, all.bottom, canvas, 0, 0, SRCCOPY);
            SelectObject(canvas, before);
            DeleteObject(bitmap);
            DeleteDC(canvas);
            EndPaint(self.window, &area);
        }
    }

    fn draw(&self, canvas: HDC, all: &RECT, view: &View) {
        let fonts = &self.fonts;
        let line = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        let tone = match view.tone {
            Tone::Busy => BUSY,
            Tone::Good => GOOD,
            Tone::Bad => BAD,
        };
        fill(canvas, all, NIGHT);
        self.panel(canvas, &self.rect(view::CARD), CARD, CARD);
        for (area, font, color, format, text) in [
            (view::DOT, fonts.headline, tone, line, "●"),
            (view::HEADLINE, fonts.headline, WHITE, line, &*view.headline),
            (
                view::DETAIL,
                fonts.body,
                DIM,
                DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS,
                &view.detail,
            ),
            (view::ADDRESS_LABEL, fonts.small, DIM, line, "Adresse"),
            (view::ADDRESS, fonts.value, WHITE, line, &view.address),
            (view::KEY_LABEL, fonts.small, DIM, line, "Schlüssel"),
            (view::KEY, fonts.key, WHITE, line, &view.key),
        ] {
            write(canvas, font, color, self.rect(area), format, text);
        }
    }

    /// A rounded box.
    fn panel(&self, canvas: HDC, r: &RECT, color: COLORREF, border: COLORREF) {
        let round = self.px(12);
        // SAFETY: what is created is deleted after the old objects are back.
        unsafe {
            let brush = CreateSolidBrush(color);
            let pen = CreatePen(PS_SOLID, self.px(1).max(1), border);
            let old_brush = SelectObject(canvas, brush);
            let old_pen = SelectObject(canvas, pen);
            RoundRect(canvas, r.left, r.top, r.right, r.bottom, round, round);
            SelectObject(canvas, old_brush);
            SelectObject(canvas, old_pen);
            DeleteObject(brush);
            DeleteObject(pen);
        }
    }

    fn draw_button(&self, item: &DRAWITEMSTRUCT) {
        let Some(button) = Button::from_id(item.CtlID as usize) else {
            return;
        };
        let view = self.view.borrow().clone();
        let (canvas, r) = (item.hDC, item.rcItem);
        let pressed = item.itemState & ODS_SELECTED != 0;
        let focused = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
        let behind = if button == Button::Copy { CARD } else { NIGHT };
        let wanted = matches!(button, Button::Ffmpeg | Button::Controllers);
        let color = match (button, pressed) {
            (Button::Autostart, _) => behind,
            (_, true) => PRESSED,
            _ => RAISED,
        };
        let border = if focused || wanted { BEAM } else { color };
        fill(canvas, &r, behind);
        self.panel(canvas, &r, color, border);
        let line = DT_SINGLELINE | DT_VCENTER;
        let label = view.label(button);
        if button != Button::Autostart {
            let ink = if wanted { BEAM } else { WHITE };
            return write(canvas, self.fonts.body, ink, r, line | DT_CENTER, label);
        }
        let side = self.px(16);
        let top = r.top + (r.bottom - r.top - side) / 2;
        let mut mark = RECT {
            left: r.left + self.px(8),
            top,
            right: r.left + self.px(8) + side,
            bottom: top + side,
        };
        if view.autostart {
            fill(canvas, &mark, BEAM);
            write(canvas, self.fonts.body, NIGHT, mark, line | DT_CENTER, "✓");
        } else {
            fill(canvas, &mark, DIM);
            // SAFETY: `mark` is writable.
            unsafe { InflateRect(&mut mark, -self.px(2), -self.px(2)) };
            fill(canvas, &mark, NIGHT);
        }
        let text = RECT {
            left: r.left + self.px(32),
            ..r
        };
        write(canvas, self.fonts.body, WHITE, text, line, label);
    }
}

fn fill(canvas: HDC, r: &RECT, color: COLORREF) {
    // SAFETY: the brush is deleted again and nothing else uses it.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(canvas, r, brush);
        DeleteObject(brush);
    }
}

fn write(canvas: HDC, font: HFONT, color: COLORREF, mut r: RECT, format: u32, text: &str) {
    let text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the length is that of `text`, and the old font goes back.
    unsafe {
        let before = SelectObject(canvas, font.cast::<c_void>());
        SetBkMode(canvas, TRANSPARENT as i32);
        SetTextColor(canvas, color);
        let format = format | DT_NOPREFIX;
        DrawTextW(canvas, text.as_ptr(), text.len() as i32, &mut r, format);
        SelectObject(canvas, before);
    }
}
