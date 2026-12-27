//! What the host is doing right now, for a window that shows it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use sr_core::Level;

/// Where the host is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Trying out encoders.
    #[default]
    Preparing,
    /// Ready for a client.
    Waiting,
    /// A client is connected.
    Streaming,
    /// The host cannot run; says why.
    Failed(String),
}

/// A snapshot of the host's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Where the host is.
    pub phase: Phase,
    /// The key clients need.
    pub key: String,
    /// The connected client's address.
    pub client: String,
    /// Size, rate and bitrate of the running video.
    pub video: Option<(u32, u32, u32, u32)>,
    /// How much data it takes, and whether the host found that out by itself.
    pub level: Option<(Level, bool)>,
    /// ffmpeg's encoder and whether it runs on the graphics card.
    pub encoder: Option<(&'static str, bool)>,
    /// Why there would be no picture.
    pub problem: String,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static RECHECK: AtomicBool = AtomicBool::new(false);

/// The state right now.
pub fn get() -> Status {
    let status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    status.clone().unwrap_or_default()
}

/// Change the state.
pub fn update(change: impl FnOnce(&mut Status)) {
    let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    change(status.get_or_insert_with(Status::default));
}

/// Have a waiting host look for encoders again, for example because ffmpeg
/// was installed.
pub fn recheck() {
    RECHECK.store(true, Ordering::Release);
}

pub(crate) fn take_recheck() -> bool {
    RECHECK.swap(false, Ordering::AcqRel)
}
