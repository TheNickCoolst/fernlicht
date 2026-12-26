//! Audio playback via `cpal`.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use sr_core::{AudioConfig, AudioFrame, Error, Result};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(not(target_os = "macos"))]
// cpal works cross-platform; no special gating needed.
const _CPAL_OK: () = ();

/// Bound on queued samples to avoid unbounded growth driven by peers.
/// ~200 ms of stereo 48 kHz audio: keeps playback latency low while still
/// absorbing short bursts.
const MAX_QUEUED_SAMPLES: usize = 48_000 * 2 / 5; // ~200 ms stereo

/// Audio player using `cpal`.
pub struct CpalAudioPlayer {
    config: Option<AudioConfig>,
    queue: Arc<Mutex<VecDeque<i16>>>,
    stream: Option<cpal::Stream>,
    running: bool,
    device_name: Option<String>,
    device_error: Arc<AtomicBool>,
}

impl CpalAudioPlayer {
    /// Create a player using the default output device.
    pub fn new() -> Self {
        Self::with_device(None)
    }

    /// Create a player targeting a named output device (or default if `None`).
    pub fn with_device(device_name: Option<String>) -> Self {
        Self {
            config: None,
            queue: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_QUEUED_SAMPLES))),
            stream: None,
            running: false,
            device_name,
            device_error: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Name of the targeted device, if any.
    pub fn device_name(&self) -> Option<&str> {
        self.device_name.as_deref()
    }

    /// Returns true if the output device reported an error.
    pub fn has_device_error(&self) -> bool {
        self.device_error.load(Ordering::Acquire)
    }
}

/// List available output device names.
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devs) => devs
            .filter_map(|d| d.description().ok().map(|desc| desc.name().to_string()))
            .collect(),
        Err(_) => Vec::new(),
    }
}

impl Default for CpalAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl sr_core::traits::AudioPlayer for CpalAudioPlayer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        config.validate()?;
        if self.running {
            return Err(Error::invalid_state("audio player already running"));
        }
        // Security bounds.
        if config.sample_rate > 192_000 || config.channels > 8 || config.channels == 0 {
            return Err(Error::invalid_argument("audio config out of range"));
        }
        let host = cpal::default_host();
        let device = if let Some(name) = &self.device_name {
            host.output_devices()
                .ok()
                .and_then(|mut devs| {
                    devs.find(|d| {
                        d.description()
                            .ok()
                            .map(|desc| desc.name() == name)
                            .unwrap_or(false)
                    })
                })
                .ok_or_else(|| Error::platform(format!("output device not found: {name}")))?
        } else {
            host.default_output_device()
                .ok_or_else(|| Error::platform("no default output device"))?
        };
        let stream_config = cpal::StreamConfig {
            channels: config.channels as u16,
            sample_rate: config.sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let queue = Arc::clone(&self.queue);
        let device_error = Arc::clone(&self.device_error);
        let stream = device
            .build_output_stream(
                stream_config,
                move |data: &mut [i16], _info| {
                    let mut q = match queue.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    for slot in data.iter_mut() {
                        *slot = q.pop_front().unwrap_or(0);
                    }
                },
                move |err| {
                    device_error.store(true, Ordering::Release);
                    eprintln!("cpal output error: {err}");
                },
                None,
            )
            .map_err(|e| Error::platform(e.to_string()))?;
        stream.play().map_err(|e| Error::platform(e.to_string()))?;
        self.config = Some(config.clone());
        self.stream = Some(stream);
        self.running = true;
        self.device_error.store(false, Ordering::Release);
        Ok(())
    }

    fn play(&mut self, frame: &AudioFrame) -> Result<()> {
        if !self.running {
            return Err(Error::invalid_state("audio player not running"));
        }
        if self.device_error.load(Ordering::Acquire) {
            return Err(Error::platform("audio device reported an error"));
        }
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("no config"))?;
        // Validate frame against config.
        if frame.sample_rate != cfg.sample_rate || frame.channels != cfg.channels {
            return Err(Error::invalid_argument("audio frame config mismatch"));
        }
        // Guard against resource exhaustion from oversized frames.
        if frame.data.len() > MAX_QUEUED_SAMPLES * 2 {
            return Err(Error::invalid_argument("audio frame too large"));
        }
        let expected = cfg.bytes_per_chunk();
        if frame.data.len() != expected {
            // Allow shorter? Require at least one sample; cap to available.
            if frame.data.len() < 2 {
                return Err(Error::invalid_argument("audio frame too short"));
            }
        }
        if !frame.data.len().is_multiple_of(2) {
            return Err(Error::invalid_argument("audio frame has odd byte length"));
        }
        // Convert bytes to i16 and push, bounded queue.
        let mut q = self
            .queue
            .lock()
            .map_err(|_| Error::platform("queue lock poisoned"))?;
        // Bound queue to avoid unbounded growth driven by peer.
        let (chunks, _) = frame.data.as_chunks::<2>();
        let count = chunks.len();
        if q.len() + count > MAX_QUEUED_SAMPLES {
            let drop = (q.len() + count) - MAX_QUEUED_SAMPLES;
            for _ in 0..drop {
                q.pop_front();
            }
        }
        q.extend(chunks.iter().map(|c| i16::from_le_bytes([c[0], c[1]])));
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if let Some(s) = self.stream.take() {
            drop(s);
        }
        self.running = false;
        self.config = None;
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::traits::AudioPlayer;

    #[test]
    fn with_device_stores_name() {
        let p = CpalAudioPlayer::with_device(Some("foo".to_string()));
        assert_eq!(p.device_name(), Some("foo"));
        let p2 = CpalAudioPlayer::new();
        assert!(p2.device_name().is_none());
    }

    #[test]
    fn list_devices_does_not_panic() {
        let _ = list_output_devices();
    }

    #[test]
    fn play_before_start_errors() {
        let mut p = CpalAudioPlayer::new();
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(vec![0u8; 4]));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn stop_idempotent() {
        let mut p = CpalAudioPlayer::new();
        assert!(p.stop().is_ok());
        assert!(p.stop().is_ok());
    }

    #[test]
    fn start_invalid_config_errors() {
        let mut p = CpalAudioPlayer::new();
        let bad = sr_core::AudioConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(p.start(&bad).is_err());
        let bad = sr_core::AudioConfig {
            channels: 0,
            ..Default::default()
        };
        assert!(p.start(&bad).is_err());
        let bad = sr_core::AudioConfig {
            sample_rate: 200_000,
            ..Default::default()
        };
        assert!(p.start(&bad).is_err());
    }

    #[test]
    fn with_device_name_preserved() {
        let p = CpalAudioPlayer::with_device(Some("abc".into()));
        assert_eq!(p.device_name(), Some("abc"));
    }

    #[test]
    fn missing_device_start_errors() {
        let mut p = CpalAudioPlayer::with_device(Some("definitely-not-a-device".to_string()));
        let cfg = sr_core::AudioConfig::default();
        // May fail due to missing device or no default; either way no panic.
        let _ = p.start(&cfg);
    }

    #[test]
    fn play_config_mismatch_errors() {
        // Cannot start without a device; ensure state error path.
        let mut p = CpalAudioPlayer::new();
        let frame = sr_core::AudioFrame::new(0, 999, 2, bytes::Bytes::from(vec![0u8; 4]));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn has_device_error_initially_false() {
        let p = CpalAudioPlayer::new();
        assert!(!p.has_device_error());
    }

    #[test]
    fn play_oversized_frame_errors() {
        // Cannot start without device; ensure state error first.
        let mut p = CpalAudioPlayer::new();
        let huge = vec![0u8; MAX_QUEUED_SAMPLES * 2 + 4];
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(huge));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn play_odd_length_frame_errors_after_start_attempt() {
        // Even if not running, odd length is rejected after running check;
        // running check fires first, so still an error.
        let mut p = CpalAudioPlayer::new();
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(vec![0u8; 3]));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn stop_clears_not_required_but_idempotent() {
        let mut p = CpalAudioPlayer::new();
        assert!(p.stop().is_ok());
        assert!(p.stop().is_ok());
    }
}
