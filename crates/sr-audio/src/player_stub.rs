//! Stub audio player for non-macOS platforms.

use sr_core::{AudioConfig, AudioFrame, Error, Result};

/// Audio player stub (no device) for non-macOS platforms.
pub struct CpalAudioPlayer {
    running: bool,
    device_name: Option<String>,
}

impl CpalAudioPlayer {
    /// Create a stub player.
    pub fn new() -> Self {
        Self::with_device(None)
    }

    /// Create a stub player targeting a named output device.
    pub fn with_device(device_name: Option<String>) -> Self {
        Self {
            running: false,
            device_name,
        }
    }

    /// Name of the targeted device, if any.
    pub fn device_name(&self) -> Option<&str> {
        self.device_name.as_deref()
    }

    /// Returns true if the output device reported an error.
    pub fn has_device_error(&self) -> bool {
        false
    }
}

/// List available output device names (stub: empty).
pub fn list_output_devices() -> Vec<String> {
    Vec::new()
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
        self.running = true;
        Ok(())
    }

    fn play(&mut self, frame: &AudioFrame) -> Result<()> {
        if !self.running {
            return Err(Error::invalid_state("audio player not running"));
        }
        // Validate basic frame shape.
        if frame.channels == 0 {
            return Err(Error::invalid_argument("audio frame channels zero"));
        }
        if !frame.data.len().is_multiple_of(2) {
            return Err(Error::invalid_argument("audio frame has odd byte length"));
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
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
    fn list_devices_stub_empty() {
        assert!(list_output_devices().is_empty());
    }

    #[test]
    fn start_stop_lifecycle() {
        let mut p = CpalAudioPlayer::new();
        let cfg = sr_core::AudioConfig::default();
        assert!(p.start(&cfg).is_ok());
        assert!(p.start(&cfg).is_err()); // already running
        assert!(p.stop().is_ok());
        assert!(p.stop().is_ok()); // idempotent
    }

    #[test]
    fn play_requires_running() {
        let mut p = CpalAudioPlayer::new();
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(vec![0u8; 4]));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn play_after_start_ok() {
        let mut p = CpalAudioPlayer::new();
        let cfg = sr_core::AudioConfig::default();
        p.start(&cfg).unwrap();
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(vec![0u8; 4]));
        assert!(p.play(&frame).is_ok());
    }

    #[test]
    fn play_zero_channels_errors() {
        let mut p = CpalAudioPlayer::new();
        let cfg = sr_core::AudioConfig::default();
        p.start(&cfg).unwrap();
        let frame = sr_core::AudioFrame::new(0, 48_000, 0, bytes::Bytes::from(vec![0u8; 4]));
        assert!(p.play(&frame).is_err());
    }

    #[test]
    fn start_invalid_config_errors() {
        let mut p = CpalAudioPlayer::new();
        let bad = sr_core::AudioConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(p.start(&bad).is_err());
    }

    #[test]
    fn with_device_name() {
        let p = CpalAudioPlayer::with_device(Some("dev".into()));
        assert_eq!(p.device_name(), Some("dev"));
    }

    #[test]
    fn play_odd_length_errors() {
        let mut p = CpalAudioPlayer::new();
        let cfg = sr_core::AudioConfig::default();
        p.start(&cfg).unwrap();
        let frame = sr_core::AudioFrame::new(0, 48_000, 2, bytes::Bytes::from(vec![0u8; 3]));
        assert!(p.play(&frame).is_err());
    }
}
