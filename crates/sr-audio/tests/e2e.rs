use std::time::Duration;

use bytes::Bytes;
use sr_audio::{JitterBuffer, JitterFrame, OpusDecoder, OpusEncoder};
use sr_core::{AudioConfig, AudioFrame, AudioPlayer};

#[derive(Default)]
struct FakePlayer {
    frames: Vec<AudioFrame>,
}

impl AudioPlayer for FakePlayer {
    fn start(&mut self, _config: &AudioConfig) -> sr_core::Result<()> {
        Ok(())
    }
    fn play(&mut self, frame: &AudioFrame) -> sr_core::Result<()> {
        self.frames.push(frame.clone());
        Ok(())
    }
    fn stop(&mut self) -> sr_core::Result<()> {
        Ok(())
    }
}

#[test]
fn audio_pipeline_roundtrip() {
    let config = AudioConfig::default();
    config.validate().unwrap();

    let mut encoder = OpusEncoder::new(&config, 64_000).unwrap();
    let mut decoder = OpusDecoder::new(&config).unwrap();
    let mut jitter = JitterBuffer::new(50, 5);
    let mut player = FakePlayer::default();
    player.start(&config).unwrap();

    let fpc = config.frames_per_chunk();
    let channels = config.channels as usize;

    for i in 0u32..20 {
        // Generate a sine-wave PCM chunk.
        let mut pcm = Vec::with_capacity(fpc * channels);
        for n in 0..fpc {
            let t = (i as f64 * fpc as f64 + n as f64) / 48_000.0;
            let v = (t * 440.0 * 2.0 * std::f64::consts::PI).sin();
            let s = (v * 16000.0) as i16;
            for _ in 0..channels {
                pcm.push(s);
            }
        }
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(
            i as u64 * config.frame_ms as u64 * 1000,
            48_000,
            2,
            Bytes::from(bytes),
        );

        if let Some(pkt) = encoder.encode(&frame).unwrap() {
            let jf = JitterFrame {
                seq: i,
                pts_us: frame.pts_us,
                data: pkt,
            };
            jitter.push(jf).unwrap();
        }

        if let Some(jf) = jitter.pop() {
            let audio = decoder.decode(&jf.data).unwrap();
            assert_eq!(audio.data.len(), config.bytes_per_chunk());
            player.play(&audio).unwrap();
        }
    }

    player.stop().unwrap();
    assert!(!player.frames.is_empty());
    let _ = Duration::from_millis(1);
}

#[test]
fn audio_playback_streaming_sim() {
    // Simulates host->client streaming with AudioPlayback (jitter+decode+player).
    let config = AudioConfig::default();
    let mut encoder = OpusEncoder::new(&config, 64_000).unwrap();
    let player = FakePlayer::default();
    let mut playback = sr_audio::AudioPlayback::new(config.clone(), player, 20, 2).unwrap();

    let fpc = config.frames_per_chunk();
    let channels = config.channels as usize;
    let mut sent = 0u32;
    for seq in 0u32..100 {
        let mut pcm = Vec::with_capacity(fpc * channels);
        for n in 0..fpc {
            let t = (seq as f64 * fpc as f64 + n as f64) / 48_000.0;
            let v = (t * 440.0 * 2.0 * std::f64::consts::PI).sin();
            let s = (v * 12000.0) as i16;
            for _ in 0..channels {
                pcm.push(s);
            }
        }
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(seq as u64 * 10_000, 48_000, 2, Bytes::from(bytes));
        if let Some(packet) = encoder.encode(&frame).unwrap() {
            playback
                .push_packet(JitterFrame {
                    seq,
                    pts_us: frame.pts_us,
                    data: packet,
                })
                .unwrap();
            sent += 1;
        }
        let _ = playback.pump().unwrap();
    }
    for _ in 0..10 {
        let _ = playback.pump().unwrap();
    }
    assert!(sent >= 80, "too many frames dropped to DTX: {sent}");
}

#[test]
fn audio_playback_plc_on_gap() {
    // Push packets 0, 2, 4 (gaps at 1 and 3) and verify pump conceals and plays.
    let config = AudioConfig::default();
    let mut encoder = OpusEncoder::new(&config, 64_000).unwrap();
    let player = FakePlayer::default();
    let mut playback = sr_audio::AudioPlayback::new(config.clone(), player, 20, 2).unwrap();
    playback.player().start(&config).unwrap();

    let fpc = config.frames_per_chunk();
    let channels = config.channels as usize;
    let mut make_packet = |seq: u32| -> Vec<u8> {
        let pcm = vec![0i16; fpc * channels];
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(seq as u64 * 10_000, 48_000, 2, Bytes::from(bytes));
        encoder.encode(&frame).unwrap().unwrap()
    };

    for &seq in &[0u32, 2, 4] {
        let pkt = make_packet(seq);
        playback
            .push_packet(JitterFrame {
                seq,
                pts_us: seq as u64 * 10_000,
                data: pkt,
            })
            .unwrap();
    }
    // Pump should play real + PLC frames without panicking.
    let mut total = 0usize;
    for _ in 0..10 {
        total += playback.pump().unwrap();
    }
    assert!(
        total >= 3,
        "expected at least 3 played frames, got {}",
        total
    );
}
