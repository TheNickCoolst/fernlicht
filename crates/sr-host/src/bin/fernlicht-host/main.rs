//! `fernlicht-host`: the Windows host as a program with a window and a symbol
//! beside the clock. `srhost` is the same host for a console.
#![cfg_attr(windows, windows_subsystem = "windows")]

// Elsewhere only its tests use it.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod view;
#[cfg(windows)]
mod window;

fn main() {
    #[cfg(windows)]
    window::run();
    #[cfg(not(windows))]
    {
        eprintln!("fernlicht-host is the Windows host; use srhost here.");
        std::process::exit(1);
    }
}
