//! `srclient`: the Mac app. Its window, decoder and sound come from macOS, so
//! elsewhere only the message in `main` is left.

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod args;
#[cfg(target_os = "macos")]
mod between;
#[cfg(target_os = "macos")]
mod connect;
#[cfg(target_os = "macos")]
mod gui;
#[cfg(target_os = "macos")]
mod journal;
#[cfg(target_os = "macos")]
mod media;
#[allow(dead_code)]
mod upscale;

// Placeholders from the first draft that the app does not use.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod client;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod pairing;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod present;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod present_module;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod stats;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod window;

fn main() {
    #[cfg(target_os = "macos")]
    app::run();
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("srclient is the Mac app.");
        std::process::exit(1);
    }
}
