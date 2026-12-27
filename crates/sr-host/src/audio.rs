//! Host audio path: `sr-audio` capture -> Opus encode -> `sr-transport`.
//!
//! One dedicated thread blocks in [`AudioCapturer::next_frame`] with a short
//! timeout (so shutdown is bounded and there is no busy loop), encodes the PCM
//! chunks to Opus with [`sr_audio::OpusEncoder`], several for one packet where
//! data is precious, and sends that through the [`SharedTransport`]. Static/DTX
//! frames produce no packet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use sr_audio::OpusEncoder;
use sr_core::{AudioCapturer, AudioConfig, AudioFrame, Error, Result};

use crate::stats::Stats;
use crate::transport::SharedTransport;

/// How long the audio thread waits for a frame before checking shutdown.
pub const AUDIO_POLL_MS: u64 = 100;

/// Handle to the audio thread. Dropping or calling [`AudioHandle::stop`]
/// signals shutdown and joins (bounded by [`AUDIO_POLL_MS`]).
pub struct AudioHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AudioHandle {
    /// Stop the audio thread and wait for it.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            if join.join().is_err() {
                log::error!("audio thread panicked");
            }
        }
    }
}

impl Drop for AudioHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Start the capturer on the calling thread (so device errors surface
/// immediately), then spawn the encode/send thread.
pub fn spawn_audio(
    mut capturer: Box<dyn AudioCapturer>,
    encoder: OpusEncoder,
    shared: SharedTransport,
    cfg: AudioConfig,
    stats: Arc<Stats>,
) -> Result<AudioHandle> {
    capturer.start(&cfg)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let join = std::thread::Builder::new()
        .name("sr-audio".to_string())
        .spawn(move || {
            run_audio_loop(capturer, encoder, shared, cfg, &stats, &stop_thread);
        })
        .map_err(Error::Io)?;
    Ok(AudioHandle {
        stop,
        join: Some(join),
    })
}

/// Audio loop for an already-started capturer: capture, encode, send.
/// Returns when `stop` is set, the capturer fails or the stream ends.
pub fn run_audio_loop(
    mut capturer: Box<dyn AudioCapturer>,
    mut encoder: OpusEncoder,
    shared: SharedTransport,
    cfg: AudioConfig,
    stats: &Stats,
    stop: &AtomicBool,
) {
    let timeout = Duration::from_millis(AUDIO_POLL_MS);
    let mut seq: u32 = 0;
    let most_kbps = encoder.bitrate_bps() as u32 / 1000;
    let mut kbps = most_kbps;
    let chunk = cfg.bytes_per_chunk();
    // What the next packet will hold, and when that was heard.
    let (mut pcm, mut pts_us) = (Vec::new(), 0);
    while !stop.load(Ordering::Acquire) {
        let frame = match capturer.next_frame(timeout) {
            Ok(Some(f)) => f,
            Ok(None) | Err(Error::Timeout) => {
                // Nothing plays any more. The little that is left would only be in
                // front of what comes next.
                pcm.clear();
                continue;
            }
            Err(e) => {
                log::warn!("audio capture stopped: {e}");
                break;
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if frame.sample_rate != cfg.sample_rate
            || frame.channels != cfg.channels
            || frame.data.len() < chunk
        {
            log::debug!(
                "audio frame format mismatch: {} Hz {} ch, {} bytes (want {} Hz {} ch, {chunk})",
                frame.sample_rate,
                frame.channels,
                frame.data.len(),
                cfg.sample_rate,
                cfg.channels
            );
            continue;
        }
        if pcm.is_empty() {
            pts_us = frame.pts_us;
            let ms = shared.sound_ms().max(cfg.frame_ms);
            if ms != encoder.frame_ms() {
                if let Err(e) = encoder.set_frame_ms(ms) {
                    log::debug!("sound stays at {} ms: {e}", encoder.frame_ms());
                }
            }
        }
        pcm.extend_from_slice(&frame.data[..chunk]);
        if pcm.len() < chunk * usize::from(encoder.frame_ms() / cfg.frame_ms) {
            continue;
        }
        let whole = std::mem::take(&mut pcm).into();
        let whole = AudioFrame::new(pts_us, cfg.sample_rate, cfg.channels, whole);
        let now = shared.sound_kbps(most_kbps);
        if now != kbps {
            kbps = now;
            encoder.set_bitrate(kbps as i32 * 1000);
        }
        let bytes = match encoder.encode(&whole) {
            Ok(Some(data)) if !data.is_empty() => data,
            Ok(_) => continue, // DTX / silence
            Err(e) => {
                log::debug!("audio encode failed: {e}");
                continue;
            }
        };
        match shared.send_audio(seq, pts_us, &bytes) {
            Ok(()) => {
                seq = seq.wrapping_add(1);
                stats.record_audio_packet(bytes.len() as u32);
            }
            Err(e) => {
                log::debug!("audio send failed: {e}");
            }
        }
    }
    let _ = capturer.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_drop_is_idempotent() {
        let h = AudioHandle {
            stop: Arc::new(AtomicBool::new(false)),
            join: None,
        };
        h.stop();
    }
}
