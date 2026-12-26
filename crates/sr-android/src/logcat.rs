//! Sends log messages to logcat.

use std::ffi::{c_char, c_int, CString};

#[link(name = "log")]
extern "C" {
    fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

struct Logcat;

fn write(priority: c_int, text: String) {
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and alive for the call.
    unsafe { __android_log_write(priority, c"Fernlicht".as_ptr(), text.as_ptr()) };
}

impl log::Log for Logcat {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let priority = match record.level() {
            log::Level::Error => 6,
            log::Level::Warn => 5,
            log::Level::Info => 4,
            log::Level::Debug => 3,
            log::Level::Trace => 2,
        };
        write(priority, record.args().to_string());
    }

    fn flush(&self) {}
}

/// Install the logger; panics are logged as well, since stderr goes nowhere.
pub fn install() {
    if log::set_logger(&Logcat).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
        std::panic::set_hook(Box::new(|info| write(6, info.to_string())));
    }
}
