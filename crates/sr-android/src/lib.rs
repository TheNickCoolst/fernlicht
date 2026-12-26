//! Native part of the Android client: `android/` holds the Java part.
//!
//! Only the bridge, the video decoder and the log are here; everything else
//! is shared with the other clients in `sr-viewer`.
#![cfg(target_os = "android")]

mod bridge;
mod decoder;
mod logcat;
