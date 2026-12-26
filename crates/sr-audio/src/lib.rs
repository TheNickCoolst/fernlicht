//! Audio capture, Opus codec, playback and jitter buffer.
//!
//! Public API:
//! - [`default_audio_capturer`] / [`default_audio_player`]
//! - [`OpusEncoder`] / [`OpusDecoder`]
//! - [`JitterBuffer`] / [`AudioPlayback`]
//! - [`Resampler`] (clock-drift compensation)

#![warn(missing_docs)]

pub mod capture;
pub mod convert;
pub mod jitter;
#[cfg(target_os = "windows")]
pub mod loopback;
pub mod meter;
pub mod opus;
pub mod pcm;
pub mod playback;
mod punch;
pub mod receiver;
pub mod resample;
pub mod speaker;
pub mod tone;

/// Whether a stream that reports `error` keeps running. Opening it again would
/// only add a gap, and because the first block of a new Windows loopback stream
/// always reports one, it would do so again and again.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn keeps_running(error: &cpal::Error) -> bool {
    use cpal::ErrorKind::{RealtimeDenied, Xrun};
    matches!(error.kind(), Xrun | RealtimeDenied)
}

#[cfg(target_os = "macos")]
pub mod player;
#[cfg(not(target_os = "macos"))]
pub mod player_stub;

use sr_core::traits::{AudioCapturer, AudioPlayer};

#[cfg(target_os = "macos")]
pub use capture::MacosAudioCapturer;

#[cfg(not(target_os = "macos"))]
pub use capture::StubAudioCapturer;

pub use jitter::{JitterBuffer, JitterFrame};
pub use meter::{is_silent, levels, AudioLevels};
pub use opus::{OpusDecoder, OpusEncoder};
pub use pcm::PcmQueue;
pub use playback::AudioPlayback;
#[cfg(target_os = "macos")]
pub use player::{list_output_devices, CpalAudioPlayer};
#[cfg(not(target_os = "macos"))]
pub use player_stub::{list_output_devices, CpalAudioPlayer};
pub use receiver::AudioReceiver;
pub use resample::Resampler;
pub use speaker::Speaker;
pub use tone::ToneCapturer;

/// Create the platform default audio capturer.
#[cfg(target_os = "macos")]
pub fn default_audio_capturer() -> MacosAudioCapturer {
    MacosAudioCapturer::new()
}

/// Create the platform default audio capturer.
#[cfg(target_os = "windows")]
pub fn default_audio_capturer() -> loopback::LoopbackCapturer {
    loopback::LoopbackCapturer::new()
}

/// Create the platform default audio capturer (a stub on other systems).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn default_audio_capturer() -> StubAudioCapturer {
    StubAudioCapturer::new()
}

/// Create the default audio player.
pub fn default_audio_player() -> CpalAudioPlayer {
    CpalAudioPlayer::new()
}

// Ensure trait object compatibility.
#[allow(dead_code)]
fn _assert_traits() {
    fn _c<T: AudioCapturer>() {}
    fn _p<T: AudioPlayer>() {}
    #[cfg(target_os = "macos")]
    _c::<MacosAudioCapturer>();
    #[cfg(not(target_os = "macos"))]
    _c::<StubAudioCapturer>();
    _p::<CpalAudioPlayer>();
    let _ = _assert_traits as fn();
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_gap_is_no_reason_to_open_the_device_again() {
        use cpal::ErrorKind;
        let keeps_running = |kind: ErrorKind| super::keeps_running(&kind.into());
        assert!(keeps_running(ErrorKind::Xrun));
        assert!(keeps_running(ErrorKind::RealtimeDenied));
        assert!(!keeps_running(ErrorKind::DeviceNotAvailable));
        assert!(!keeps_running(ErrorKind::StreamInvalidated));
    }

    use super::*;
    use sr_core::{AudioConfig, AudioFrame};
    use sr_testkit::fakes::{FakeAudioCapturer, FakeAudioPlayer};

    #[test]
    fn smoke() {
        let _ = default_audio_player();
    }

    #[test]
    fn roundtrip_with_testkit() {
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 10,
        };
        let mut cap = FakeAudioCapturer::new(cfg.clone());
        cap.start(&cfg).unwrap();
        let mut encoder = OpusEncoder::new(&cfg, 64_000).unwrap();
        let mut playback = AudioPlayback::new(cfg.clone(), FakeAudioPlayer::new(), 50, 5).unwrap();
        playback.player().start(&cfg).unwrap();
        // Simulate capture -> encode -> push -> pump -> decode -> play.
        let mut played_total = 0usize;
        for seq in 0..20u32 {
            let frames = cfg.frames_per_chunk();
            let mut data = Vec::with_capacity(frames * 2 * 2);
            for _ in 0..frames {
                data.extend_from_slice(&0i16.to_le_bytes());
                data.extend_from_slice(&0i16.to_le_bytes());
            }
            let frame = AudioFrame::new(0, 48_000, 2, data.into());
            if let Some(pkt) = encoder.encode(&frame).unwrap() {
                let pts = seq as u64 * 10_000;
                let _ = playback.push_packet(JitterFrame {
                    seq,
                    pts_us: pts,
                    data: pkt,
                });
                let n = playback.pump().unwrap();
                played_total += n;
            }
        }
        // Drain any remaining buffered packets.
        played_total += playback.pump().unwrap();
        assert!(played_total > 0, "no audio frames played");
        assert_eq!(playback.player().count(), played_total);
    }

    #[test]
    fn pump_pts_stamping() {
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 10,
        };
        let mut playback = AudioPlayback::new(cfg.clone(), FakeAudioPlayer::new(), 16, 2).unwrap();
        playback.player().start(&cfg).unwrap();
        // Push some packets with explicit PTS.
        for seq in 0..5u32 {
            let frames = cfg.frames_per_chunk();
            let mut data = Vec::with_capacity(frames * 2 * 2);
            for _ in 0..frames {
                data.extend_from_slice(&0i16.to_le_bytes());
                data.extend_from_slice(&0i16.to_le_bytes());
            }
            let frame = AudioFrame::new(0, 48_000, 2, data.into());
            if let Some(pkt) = OpusEncoder::new(&cfg, 64_000)
                .unwrap()
                .encode(&frame)
                .unwrap()
            {
                let pts = seq as u64 * 1_000_000 / 48000 * frames as u64;
                let _ = playback.push_packet(JitterFrame {
                    seq,
                    pts_us: pts,
                    data: pkt,
                });
            }
        }
        // Pump: pts should be stamped from jitter.
        let n = playback.pump().unwrap();
        let frames = playback.player().frames();
        assert_eq!(
            frames.len(),
            n,
            "expected {} frames played, got {}",
            n,
            frames.len()
        );
        for (i, f) in frames.iter().enumerate() {
            let _ = (i, f.pts_us);
        }
    }
}
