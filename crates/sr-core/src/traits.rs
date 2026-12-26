//! The trait contract implemented by all platform crates.
//!
//! # General rules
//!
//! * Every trait is `Send`, so implementations can be boxed (`Box<dyn Capturer>`)
//!   and moved to a dedicated thread. They are not `Sync`: one thread owns the
//!   object.
//! * Methods that wait (`next_frame`) **block** until data is available or the
//!   timeout expires. They must never busy-poll.
//! * `caps()` / `default_*_caps()` are cheap and side-effect free; they may be
//!   called before `start`/`configure`.
//! * `stop()` / `Drop` release all OS resources (capture sessions, encoder
//!   sessions, callbacks). Idle cost after `stop()` must be zero.
//! * Errors are [`crate::Error`]; use the helper constructors to classify them.

use std::time::Duration;

use crate::config::{
    AudioCaps, AudioConfig, CaptureCaps, CaptureConfig, DecoderCaps, DecoderConfig, EncoderCaps,
    EncoderConfig,
};
use crate::error::Result;
use crate::frame::{AudioFrame, CapturedFrame, DecodedFrame, EncodedFrame};
use crate::input::InputEvent;

/// Screen / window capturer (host side).
///
/// The capturer runs on its own thread. `next_frame` blocks until pixels
/// changed or `timeout` expires; it returns `Ok(None)` on timeout. With no
/// screen damage it must not produce frames and must not wake up on its own
/// (damage-driven capture).
///
/// `Duration::ZERO` means "do not block": `next_frame` returns immediately
/// with whatever is available (or `Ok(None)`). Implementations that hold
/// non-`Send` platform objects (for example COM objects on Windows) are only
/// sound when confined to a single thread, as the `Send` bound plus the
/// "not `Sync`" rule already imply.
pub trait Capturer: Send {
    /// Capabilities of this capturer (backend, formats, limits).
    fn caps(&self) -> CaptureCaps;

    /// Start capturing with `config`. Fails with `InvalidState` if already
    /// running, `PermissionDenied` if the OS denies screen recording.
    fn start(&mut self, config: &CaptureConfig) -> Result<()>;

    /// Block until a new frame is available or `timeout` expires.
    ///
    /// Returns `Ok(Some(frame))` when pixels changed or the first frame
    /// arrived, `Ok(None)` on timeout (screen static / no damage), and an
    /// error when the capture stream ended (`Error::Closed`). A `timeout` of
    /// `Duration::ZERO` is a non-blocking poll.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>>;

    /// Stop capturing and release the capture session. Idempotent.
    fn stop(&mut self) -> Result<()>;
}

/// Hardware (or fallback) video encoder (host side).
///
/// `configure` sets up the encoder for one stream; `encode` is synchronous and
/// low-latency (one input frame produces at most one output frame). It accepts
/// the capturer's `NativeSurface` directly (zero-copy GPU path) and must not
/// read pixels back to the CPU in that case.
pub trait VideoEncoder: Send {
    /// Capabilities of this encoder (codecs, input formats, limits).
    fn caps(&self) -> EncoderCaps;

    /// Configure (or reconfigure) the encoder for a stream. Stops any running
    /// session first.
    fn configure(&mut self, config: &EncoderConfig) -> Result<()>;

    /// Encode one captured frame.
    ///
    /// Returns `Ok(Some(encoded))` when a packet is ready, `Ok(None)` when the
    /// encoder absorbed the frame without output (should not happen in
    /// low-latency mode). `force_keyframe` requests an IDR/keyframe for this
    /// frame. `EncodedFrame::frame_id` counts only frames that produced
    /// output and starts at 0; a frame that yields `None` does not consume an id.
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>>;

    /// Change the target bitrate while running, in kbit/s.
    fn set_bitrate(&mut self, kbps: u32) -> Result<()>;

    /// Change the target frame rate while running.
    fn set_fps(&mut self, fps: u32) -> Result<()>;

    /// Flush delayed frames. In low-latency mode there are usually none; the
    /// default implementation does nothing.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Video decoder (client side).
///
/// `decode` takes one encoded access unit (Annex-B for H.264/HEVC) and returns
/// a decoded frame ready for present, usually with a GPU-backed
/// `NativeSurface` for zero-copy display.
pub trait VideoDecoder: Send {
    /// Capabilities of this decoder (codecs, output formats, limits).
    fn caps(&self) -> DecoderCaps;

    /// Configure (or reconfigure) the decoder for a stream.
    fn configure(&mut self, config: &DecoderConfig) -> Result<()>;

    /// Decode one access unit. Returns `Ok(None)` when the decoder buffered the
    /// input without producing a frame (e.g. before the first keyframe).
    fn decode(&mut self, data: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>>;

    /// Flush delayed frames. The default implementation does nothing.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Audio capturer (host side): 48 kHz stereo PCM in 5 or 10 ms chunks.
///
/// Like [`Capturer`], `next_frame` blocks and never busy-polls.
pub trait AudioCapturer: Send {
    /// Capabilities of this audio capturer (backend, sample rate, channels).
    fn caps(&self) -> AudioCaps {
        AudioCaps::unknown()
    }

    /// Start audio capture. Fails with `InvalidState` if already running.
    fn start(&mut self, config: &AudioConfig) -> Result<()>;

    /// Block until one chunk of PCM is available or `timeout` expires.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>>;

    /// Stop capture and release the device. Idempotent.
    fn stop(&mut self) -> Result<()>;
}

/// Audio player (client side): accepts PCM chunks and plays them without
/// underrun-induced blocking on the caller.
pub trait AudioPlayer: Send {
    /// Capabilities of this audio player (backend, sample rate, channels).
    fn caps(&self) -> AudioCaps {
        AudioCaps::unknown()
    }

    /// Open the audio output device with `config`.
    fn start(&mut self, config: &AudioConfig) -> Result<()>;

    /// Queue one PCM chunk for playback. Should not block for long; the
    /// caller (jitter buffer) decides when to drop or repeat audio.
    fn play(&mut self, frame: &AudioFrame) -> Result<()>;

    /// Stop playback, close the device. Idempotent.
    fn stop(&mut self) -> Result<()>;
}

/// Input injector (host side): replays client input events on the host OS.
pub trait InputInjector: Send {
    /// Inject one event. Fails with `PermissionDenied` when the OS blocks
    /// input injection (for example missing macOS Accessibility permission).
    fn inject(&mut self, event: &InputEvent) -> Result<()>;

    /// Inject several events in order. The default calls `inject` for each
    /// event; backends may batch for efficiency.
    fn inject_batch(&mut self, events: &[InputEvent]) -> Result<()> {
        for e in events {
            self.inject(e)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyInjector {
        seen: usize,
    }

    impl InputInjector for DummyInjector {
        fn inject(&mut self, _event: &InputEvent) -> Result<()> {
            self.seen += 1;
            Ok(())
        }
    }

    #[test]
    fn traits_are_object_safe_and_send() {
        fn assert_send<T: ?Sized + Send>() {}
        assert_send::<dyn Capturer>();
        assert_send::<dyn VideoEncoder>();
        assert_send::<dyn VideoDecoder>();
        assert_send::<dyn AudioCapturer>();
        assert_send::<dyn AudioPlayer>();
        assert_send::<dyn InputInjector>();
    }

    #[test]
    fn default_inject_batch() {
        let mut inj = DummyInjector { seen: 0 };
        inj.inject_batch(&[InputEvent::key(0x04, true), InputEvent::key(0x04, false)])
            .unwrap();
        assert_eq!(inj.seen, 2);
    }

    #[test]
    fn default_flush_ok() {
        struct E;
        impl VideoEncoder for E {
            fn caps(&self) -> crate::EncoderCaps {
                crate::EncoderCaps {
                    backend: "test",
                    codecs: vec![crate::Codec::H264],
                    formats: vec![crate::PixelFormat::Bgra8],
                    hardware: false,
                    dynamic_bitrate: false,
                    dynamic_fps: false,
                    forced_keyframes: false,
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 60,
                }
            }
            fn configure(&mut self, _cfg: &crate::EncoderConfig) -> crate::Result<()> {
                Ok(())
            }
            fn encode(
                &mut self,
                _frame: &crate::CapturedFrame,
                _force_keyframe: bool,
            ) -> crate::Result<Option<crate::EncodedFrame>> {
                Ok(None)
            }
            fn set_bitrate(&mut self, _kbps: u32) -> crate::Result<()> {
                Ok(())
            }
            fn set_fps(&mut self, _fps: u32) -> crate::Result<()> {
                Ok(())
            }
        }
        let mut e = E;
        assert!(e.flush().is_ok());
    }
}
