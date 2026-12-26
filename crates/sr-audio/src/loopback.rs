//! Windows: capture what the default playback device plays (WASAPI loopback).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use sr_core::traits::AudioCapturer;
use sr_core::{AudioConfig, AudioFrame, Error, Result};

use crate::convert::StereoConverter;

/// Samples kept for a reader that is late (100 ms).
const MAX_QUEUED: usize = 9600;
/// Pause between attempts to open the device again.
const REOPEN_DELAY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Shared {
    samples: Mutex<VecDeque<i16>>,
    ready: Condvar,
    failed: AtomicBool,
}

/// Captures the sound of the whole system. Follows the default device: when
/// it changes or disappears the capture starts again on the new one.
#[derive(Default)]
pub struct LoopbackCapturer {
    shared: Arc<Shared>,
    stream: Option<cpal::Stream>,
    config: Option<AudioConfig>,
    chunks: u64,
    opened: Option<Instant>,
}

impl LoopbackCapturer {
    /// Create a stopped capturer.
    pub fn new() -> LoopbackCapturer {
        LoopbackCapturer::default()
    }

    fn open(&mut self) -> Result<()> {
        self.stream = None;
        self.opened = Some(Instant::now());
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| {
                Error::platform(
                    "this PC has no playback device. A virtual one (for example VB-CABLE) \
                     is enough",
                )
            })?;
        let platform = |e: cpal::Error| Error::platform(e.to_string());
        let format = device.default_output_config().map_err(platform)?;
        let mut converter = StereoConverter::new(format.sample_rate(), format.channels());
        let shared = Arc::clone(&self.shared);
        let failure = Arc::clone(&self.shared);
        let mut pcm = Vec::new();
        shared.failed.store(false, Ordering::Release);
        // An input stream on a playback device is a loopback stream. The
        // engine mixes in float, so that is the format it offers.
        let stream = device
            .build_input_stream(
                format.config(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    pcm.clear();
                    converter.push(data, &mut pcm);
                    let mut q = shared.samples.lock().unwrap_or_else(|e| e.into_inner());
                    q.extend(&pcm);
                    let excess = q.len().saturating_sub(MAX_QUEUED);
                    q.drain(..excess);
                    shared.ready.notify_one();
                },
                move |e| {
                    if crate::keeps_running(&e) {
                        return log::debug!("sound capture: {e}");
                    }
                    log::warn!("sound capture: {e}");
                    failure.failed.store(true, Ordering::Release);
                    failure.ready.notify_one();
                },
                None,
            )
            .map_err(platform)?;
        stream.play().map_err(platform)?;
        self.stream = Some(stream);
        Ok(())
    }
}

impl AudioCapturer for LoopbackCapturer {
    fn start(&mut self, config: &AudioConfig) -> Result<()> {
        config.validate()?;
        if self.config.is_some() {
            return Err(Error::invalid_state("audio capturer already running"));
        }
        if config.sample_rate != sr_core::AUDIO_SAMPLE_RATE || config.channels != 2 {
            return Err(Error::unsupported("sound other than 48 kHz stereo"));
        }
        self.open()?;
        self.config = Some(config.clone());
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        let Some(config) = self.config.clone() else {
            return Err(Error::invalid_state("audio capturer not running"));
        };
        if (self.stream.is_none() || self.shared.failed.load(Ordering::Acquire))
            && self.opened.is_none_or(|t| t.elapsed() >= REOPEN_DELAY)
        {
            if let Err(e) = self.open() {
                log::debug!("sound capture: {e}");
            }
        }
        let wanted = config.frames_per_chunk() * 2;
        let q = self
            .shared
            .samples
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // While nothing plays there is no data at all, not even silence.
        let (mut q, _) = self
            .shared
            .ready
            .wait_timeout_while(q, timeout, |q| q.len() < wanted)
            .unwrap_or_else(|e| e.into_inner());
        if q.len() < wanted {
            return Ok(None);
        }
        let bytes: Vec<u8> = q.drain(..wanted).flat_map(i16::to_le_bytes).collect();
        let pts_us = self.chunks * u64::from(config.frame_ms) * 1000;
        self.chunks += 1;
        Ok(Some(AudioFrame::new(
            pts_us,
            config.sample_rate,
            config.channels,
            bytes.into(),
        )))
    }

    fn stop(&mut self) -> Result<()> {
        self.stream = None;
        self.config = None;
        self.shared
            .samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(())
    }
}
