//! How long an input takes until its effect is in a decoded picture: moves the
//! host's mouse pointer and waits for it to appear in the stream.
//! Usage: `latency <ip:port> [fps] [kbps] [height] [seconds]`, key in `SR_KEY`,
//! `CODEC` is `h264`, `hevc` or `av1`. Needs a Mac.

#[cfg(target_os = "macos")]
mod mac;

fn main() {
    #[cfg(target_os = "macos")]
    mac::run();
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("latency reads the picture through IOSurface, so it needs a Mac.");
        std::process::exit(1);
    }
}
