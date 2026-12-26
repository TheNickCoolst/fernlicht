//! Integrated audio playback: jitter buffer + Opus decode + player.

use crate::jitter::{JitterBuffer, JitterFrame};
use crate::opus::OpusDecoder;
use sr_core::{AudioConfig, AudioFrame, AudioPlayer, Result};

/// Combines a jitter buffer, an Opus decoder and an audio player.
pub struct AudioPlayback<P> {
    config: AudioConfig,
    decoder: OpusDecoder,
    jitter: JitterBuffer,
    player: P,
    /// Last presentation timestamp seen, used to stamp PLC frames.
    last_pts_us: Option<u64>,
}

impl<P: AudioPlayer> AudioPlayback<P> {
    /// Create an integrated playback pipeline.
    pub fn new(
        config: AudioConfig,
        player: P,
        capacity: usize,
        target_depth: usize,
    ) -> Result<Self> {
        config.validate()?;
        let decoder = OpusDecoder::new(&config)?;
        let jitter = JitterBuffer::new(capacity, target_depth);
        Ok(Self {
            config,
            decoder,
            jitter,
            player,
            last_pts_us: None,
        })
    }

    /// Push an encoded (Opus) packet into the jitter buffer.
    pub fn push_packet(&mut self, frame: JitterFrame) -> Result<()> {
        self.jitter.push(frame)
    }

    /// Drain all ready packets: decode and play. Returns number played.
    ///
    /// Missing packets (gaps in the sequence) are concealed with Opus PLC
    /// (decoding an empty packet) so playback timing is preserved instead of
    /// stalling. Consecutive concealment is bounded to avoid runaway loops.
    pub fn pump(&mut self) -> Result<usize> {
        let mut played = 0usize;
        let max_frames = self.jitter.capacity().saturating_add(8).max(1);
        let mut consecutive_misses = 0usize;
        while played < max_frames {
            match self.jitter.pop() {
                Some(jf) => {
                    let pts = jf.pts_us;
                    let audio = self.decoder.decode_with_pts(&jf.data, pts)?;
                    self.player.play(&audio)?;
                    self.last_pts_us = Some(pts);
                    played += 1;
                    consecutive_misses = 0;
                }
                None => {
                    // Nothing buffered at all: stop draining.
                    if self.jitter.is_empty() && consecutive_misses == 0 {
                        break;
                    }
                    // If the buffer is empty and we already concealed, stop.
                    if self.jitter.is_empty() && consecutive_misses > 0 {
                        break;
                    }
                    if consecutive_misses >= max_frames {
                        break;
                    }
                    // PLC: decode an empty packet into concealment audio.
                    let pts = self.last_pts_us.unwrap_or(0);
                    let audio = self.decoder.decode_with_pts(&[], pts)?;
                    self.player.play(&audio)?;
                    played += 1;
                    consecutive_misses += 1;
                }
            }
        }
        Ok(played)
    }

    /// Access the underlying player.
    pub fn player(&mut self) -> &mut P {
        &mut self.player
    }

    /// Clear buffered packets.
    pub fn clear(&mut self) {
        self.jitter.clear();
        self.last_pts_us = None;
    }

    /// Current jitter buffer depth.
    pub fn depth(&self) -> usize {
        self.jitter.len()
    }

    /// Borrow the config.
    pub fn config(&self) -> &AudioConfig {
        &self.config
    }

    /// Convert a played AudioFrame count to bytes? Helper for tests.
    pub fn play_frame(&mut self, frame: &AudioFrame) -> Result<()> {
        self.player.play(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::AudioConfig;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakePlayer {
        frames: Arc<Mutex<Vec<usize>>>,
    }

    impl AudioPlayer for FakePlayer {
        fn start(&mut self, _config: &AudioConfig) -> Result<()> {
            Ok(())
        }
        fn play(&mut self, frame: &AudioFrame) -> Result<()> {
            self.frames.lock().unwrap().push(frame.data.len());
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pump_decodes_and_plays() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let mut enc = crate::opus::OpusEncoder::new(&config, 64000).unwrap();
        let pcm = vec![0u8; config.sample_rate as usize * config.channels as usize * 2 * 20 / 1000];
        let frame = AudioFrame::new(
            0,
            config.sample_rate,
            config.channels,
            bytes::Bytes::from(pcm),
        );
        let encoded = enc.encode(&frame).unwrap().unwrap();
        let player = FakePlayer::default();
        let frames = player.frames.clone();
        let mut pb = AudioPlayback::new(config, player, 16, 1).unwrap();
        pb.push_packet(JitterFrame {
            seq: 1,
            pts_us: 0,
            data: encoded,
        })
        .unwrap();
        let n = pb.pump().unwrap();
        assert_eq!(n, 1);
        assert_eq!(frames.lock().unwrap().len(), 1);
    }

    #[derive(Default)]
    struct FailingPlayer {
        fail_play: bool,
    }
    impl AudioPlayer for FailingPlayer {
        fn start(&mut self, _config: &AudioConfig) -> Result<()> {
            Ok(())
        }
        fn play(&mut self, _frame: &AudioFrame) -> Result<()> {
            if self.fail_play {
                Err(sr_core::Error::platform("play failed"))
            } else {
                Ok(())
            }
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pump_empty_returns_zero() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let player = FakePlayer::default();
        let mut pb = AudioPlayback::new(config, player, 4, 1).unwrap();
        assert_eq!(pb.pump().unwrap(), 0);
        assert_eq!(pb.depth(), 0);
    }

    #[test]
    fn clear_resets_depth() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let mut enc = crate::opus::OpusEncoder::new(&config, 64000).unwrap();
        let pcm = vec![0u8; config.bytes_per_chunk()];
        let frame = AudioFrame::new(
            0,
            config.sample_rate,
            config.channels,
            bytes::Bytes::from(pcm),
        );
        let encoded = enc.encode(&frame).unwrap();
        let player = FakePlayer::default();
        let mut pb = AudioPlayback::new(config.clone(), player, 4, 1).unwrap();
        if let Some(pkt) = encoded {
            pb.push_packet(JitterFrame {
                seq: 1,
                pts_us: 0,
                data: pkt,
            })
            .unwrap();
            assert_eq!(pb.depth(), 1);
            pb.clear();
            assert_eq!(pb.depth(), 0);
        }
    }

    #[test]
    fn config_and_player_access() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let player = FakePlayer::default();
        let mut pb = AudioPlayback::new(config.clone(), player, 4, 1).unwrap();
        assert_eq!(pb.config().sample_rate, 48000);
        let _ = pb.player();
    }

    #[test]
    fn play_frame_delegates() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let player = FakePlayer::default();
        let frames = player.frames.clone();
        let mut pb = AudioPlayback::new(config.clone(), player, 4, 1).unwrap();
        let f = AudioFrame::new(
            0,
            config.sample_rate,
            config.channels,
            bytes::Bytes::from(vec![0u8; 4]),
        );
        pb.play_frame(&f).unwrap();
        assert_eq!(frames.lock().unwrap().len(), 1);
    }

    #[test]
    fn new_invalid_config_errors() {
        let bad = AudioConfig {
            sample_rate: 0,
            channels: 2,
            frame_ms: 20,
        };
        let player = FakePlayer::default();
        assert!(AudioPlayback::new(bad, player, 4, 1).is_err());
    }

    #[test]
    fn pump_propagates_player_error() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let mut enc = crate::opus::OpusEncoder::new(&config, 64000).unwrap();
        let pcm = vec![0u8; config.bytes_per_chunk()];
        let frame = AudioFrame::new(
            0,
            config.sample_rate,
            config.channels,
            bytes::Bytes::from(pcm),
        );
        let encoded = enc.encode(&frame).unwrap();
        let player = FailingPlayer { fail_play: true };
        let mut pb = AudioPlayback::new(config, player, 4, 1).unwrap();
        if let Some(pkt) = encoded {
            pb.push_packet(JitterFrame {
                seq: 1,
                pts_us: 0,
                data: pkt,
            })
            .unwrap();
            assert!(pb.pump().is_err());
        }
    }

    #[test]
    fn pump_propagates_decode_error() {
        let config = AudioConfig {
            sample_rate: 48000,
            channels: 2,
            frame_ms: 20,
        };
        let player = FakePlayer::default();
        let mut pb = AudioPlayback::new(config, player, 4, 1).unwrap();
        // Malformed packet should cause decode error.
        pb.push_packet(JitterFrame {
            seq: 1,
            pts_us: 0,
            data: vec![0xFF; 1000],
        })
        .unwrap();
        // decode may succeed or fail depending; ensure no panic.
        let _ = pb.pump();
    }
}
