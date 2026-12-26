//! Audio capture.

#[cfg(target_os = "macos")]
use screencapturekit::stream::delegate_trait::SCStreamDelegateTrait;
use sr_core::{AudioConfig, AudioFrame, Error, Result};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "macos")]
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[cfg(target_os = "macos")]
use screencapturekit::prelude::*;
#[cfg(target_os = "macos")]
use std::collections::VecDeque;

/// macOS audio capturer (ScreenCaptureKit audio stream).
#[cfg(target_os = "macos")]
pub struct MacosAudioCapturer {
    running: bool,
    stopped: Arc<AtomicBool>,
    stream_error: Arc<Mutex<Option<String>>>,
    queue: Arc<Mutex<VecDeque<AudioFrame>>>,
    cond: Arc<Condvar>,
    accumulator: Arc<Mutex<Vec<i16>>>,
    frame_counter: Arc<AtomicU64>,
    stream: Option<SCStream>,
}

#[cfg(target_os = "macos")]
struct AudioHandler {
    config: AudioConfig,
    queue: Arc<Mutex<VecDeque<AudioFrame>>>,
    cond: Arc<Condvar>,
    accumulator: Arc<Mutex<Vec<i16>>>,
    frame_counter: Arc<AtomicU64>,
}

#[cfg(target_os = "macos")]
impl SCStreamOutputTrait for AudioHandler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, of_type: SCStreamOutputType) {
        if of_type != SCStreamOutputType::Audio {
            return;
        }
        if let Some(pcm) = convert_to_pcm(&sample, &self.config) {
            let chunk_samples = self.config.frames_per_chunk() * self.config.channels as usize;
            if chunk_samples == 0 {
                return;
            }
            let mut pending: Vec<Vec<i16>> = Vec::new();
            {
                let mut acc = match self.accumulator.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                acc.extend_from_slice(&pcm);
                while acc.len() >= chunk_samples {
                    pending.push(acc.drain(..chunk_samples).collect());
                }
            }
            if pending.is_empty() {
                return;
            }
            let mut q = match self.queue.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let frames_per_chunk = self.config.frames_per_chunk() as u64;
            for chunk in pending {
                let mut bytes = Vec::with_capacity(chunk.len() * 2);
                for s in &chunk {
                    bytes.extend_from_slice(&s.to_le_bytes());
                }
                let frame_idx = self.frame_counter.fetch_add(1, Ordering::Relaxed);
                let pts_us = frame_idx.saturating_mul(frames_per_chunk) * 1_000_000
                    / self.config.sample_rate as u64;
                let frame = AudioFrame::new(
                    pts_us,
                    self.config.sample_rate,
                    self.config.channels,
                    bytes::Bytes::from(bytes),
                );
                if q.len() >= 4 {
                    q.pop_front();
                }
                q.push_back(frame);
            }
            self.cond.notify_one();
        }
    }
}

#[cfg(target_os = "macos")]
impl MacosAudioCapturer {
    /// Create a new capturer.
    pub fn new() -> Self {
        Self {
            running: false,
            stopped: Arc::new(AtomicBool::new(false)),
            stream_error: Arc::new(Mutex::new(None)),
            queue: Arc::new(Mutex::new(VecDeque::with_capacity(4))),
            cond: Arc::new(Condvar::new()),
            accumulator: Arc::new(Mutex::new(Vec::with_capacity(4096))),
            frame_counter: Arc::new(AtomicU64::new(0)),
            stream: None,
        }
    }
}

#[cfg(target_os = "macos")]
struct CaptureDelegate {
    stopped: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    cond: Arc<Condvar>,
}

#[cfg(target_os = "macos")]
impl SCStreamDelegateTrait for CaptureDelegate {
    fn did_stop_with_error(&self, error: screencapturekit::error::SCError) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut g) = self.error.lock() {
            *g = Some(error.to_string());
        }
        self.cond.notify_all();
    }
}

#[cfg(target_os = "macos")]
impl Default for MacosAudioCapturer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
impl sr_core::traits::AudioCapturer for MacosAudioCapturer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        config.validate()?;
        if self.running {
            return Err(Error::invalid_state("audio capturer already running"));
        }
        self.stopped.store(false, Ordering::Release);
        if let Ok(mut g) = self.stream_error.lock() {
            *g = None;
        }
        let content = SCShareableContent::get().map_err(|e| Error::platform(e.to_string()))?;
        let display = content
            .displays()
            .into_iter()
            .next()
            .ok_or_else(|| Error::platform("no display available"))?;

        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&[])
            .build()
            .map_err(|e| Error::platform(e.to_string()))?;

        let sc_config = SCStreamConfiguration::new()
            .with_width(2)
            .with_height(2)
            .with_captures_audio(true)
            .with_sample_rate(config.sample_rate as i32)
            .with_channel_count(config.channels as i32)
            .with_excludes_current_process_audio(true);

        let handler = AudioHandler {
            config: config.clone(),
            queue: Arc::clone(&self.queue),
            cond: Arc::clone(&self.cond),
            accumulator: Arc::clone(&self.accumulator),
            frame_counter: Arc::clone(&self.frame_counter),
        };

        let delegate = CaptureDelegate {
            stopped: Arc::clone(&self.stopped),
            error: Arc::clone(&self.stream_error),
            cond: Arc::clone(&self.cond),
        };
        let mut stream = SCStream::new_with_delegate(&filter, &sc_config, delegate)
            .map_err(|e| Error::platform(e.to_string()))?;
        stream
            .add_output_handler(handler, SCStreamOutputType::Audio)
            .map_err(|e| Error::platform(e.to_string()))?;
        stream
            .start_capture()
            .map_err(|e| Error::platform(e.to_string()))?;

        self.stream = Some(stream);
        self.running = true;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        if !self.running {
            return Err(Error::invalid_state("audio capturer not running"));
        }
        if self.stopped.load(Ordering::Acquire) {
            let msg = self
                .stream_error
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "audio capture stopped".to_string());
            return Err(Error::platform(msg));
        }
        let mut q = match self.queue.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if q.is_empty() {
            let res = self.cond.wait_timeout(q, timeout);
            match res {
                Ok((guard, wt)) => {
                    q = guard;
                    if self.stopped.load(Ordering::Acquire) {
                        let msg = self
                            .stream_error
                            .lock()
                            .ok()
                            .and_then(|g| g.clone())
                            .unwrap_or_else(|| "audio capture stopped".to_string());
                        return Err(Error::platform(msg));
                    }
                    if wt.timed_out() && q.is_empty() {
                        return Ok(None);
                    }
                }
                Err(_) => return Err(Error::platform("condvar poisoned")),
            }
        }
        Ok(q.pop_front())
    }

    fn stop(&mut self) -> Result<()> {
        if let Some(stream) = self.stream.take() {
            let _ = stream.stop_capture();
        }
        self.stopped.store(true, Ordering::Release);
        self.running = false;
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
        if let Ok(mut a) = self.accumulator.lock() {
            a.clear();
        }
        self.frame_counter.store(0, Ordering::Relaxed);
        self.cond.notify_all();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn convert_to_pcm(sample: &CMSampleBuffer, config: &AudioConfig) -> Option<Vec<i16>> {
    let fmt = sample.format_description()?;
    if !fmt.is_audio() {
        return None;
    }
    let num_samples = sample.num_samples() as usize;
    if num_samples == 0 {
        return None;
    }
    // Guard against unbounded allocations from malformed/huge buffers.
    if num_samples > 16384 {
        return None;
    }
    let channels = config.channels as usize;
    if channels == 0 {
        return None;
    }
    let bits = fmt.audio_bits_per_channel().unwrap_or(0) as usize;
    let is_float = fmt.audio_is_float();
    let big_endian = fmt.audio_is_big_endian();
    let bytes_per_sample = if bits == 0 { 0 } else { bits / 8 };
    if bytes_per_sample == 0 {
        return None;
    }
    let abl = sample.audio_buffer_list().ok()?;
    let planar = abl.num_buffers() >= channels && channels > 1;

    let mut pcm = vec![0i16; num_samples * channels];

    for frame_idx in 0..num_samples {
        for ch in 0..channels {
            let buf = if planar { abl.get(ch)? } else { abl.get(0)? };
            let data = buf.data();
            let src_idx = if planar {
                frame_idx * bytes_per_sample
            } else {
                (frame_idx * channels + ch) * bytes_per_sample
            };
            if src_idx + bytes_per_sample > data.len() {
                return None;
            }
            let bytes = &data[src_idx..src_idx + bytes_per_sample];
            let value: i16 = if is_float && bits == 32 {
                let raw = if big_endian {
                    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                } else {
                    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                };
                let f = f32::from_bits(raw);
                (f * 32767.0).clamp(-32768.0, 32767.0) as i16
            } else if !is_float && bits == 16 {
                if big_endian {
                    i16::from_be_bytes([bytes[0], bytes[1]])
                } else {
                    i16::from_le_bytes([bytes[0], bytes[1]])
                }
            } else {
                return None;
            };
            pcm[frame_idx * channels + ch] = value;
        }
    }

    let _ = config;
    Some(pcm)
}

/// Stub audio capturer for non-macOS platforms.
#[cfg(not(target_os = "macos"))]
pub struct StubAudioCapturer {
    running: bool,
}

#[cfg(not(target_os = "macos"))]
impl StubAudioCapturer {
    /// Create a new stub capturer.
    pub fn new() -> Self {
        Self { running: false }
    }
}

#[cfg(not(target_os = "macos"))]
impl Default for StubAudioCapturer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_os = "macos"))]
impl sr_core::traits::AudioCapturer for StubAudioCapturer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        config.validate()?;
        if self.running {
            return Err(Error::invalid_state("audio capturer already running"));
        }
        self.running = true;
        let _ = config;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        if !self.running {
            return Err(Error::invalid_state("audio capturer not running"));
        }
        if !timeout.is_zero() {
            std::thread::sleep(timeout);
        }
        Ok(None)
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        Ok(())
    }
}

#[cfg(test)]
#[cfg(not(target_os = "macos"))]
mod tests {
    use super::*;
    use sr_core::traits::AudioCapturer;
    use sr_core::AudioConfig;
    use std::time::Duration;

    #[test]
    fn stub_lifecycle() {
        let mut c = StubAudioCapturer::new();
        let cfg = AudioConfig::default();
        assert!(c.start(&cfg).is_ok());
        assert!(c.start(&cfg).is_err());
        assert!(c.next_frame(Duration::from_millis(1)).unwrap().is_none());
        assert!(c.stop().is_ok());
        assert!(c.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn stub_invalid_config() {
        let mut c = StubAudioCapturer::new();
        let bad = AudioConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(c.start(&bad).is_err());
    }

    #[test]
    fn stub_default() {
        let c = StubAudioCapturer::default();
        let _ = c;
    }

    #[test]
    fn stub_next_frame_blocks_for_timeout_when_idle() {
        // Proves the capturer does not busy-poll: next_frame with a timeout
        // must actually wait (not spin) and return None on expiry.
        let mut c = StubAudioCapturer::new();
        let cfg = AudioConfig::default();
        c.start(&cfg).unwrap();
        let t0 = std::time::Instant::now();
        let r = c.next_frame(std::time::Duration::from_millis(50));
        let elapsed = t0.elapsed();
        assert!(r.unwrap().is_none());
        assert!(elapsed >= std::time::Duration::from_millis(40));
        c.stop().unwrap();
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod macos_tests {
    use super::*;
    use sr_core::traits::AudioCapturer;
    use sr_core::AudioConfig;
    use std::time::Duration;

    #[test]
    #[ignore = "requires display/audio permissions"]
    fn macos_capturer_constructs() {
        let c = MacosAudioCapturer::new();
        let _ = c;
    }

    #[test]
    fn macos_next_frame_before_start_errors() {
        let mut c = MacosAudioCapturer::new();
        assert!(c.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn macos_stop_idempotent() {
        let mut c = MacosAudioCapturer::new();
        assert!(c.stop().is_ok());
        assert!(c.stop().is_ok());
    }

    #[test]
    fn macos_start_invalid_config_errors() {
        let mut c = MacosAudioCapturer::new();
        let bad = AudioConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(c.start(&bad).is_err());
    }

    #[test]
    fn macos_default_constructs() {
        let c = MacosAudioCapturer::default();
        let _ = c;
    }
}
