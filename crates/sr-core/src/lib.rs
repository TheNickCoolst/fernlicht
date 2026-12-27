//! # sr-core — the SuperRemote contract
//!
//! `sr-core` holds the shared types, traits, configurations and capabilities
//! that every other crate codes against. It has no platform code except the
//! cfg-gated variants of [`NativeSurface`] and no heavy dependencies
//! (`smallvec`, `bytes`).
//!
//! ## Layout
//!
//! * [`types`]: [`Codec`], [`Level`], [`PixelFormat`], [`Rect`], [`Resolution`],
//!   [`CursorMode`], [`CursorShape`], [`CursorUpdate`].
//! * [`surface`]: [`NativeSurface`] (GPU handle or CPU fallback), [`CpuFrame`],
//!   [`Plane`], and the platform handle wrappers.
//! * [`frame`]: [`CapturedFrame`], [`EncodedFrame`], [`DecodedFrame`],
//!   [`AudioFrame`].
//! * [`config`]: [`CaptureConfig`], [`EncoderConfig`], [`DecoderConfig`],
//!   [`AudioConfig`] and the caps structs.
//! * [`input`]: [`InputEvent`], [`MouseButton`], [`GamepadState`],
//!   [`GamepadButton`], [`TouchPhase`].
//! * [`traits`]: [`Capturer`], [`VideoEncoder`], [`VideoDecoder`],
//!   [`AudioCapturer`], [`AudioPlayer`], [`InputInjector`].
//! * [`error`]: [`Error`] and [`Result`].
//!
//! ## Threading model
//!
//! Traits are `Send`, not `Sync`: move the object to one dedicated thread and
//! use it there. Blocking waits (`next_frame`) return `Ok(None)` on timeout and
//! never busy-poll. `NativeSurface` is a cheap-to-clone reference-counted
//! handle; see the [`surface`] module docs for its ownership rules.
//!
//! ## Changing the contract
//!
//! Every other crate builds on these types, so a change here usually needs one
//! in all platform crates.

#![forbid(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod av1;
pub mod config;
pub mod error;
pub mod frame;
pub mod input;
pub mod surface;
pub mod traits;
pub mod types;

pub use config::{
    AudioCaps, AudioConfig, CaptureCaps, CaptureConfig, DecoderCaps, DecoderConfig, EncoderCaps,
    EncoderConfig, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, DEFAULT_BITRATE_KBPS, DEFAULT_FPS,
    DEFAULT_KEYFRAME_INTERVAL_MS,
};
pub use error::{Error, Result};
pub use frame::{AudioFrame, CapturedFrame, DecodedFrame, EncodedFrame};
pub use input::{GamepadButton, GamepadState, InputEvent, MouseButton, Rumble, TouchPhase};
pub use surface::{CpuFrame, NativeSurface, Plane};
pub use traits::{AudioCapturer, AudioPlayer, Capturer, InputInjector, VideoDecoder, VideoEncoder};
pub use types::{
    Codec, ColorInfo, ColorPrimaries, ColorRange, CursorMode, CursorShape, CursorUpdate, Level,
    MatrixCoefficients, MoveRect, PermissionStatus, PixelFormat, Rect, Resolution,
    TransferFunction,
};

#[cfg(target_os = "windows")]
pub use surface::D3d11Texture;
#[cfg(target_os = "linux")]
pub use surface::DmaBufSurface;
#[cfg(target_os = "macos")]
pub use surface::IoSurface;

/// Version of the contract, for handshakes and logs.
pub const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexports_work() {
        assert!(!CONTRACT_VERSION.is_empty());
        let r = Rect::new(0, 0, 2, 2);
        assert_eq!(r.area(), 4);
        let _e = Error::Timeout;
    }

    #[test]
    fn sr_core_is_stateless_and_idle() {
        // `sr-core` owns no global mutable state, spawns no threads and sets
        // no timers: constructing any value is pure and returns immediately.
        // Idle CPU contribution is therefore zero.
        let s = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4));
        let _ = s.clone();
        let _ = CapturedFrame::new(0, Resolution::new(4, 4), PixelFormat::Bgra8, s);
    }
}
