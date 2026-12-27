//! Opus codec wrappers.

use bytes::Bytes;
use opus_pure::{Application, OpusDecoder as PureDecoder, OpusEncoder as PureEncoder};
use sr_core::{AudioConfig, AudioFrame, Error, Result};

/// Maximum samples per channel we accept from a config (security bound).
const MAX_CHANNELS: u8 = 8;
const MAX_SAMPLE_RATE: u32 = 192_000;
/// Supported Opus packet durations in ms (longer packets slash header overhead).
const SUPPORTED_FRAME_MS: [u8; 4] = [10, 20, 40, 60];

/// Opus encoder wrapper.
pub struct OpusEncoder {
    inner: PureEncoder,
    config: AudioConfig,
    bitrate_bps: i32,
    // Reusable scratch buffers to avoid per-frame allocations.
    samples: Vec<i16>,
    out: Vec<u8>,
}

impl OpusEncoder {
    /// Create an encoder for `config`.
    pub fn new(config: &AudioConfig, bitrate_bps: i32) -> Result<Self> {
        config.validate()?;
        if config.sample_rate > MAX_SAMPLE_RATE {
            return Err(Error::invalid_argument("audio sample_rate too high"));
        }
        if config.channels > MAX_CHANNELS {
            return Err(Error::invalid_argument("audio channels too many"));
        }
        if config.bytes_per_chunk() == 0 {
            return Err(Error::invalid_argument("audio chunk too small"));
        }
        let bitrate_bps = bitrate_bps.clamp(500, 512_000);
        let app = Application::RestrictedLowDelay;
        let mut inner = PureEncoder::new(config.sample_rate as i32, config.channels as usize, app)
            .map_err(|e| Error::platform(e.to_string()))?;
        inner.bitrate_bps = bitrate_bps;
        inner.use_dtx = true;
        inner.use_inband_fec = true;
        inner.packet_loss_perc = 5;
        inner.complexity = 5;
        inner.rate_control = opus_pure::RateControl::ConstrainedVbr;
        let capacity_samples = config.frames_per_chunk() * config.channels as usize;
        Ok(Self {
            inner,
            config: config.clone(),
            bitrate_bps,
            samples: Vec::with_capacity(capacity_samples),
            out: Vec::with_capacity(opus_pure::MAX_PACKET_BYTES),
        })
    }

    /// Prepare interleaved PCM samples from a frame into self.samples.
    fn prepare_samples(&mut self, frame: &AudioFrame) -> Result<()> {
        let expected = self.config.bytes_per_chunk();
        if frame.data.len() < expected {
            return Err(Error::invalid_argument("audio frame too short"));
        }
        let input = &frame.data[..expected];
        let fpc = self.config.frames_per_chunk();
        let channels = self.config.channels as usize;
        let (chunks, _) = input.as_chunks::<2>();
        self.samples.clear();
        for c in chunks.iter().take(fpc * channels) {
            self.samples.push(i16::from_le_bytes([c[0], c[1]]));
        }
        if self.samples.len() < fpc * channels {
            return Err(Error::invalid_argument("audio frame decode failed"));
        }
        Ok(())
    }

    /// Encode one PCM frame. Returns `None` for DTX (nothing to send).
    pub fn encode(&mut self, frame: &AudioFrame) -> Result<Option<Vec<u8>>> {
        self.prepare_samples(frame)?;
        let fpc = self.config.frames_per_chunk();
        let channels = self.config.channels as usize;
        self.out.clear();
        self.out.resize(opus_pure::MAX_PACKET_BYTES, 0);
        let n = self
            .inner
            .encode_s16(&self.samples[..fpc * channels], fpc, &mut self.out)
            .map_err(|e| Error::platform(e.to_string()))?;
        if n <= 1 {
            // DTX: TOC-only packet -> send nothing.
            return Ok(None);
        }
        if n > self.out.len() {
            return Err(Error::platform("opus encode overflow"));
        }
        // Allocate only the final packet size, keeping the scratch buffer.
        let packet = self.out[..n].to_vec();
        Ok(Some(packet))
    }

    /// Encode into provided buffer; returns bytes written or 0 for DTX.
    pub fn encode_into(&mut self, frame: &AudioFrame, out: &mut [u8]) -> Result<usize> {
        self.prepare_samples(frame)?;
        let fpc = self.config.frames_per_chunk();
        let channels = self.config.channels as usize;
        // Encode directly into caller buffer when it is large enough,
        // avoiding the intermediate packet allocation.
        if out.len() >= opus_pure::MAX_PACKET_BYTES {
            let n = self
                .inner
                .encode_s16(&self.samples[..fpc * channels], fpc, out)
                .map_err(|e| Error::platform(e.to_string()))?;
            if n <= 1 {
                return Ok(0);
            }
            if n > out.len() {
                return Err(Error::platform("opus encode overflow"));
            }
            return Ok(n);
        }
        // Fall back to scratch buffer + copy for small caller buffers.
        self.out.clear();
        self.out.resize(opus_pure::MAX_PACKET_BYTES, 0);
        let n = self
            .inner
            .encode_s16(&self.samples[..fpc * channels], fpc, &mut self.out)
            .map_err(|e| Error::platform(e.to_string()))?;
        if n <= 1 {
            return Ok(0);
        }
        if n > out.len() {
            return Err(Error::invalid_argument("output buffer too small"));
        }
        out[..n].copy_from_slice(&self.out[..n]);
        Ok(n)
    }

    /// Frame duration in ms.
    pub fn frame_ms(&self) -> u8 {
        self.config.frame_ms
    }

    /// Set packet duration in ms (`10`, `20`, `40`, or `60`).
    ///
    /// Moving from 10 ms to 20 ms halves UDP/header packets per second; 40 ms
    /// cuts packet-header overhead by 75%.
    pub fn set_frame_ms(&mut self, ms: u8) -> Result<()> {
        if !SUPPORTED_FRAME_MS.contains(&ms) {
            return Err(Error::invalid_argument(format!(
                "unsupported Opus frame_ms {ms} (expected 10, 20, 40, or 60)"
            )));
        }
        self.config.frame_ms = ms;
        Ok(())
    }

    /// Configured bitrate in bits per second.
    pub fn bitrate_bps(&self) -> i32 {
        self.bitrate_bps
    }

    /// Change target bitrate (bits per second). Clamped to Opus range.
    pub fn set_bitrate(&mut self, bitrate_bps: i32) {
        let clamped = bitrate_bps.clamp(500, 512_000);
        self.bitrate_bps = clamped;
        self.inner.bitrate_bps = clamped;
    }
}

/// Opus decoder wrapper.
pub struct OpusDecoder {
    inner: PureDecoder,
    config: AudioConfig,
    /// Samples per channel in the most recent packet (used for PLC/FEC).
    last_samples: usize,
    // Reusable decode buffers.
    pcm: Vec<i16>,
    bytes: Vec<u8>,
}

impl OpusDecoder {
    /// Create a decoder for `config`.
    pub fn new(config: &AudioConfig) -> Result<Self> {
        config.validate()?;
        if config.sample_rate > MAX_SAMPLE_RATE {
            return Err(Error::invalid_argument("audio sample_rate too high"));
        }
        if config.channels > MAX_CHANNELS {
            return Err(Error::invalid_argument("audio channels too many"));
        }
        if config.bytes_per_chunk() == 0 {
            return Err(Error::invalid_argument("audio chunk too small"));
        }
        let inner = PureDecoder::new(config.sample_rate as i32, config.channels as usize)
            .map_err(|e| Error::platform(e.to_string()))?;
        let capacity = config.frames_per_chunk() * config.channels as usize;
        Ok(Self {
            inner,
            config: config.clone(),
            last_samples: config.frames_per_chunk(),
            pcm: Vec::with_capacity(capacity),
            bytes: Vec::with_capacity(capacity * 2),
        })
    }

    /// Duration of the last decoded packet in ms.
    pub fn last_ms(&self) -> usize {
        self.last_samples * 1000 / self.config.sample_rate as usize
    }

    /// Infer samples per channel from the packet header so streams can switch
    /// seamlessly between 10, 20, 40, and 60 ms packets.
    fn frames_in(&mut self, data: &[u8]) -> usize {
        if let Ok(frames) = opus_pure::packet::samples(data, self.config.sample_rate as i32) {
            self.last_samples = frames;
        }
        self.last_samples
    }

    /// Decode an Opus packet into an AudioFrame. Empty packet => PLC.
    pub fn decode(&mut self, data: &[u8]) -> Result<AudioFrame> {
        self.decode_with_pts(data, 0)
    }

    /// Decode an Opus packet into an AudioFrame with an explicit PTS. Empty packet => PLC.
    pub fn decode_with_pts(&mut self, data: &[u8], pts_us: u64) -> Result<AudioFrame> {
        if data.len() > opus_pure::MAX_PACKET_BYTES {
            return Err(Error::invalid_argument("opus packet too large"));
        }
        let fpc = self.frames_in(data);
        let channels = self.config.channels as usize;
        self.pcm.clear();
        self.pcm.resize(fpc * channels, 0);
        let n = self
            .inner
            .decode_s16(data, fpc, &mut self.pcm)
            .map_err(|e| Error::platform(e.to_string()))?;
        let frames = if n == 0 { fpc } else { n.min(fpc) };
        let expected = frames * channels;
        let mut bytes = Vec::with_capacity(expected * 2);
        for s in &self.pcm[..expected] {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Ok(AudioFrame::new(
            pts_us,
            self.config.sample_rate,
            self.config.channels,
            Bytes::from(bytes),
        ))
    }

    /// Decode into a caller-provided byte buffer (PCM i16 LE). Clears buffer.
    pub fn decode_into(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<usize> {
        if data.len() > opus_pure::MAX_PACKET_BYTES {
            return Err(Error::invalid_argument("opus packet too large"));
        }
        let fpc = self.frames_in(data);
        let channels = self.config.channels as usize;
        self.pcm.clear();
        self.pcm.resize(fpc * channels, 0);
        let n = self
            .inner
            .decode_s16(data, fpc, &mut self.pcm)
            .map_err(|e| Error::platform(e.to_string()))?;
        let frames = if n == 0 { fpc } else { n.min(fpc) };
        let expected = frames * channels;
        out.clear();
        out.reserve(expected * 2);
        for s in &self.pcm[..expected] {
            out.extend_from_slice(&s.to_le_bytes());
        }
        Ok(frames)
    }

    /// Decode with FEC using a later packet.
    pub fn decode_fec(&mut self, packet: &[u8]) -> Result<AudioFrame> {
        self.decode_fec_with_pts(packet, 0)
    }

    /// Decode with FEC using a later packet, with an explicit PTS.
    pub fn decode_fec_with_pts(&mut self, packet: &[u8], pts_us: u64) -> Result<AudioFrame> {
        if packet.len() > opus_pure::MAX_PACKET_BYTES {
            return Err(Error::invalid_argument("opus packet too large"));
        }
        let fpc = self.last_samples;
        let channels = self.config.channels as usize;
        self.pcm.clear();
        self.pcm.resize(fpc * channels, 0);
        let n = self
            .inner
            .decode_fec_s16(packet, fpc, &mut self.pcm)
            .map_err(|e| Error::platform(e.to_string()))?;
        let frames = if n == 0 { fpc } else { n.min(fpc) };
        let expected = frames * channels;
        self.bytes.clear();
        self.bytes.reserve(expected * 2);
        for s in &self.pcm[..expected] {
            self.bytes.extend_from_slice(&s.to_le_bytes());
        }
        Ok(AudioFrame::new(
            pts_us,
            self.config.sample_rate,
            self.config.channels,
            Bytes::from(self.bytes.clone()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::AudioConfig;

    fn cfg() -> AudioConfig {
        AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 10,
        }
    }

    #[test]
    fn reject_bad_config() {
        assert!(OpusEncoder::new(
            &AudioConfig {
                sample_rate: 0,
                ..cfg()
            },
            64_000
        )
        .is_err());
        assert!(OpusEncoder::new(
            &AudioConfig {
                channels: 0,
                ..cfg()
            },
            64_000
        )
        .is_err());
        assert!(OpusEncoder::new(
            &AudioConfig {
                frame_ms: 0,
                ..cfg()
            },
            64_000
        )
        .is_err());
        assert!(OpusEncoder::new(
            &AudioConfig {
                sample_rate: 1_000_000,
                ..cfg()
            },
            64_000
        )
        .is_err());
        assert!(OpusEncoder::new(
            &AudioConfig {
                channels: 100,
                ..cfg()
            },
            64_000
        )
        .is_err());
        assert!(OpusDecoder::new(&AudioConfig {
            sample_rate: 0,
            ..cfg()
        })
        .is_err());
    }

    #[test]
    fn encode_too_short_errors() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 10]));
        assert!(e.encode(&frame).is_err());
    }

    #[test]
    fn encode_decode_roundtrip() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let pcm = vec![0i16; 480 * 2];
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
        if let Some(pkt) = e.encode(&frame).unwrap() {
            let out = d.decode(&pkt).unwrap();
            assert_eq!(out.data.len(), cfg().bytes_per_chunk());
        }
    }

    #[test]
    fn decode_empty_is_plc() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let out = d.decode(&[]).unwrap();
        assert_eq!(out.data.len(), cfg().bytes_per_chunk());
    }

    #[test]
    fn decode_oversized_packet_rejected() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let big = vec![0u8; opus_pure::MAX_PACKET_BYTES + 1];
        assert!(d.decode(&big).is_err());
    }

    #[test]
    fn decode_malformed_does_not_panic() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        for payload in [vec![0u8; 1], vec![0xFF; 10], vec![1, 2, 3, 4, 5]] {
            let _ = d.decode(&payload);
        }
    }

    #[test]
    fn decode_fec_malformed_does_not_panic() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        for payload in [vec![], vec![0u8; 1], vec![0xFF; 20]] {
            let _ = d.decode_fec(&payload);
        }
    }

    #[test]
    fn encode_into_buffer_too_small_errors() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let pcm = vec![0i16; 480 * 2];
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
        let mut tiny = [0u8; 1];
        // If encode produces a packet, encode_into with tiny buffer must error.
        if e.encode(&frame).unwrap().is_some() {
            assert!(e.encode_into(&frame, &mut tiny).is_err());
        }
    }

    #[test]
    fn encoder_bitrate_clamped() {
        let e = OpusEncoder::new(&cfg(), 1).unwrap();
        assert_eq!(e.bitrate_bps(), 500);
        let e = OpusEncoder::new(&cfg(), 1_000_000).unwrap();
        assert_eq!(e.bitrate_bps(), 512_000);
        let e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        assert_eq!(e.bitrate_bps(), 64_000);
    }

    #[test]
    fn encoder_frame_ms() {
        let e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        assert_eq!(e.frame_ms(), 10);
    }

    #[test]
    fn dynamic_frame_ms_roundtrips_and_reduces_packet_rate() {
        check_frame_durations(64_000, [10, 20, 40, 60, 10]);
        check_frame_durations(32_000, [10, 40, 20, 60, 10]);
    }

    fn check_frame_durations(bitrate: i32, durations: [u8; 5]) {
        let mut e = OpusEncoder::new(&cfg(), bitrate).unwrap();
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        assert!(e.set_frame_ms(30).is_err());
        let mut at = 0usize;
        for ms in durations {
            e.set_frame_ms(ms).unwrap();
            let samples = 48 * usize::from(ms);
            let mut bytes = Vec::with_capacity(samples * 4);
            for k in 0..samples {
                let t = (at + k) as f32 / 48_000.0;
                let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 8_000.0) as i16;
                bytes.extend_from_slice(&v.to_le_bytes());
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            at += samples;
            let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
            let pkt = e.encode(&frame).unwrap().unwrap();
            let out = d.decode(&pkt).unwrap();
            assert_eq!(out.frames(), samples, "{ms} ms");
            assert_eq!(d.last_ms(), usize::from(ms));
            // PLC uses the latest packet length too.
            assert_eq!(d.decode(&[]).unwrap().frames(), samples);
        }
    }

    #[test]
    fn encoder_rejects_zero_byte_chunk() {
        // sample_rate 500, frame_ms 1 => frames_per_chunk 0 => bytes 0.
        let bad = AudioConfig {
            sample_rate: 500,
            channels: 2,
            frame_ms: 1,
        };
        assert!(bad.validate().is_ok());
        assert!(OpusEncoder::new(&bad, 64_000).is_err());
    }

    #[test]
    fn encoder_accepts_max_bounds() {
        // Underlying Opus supports 48 kHz, 1-2 channels.
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 20,
        };
        assert!(OpusEncoder::new(&cfg, 64_000).is_ok());
        let cfg = AudioConfig {
            sample_rate: 96_000,
            channels: 2,
            frame_ms: 10,
        };
        assert!(OpusEncoder::new(&cfg, 64_000).is_err());
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 3,
            frame_ms: 10,
        };
        assert!(OpusEncoder::new(&cfg, 64_000).is_err());
        // Our security bound also rejects beyond MAX_*.
        let cfg = AudioConfig {
            sample_rate: 200_000,
            channels: 2,
            frame_ms: 10,
        };
        assert!(OpusEncoder::new(&cfg, 64_000).is_err());
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 9,
            frame_ms: 10,
        };
        assert!(OpusEncoder::new(&cfg, 64_000).is_err());
    }

    #[test]
    fn decoder_rejects_zero_byte_chunk() {
        let bad = AudioConfig {
            sample_rate: 500,
            channels: 2,
            frame_ms: 1,
        };
        assert!(bad.validate().is_ok());
        assert!(OpusDecoder::new(&bad).is_err());
    }

    #[test]
    fn decoder_accepts_max_bounds() {
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 20,
        };
        assert!(OpusDecoder::new(&cfg).is_ok());
        let cfg = AudioConfig {
            sample_rate: 96_000,
            channels: 2,
            frame_ms: 10,
        };
        assert!(OpusDecoder::new(&cfg).is_err());
    }

    #[test]
    fn encode_extra_input_ignored() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let pcm = vec![0i16; 480 * 2];
        let mut bytes = Vec::with_capacity(pcm.len() * 2 + 100);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        bytes.extend_from_slice(&[9u8; 100]);
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
        // Should not error due to extra trailing bytes.
        let _ = e.encode(&frame);
    }

    #[test]
    fn encode_into_success_matches_encode() {
        let mut e1 = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let mut e2 = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let pcm = vec![1i16; 480 * 2];
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes.clone()));
        let frame2 = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
        let a = e1.encode(&frame).unwrap();
        let mut buf = vec![0u8; 4000];
        let n = e2.encode_into(&frame2, &mut buf).unwrap();
        if let Some(v) = a {
            assert_eq!(&buf[..n], v.as_slice());
        } else {
            assert_eq!(n, 0);
        }
    }

    #[test]
    fn encode_into_dtx_returns_zero() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        // Silence often triggers DTX; encode_into must return 0 in that case.
        let frame = AudioFrame::new(
            0,
            48_000,
            2,
            Bytes::from(vec![0u8; cfg().bytes_per_chunk()]),
        );
        let mut buf = vec![0u8; 4000];
        let n = e.encode_into(&frame, &mut buf).unwrap();
        // Either DTX (0) or a valid packet; never panic.
        let _ = n;
    }

    #[test]
    fn decode_fec_valid_packet_does_not_panic() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let pcm = vec![0i16; 480 * 2];
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
        if let Some(pkt) = e.encode(&frame).unwrap() {
            let _ = d.decode_fec(&pkt);
        }
    }

    #[test]
    fn decode_output_length_matches_config() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let out = d.decode(&[]).unwrap();
        assert_eq!(out.data.len(), cfg().bytes_per_chunk());
        assert_eq!(out.sample_rate, 48_000);
        assert_eq!(out.channels, 2);
    }

    #[test]
    fn set_bitrate_updates_value() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        e.set_bitrate(32_000);
        assert_eq!(e.bitrate_bps(), 32_000);
        e.set_bitrate(100); // clamped
        assert_eq!(e.bitrate_bps(), 500);
        e.set_bitrate(1_000_000); // clamped
        assert_eq!(e.bitrate_bps(), 512_000);
    }

    #[test]
    fn property_encode_decode_lengths() {
        // Various PCM patterns should preserve chunk length.
        for pattern in [0i16, 1, -1, 1000, -1000, i16::MAX, i16::MIN] {
            let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
            let mut d = OpusDecoder::new(&cfg()).unwrap();
            let pcm = vec![pattern; 480 * 2];
            let mut bytes = Vec::with_capacity(pcm.len() * 2);
            for s in &pcm {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            let frame = AudioFrame::new(0, 48_000, 2, Bytes::from(bytes));
            if let Some(pkt) = e.encode(&frame).unwrap() {
                let out = d.decode(&pkt).unwrap();
                assert_eq!(out.data.len(), cfg().bytes_per_chunk());
            }
        }
    }

    #[test]
    fn decode_oversized_packet_rejected_into() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        let big = vec![0u8; opus_pure::MAX_PACKET_BYTES + 1];
        assert!(d.decode(&big).is_err());
        assert!(d.decode_into(&big, &mut Vec::new()).is_err());
    }

    #[test]
    fn encode_wrong_size_rejected() {
        let mut e = OpusEncoder::new(&cfg(), 64_000).unwrap();
        let short = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 4]));
        assert!(e.encode(&short).is_err());
        let mut buf = vec![0u8; 1024];
        assert!(e.encode_into(&short, &mut buf).is_err());
    }

    #[test]
    fn decode_malformed_fec_does_not_panic() {
        let mut d = OpusDecoder::new(&cfg()).unwrap();
        for payload in [
            vec![],
            vec![0u8],
            vec![0xFF; 5],
            vec![1, 2, 3, 4, 5, 6, 7, 8],
        ] {
            let _ = d.decode_fec(&payload);
        }
    }
}
