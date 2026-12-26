//! Pluggable processing stages: AEAD, FEC and rate source.
//!
//! These are the seams to `sr-crypto`, `sr-fec` and
//! `sr-congestion`. Identity implementations are provided so the
//! transport works without them.

use sr_core::Result;

use crate::wire::Kind;
use crate::FeedbackRecord;

/// In-place authenticated encryption stage.
pub trait PacketCipher: Send {
    /// Seal `buf[..len]` in place. Returns the new length including the tag.
    fn seal(&mut self, buf: &mut [u8], len: usize) -> Result<usize>;
    /// Open `buf[..len]` in place. Returns the plaintext length without tag.
    fn open(&mut self, buf: &mut [u8], len: usize) -> Result<usize>;
    /// Number of bytes the seal adds.
    fn tag_overhead(&self) -> usize;
    /// The number of the packet opened last, in the order in which the peer
    /// sealed them. `None` if there is nothing to prove that it is the peer's.
    fn opened(&self) -> Option<u64> {
        None
    }
}

/// Cipher that does nothing.
#[derive(Debug, Default)]
pub struct NoCipher;

impl PacketCipher for NoCipher {
    fn seal(&mut self, _buf: &mut [u8], len: usize) -> Result<usize> {
        Ok(len)
    }
    fn open(&mut self, _buf: &mut [u8], len: usize) -> Result<usize> {
        Ok(len)
    }
    fn tag_overhead(&self) -> usize {
        0
    }
}

/// FEC encoder stage.
pub trait FecEncoder: Send {
    /// Number of parity shards for a group of `data_shards` equal-size shards.
    fn parity_count(&self, data_shards: usize, is_keyframe: bool) -> usize;
    /// Encode parity shards. `shards` are equal-length data shards;
    /// `out` is pre-sized to `parity_count` empty vectors.
    fn encode(&mut self, shards: &[&[u8]], parity_count: usize, out: &mut [Vec<u8>]) -> Result<()>;
}

/// FEC decoder stage.
pub trait FecDecoder: Send {
    /// Recover missing data shards in place.
    ///
    /// `shards[..data_count]` are data shards, `shards[data_count..data_count + parity_count]`
    /// are parity shards; missing data shards are `None`. Returns the number of
    /// recovered data shards and fills them into `Some`.
    fn recover(
        &mut self,
        shards: &mut [Option<Vec<u8>>],
        data_count: usize,
        parity_count: usize,
    ) -> Result<usize>;
}

/// FEC stage that adds no parity and recovers nothing.
#[derive(Debug, Default)]
pub struct NoFec;

impl FecEncoder for NoFec {
    fn parity_count(&self, _data_shards: usize, _is_keyframe: bool) -> usize {
        0
    }
    fn encode(
        &mut self,
        _shards: &[&[u8]],
        _parity_count: usize,
        _out: &mut [Vec<u8>],
    ) -> Result<()> {
        Ok(())
    }
}

impl FecDecoder for NoFec {
    fn recover(
        &mut self,
        _shards: &mut [Option<Vec<u8>>],
        _data_count: usize,
        _parity_count: usize,
    ) -> Result<usize> {
        Ok(0)
    }
}

/// Source of the send rate for the pacer and sink for local feedback.
pub trait RateSource: Send {
    /// Feed a received-packet record.
    fn on_feedback(&mut self, now_us: u64, rec: &FeedbackRecord);
    /// Report lost / retransmitted packets.
    fn on_loss(&mut self, now_us: u64, lost_bytes: u32, packet_count: u32);
    /// Target send rate in bit/s.
    fn target_bps(&self) -> u32;
    /// Pacing rate in bit/s (usually target plus headroom).
    fn pacing_bps(&self) -> u32;
}

/// Constant-rate source using the configured maximum bitrate.
#[derive(Debug, Clone)]
pub struct ConstantRate {
    bps: u32,
}

impl ConstantRate {
    /// Create a constant rate source with a bitrate in bit/s.
    pub fn new(bps: u32) -> Self {
        Self { bps: bps.max(1) }
    }
}

impl RateSource for ConstantRate {
    fn on_feedback(&mut self, _now_us: u64, _rec: &FeedbackRecord) {}
    fn on_loss(&mut self, _now_us: u64, _lost_bytes: u32, _packet_count: u32) {}
    fn target_bps(&self) -> u32 {
        self.bps
    }
    fn pacing_bps(&self) -> u32 {
        self.bps
    }
}

/// All pluggable stages for a transport session.
pub struct Stages {
    /// Cipher used for outgoing datagrams.
    pub send_cipher: Box<dyn PacketCipher>,
    /// Cipher used for incoming datagrams.
    pub recv_cipher: Box<dyn PacketCipher>,
    /// FEC encoder for video fragments.
    pub fec_encoder: Box<dyn FecEncoder>,
    /// FEC decoder for received video fragments.
    pub fec_decoder: Box<dyn FecDecoder>,
    /// Rate source for the pacer.
    pub rate_source: Box<dyn RateSource>,
}

impl Stages {
    /// Default stages: no cipher, no FEC, constant rate from the config.
    pub fn with_bitrate(kbps: u32) -> Self {
        Self {
            send_cipher: Box::new(NoCipher),
            recv_cipher: Box::new(NoCipher),
            fec_encoder: Box::new(NoFec),
            fec_decoder: Box::new(NoFec),
            rate_source: Box::new(ConstantRate::new(kbps.max(1).saturating_mul(1000))),
        }
    }
}

impl Default for Stages {
    fn default() -> Self {
        Self::with_bitrate(crate::config::TransportConfig::default().max_bitrate_kbps)
    }
}

/// Unused import guard: `Kind` is re-exported for stage implementers that want
/// to tag feedback; keep the import alive.
#[allow(dead_code)]
fn _kind_is_public(_: Kind) {}

/// Adaptive rate source using additive increase / multiplicative decrease.
#[derive(Debug, Clone)]
pub struct AimdRate {
    min_bps: u32,
    max_bps: u32,
    cur_bps: u32,
    increase_step: u32,
    decrease_factor: f32,
    last_increase_us: u64,
}

impl AimdRate {
    /// Create an AIMD rate source.
    pub fn new(min_bps: u32, max_bps: u32, start_bps: u32) -> Self {
        let min_bps = min_bps.max(1);
        let max_bps = max_bps.max(min_bps);
        let cur_bps = start_bps.clamp(min_bps, max_bps);
        Self {
            min_bps,
            max_bps,
            cur_bps,
            increase_step: 100_000,
            decrease_factor: 0.8,
            last_increase_us: 0,
        }
    }
}

impl RateSource for AimdRate {
    fn on_feedback(&mut self, now_us: u64, _rec: &crate::FeedbackRecord) {
        if now_us.saturating_sub(self.last_increase_us) >= 1_000_000 {
            self.cur_bps = (self.cur_bps + self.increase_step).min(self.max_bps);
            self.last_increase_us = now_us;
        }
    }
    fn on_loss(&mut self, _now_us: u64, _lost_bytes: u32, _packet_count: u32) {
        self.cur_bps = ((self.cur_bps as f32) * self.decrease_factor) as u32;
        if self.cur_bps < self.min_bps {
            self.cur_bps = self.min_bps;
        }
    }
    fn target_bps(&self) -> u32 {
        self.cur_bps
    }
    fn pacing_bps(&self) -> u32 {
        self.cur_bps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aimd_increases_on_feedback() {
        let mut r = AimdRate::new(100_000, 1_000_000, 500_000);
        let rec = FeedbackRecord {
            seq: 1,
            arrival_us: 0,
            size: 100,
            channel: 0,
            made_us: 0,
        };
        r.on_feedback(2_000_000, &rec);
        assert!(r.target_bps() > 500_000);
    }

    #[test]
    fn aimd_decreases_on_loss() {
        let mut r = AimdRate::new(100_000, 1_000_000, 500_000);
        r.on_loss(0, 1000, 1);
        assert!(r.target_bps() < 500_000);
    }

    #[test]
    fn aimd_clamps_to_bounds() {
        let mut r = AimdRate::new(100_000, 200_000, 150_000);
        for _ in 0..100 {
            let rec = crate::FeedbackRecord {
                seq: 1,
                arrival_us: 0,
                size: 100,
                channel: 0,
                made_us: 0,
            };
            r.on_feedback(10_000_000, &rec);
        }
        assert!(r.target_bps() <= 200_000);
        for _ in 0..100 {
            r.on_loss(0, 1000, 1);
        }
        assert!(r.target_bps() >= 100_000);
    }

    #[test]
    fn no_cipher_identity() {
        let mut c = NoCipher;
        let mut buf = [0u8; 16];
        assert_eq!(c.seal(&mut buf, 5).unwrap(), 5);
        assert_eq!(c.open(&mut buf, 5).unwrap(), 5);
        assert_eq!(c.tag_overhead(), 0);
    }

    #[test]
    fn no_fec_identity() {
        let mut f = NoFec;
        assert_eq!(f.parity_count(4, true), 0);
        let mut out: Vec<Vec<u8>> = vec![];
        assert!(f.encode(&[], 0, &mut out).is_ok());
        let mut shards: Vec<Option<Vec<u8>>> = vec![None];
        assert_eq!(f.recover(&mut shards, 1, 0).unwrap(), 0);
    }

    #[test]
    fn constant_rate_basics() {
        let mut r = ConstantRate::new(0);
        let rec = FeedbackRecord {
            seq: 1,
            arrival_us: 0,
            size: 1,
            channel: 0,
            made_us: 0,
        };
        r.on_feedback(0, &rec);
        r.on_loss(0, 1, 1);
        assert_eq!(r.target_bps(), 1);
        assert_eq!(r.pacing_bps(), 1);
        let r2 = ConstantRate::new(5000);
        assert_eq!(r2.target_bps(), 5000);
    }

    #[test]
    fn aimd_min_equals_max() {
        let mut r = AimdRate::new(1000, 1000, 500);
        assert_eq!(r.target_bps(), 1000);
        r.on_loss(0, 1, 1);
        assert_eq!(r.target_bps(), 1000);
        let rec = FeedbackRecord {
            seq: 1,
            arrival_us: 0,
            size: 1,
            channel: 0,
            made_us: 0,
        };
        r.on_feedback(10_000_000, &rec);
        assert_eq!(r.target_bps(), 1000);
    }

    #[test]
    fn aimd_increase_timing() {
        let mut r = AimdRate::new(100_000, 1_000_000, 500_000);
        let rec = FeedbackRecord {
            seq: 1,
            arrival_us: 0,
            size: 1,
            channel: 0,
            made_us: 0,
        };
        // before 1s, no increase
        r.on_feedback(500_000, &rec);
        assert_eq!(r.target_bps(), 500_000);
        r.on_feedback(1_000_000, &rec);
        assert!(r.target_bps() > 500_000);
    }

    #[test]
    fn aimd_loss_floors_at_min() {
        let mut r = AimdRate::new(100_000, 1_000_000, 100_000);
        for _ in 0..10 {
            r.on_loss(0, 1, 1);
        }
        assert_eq!(r.target_bps(), 100_000);
    }

    #[test]
    fn stages_default_and_with_bitrate() {
        let s = Stages::default();
        assert_eq!(s.send_cipher.tag_overhead(), 0);
        let s2 = Stages::with_bitrate(0);
        assert!(s2.rate_source.target_bps() >= 1);
        let _ = format!("{:?}", AimdRate::new(1, 2, 1));
    }

    #[test]
    fn aimd_debug_clone() {
        let r = AimdRate::new(1, 2, 1);
        let r2 = r.clone();
        assert_eq!(r.target_bps(), r2.target_bps());
        let _ = format!("{:?}", r);
    }
}
