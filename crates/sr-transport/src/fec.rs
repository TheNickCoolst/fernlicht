//! Adapter from `sr-fec` to the transport's FEC stage traits.

use sr_core::Result;
use sr_fec::{
    recommend_shards, Decoder as FecDecoderImpl, Encoder as FecEncoderImpl, PolicyConfig,
};

use crate::stages::{FecDecoder, FecEncoder};

/// FEC encoder backed by `sr-fec`.
#[derive(Debug, Clone)]
pub struct SrFecEncoder {
    loss_rate: f64,
    burst_len: f64,
    rtt_ms: f64,
}

impl SrFecEncoder {
    /// Create with the given link estimates.
    pub fn new(loss_rate: f64, burst_len: f64, rtt_ms: f64) -> Self {
        Self {
            loss_rate,
            burst_len,
            rtt_ms,
        }
    }
}

impl Default for SrFecEncoder {
    fn default() -> Self {
        Self::new(0.0, 1.0, 1.0)
    }
}

impl FecEncoder for SrFecEncoder {
    fn parity_count(&self, data_shards: usize, is_keyframe: bool) -> usize {
        recommend_shards(
            data_shards,
            self.loss_rate as f32,
            self.burst_len as f32,
            self.rtt_ms as f32,
            is_keyframe,
            &PolicyConfig::default(),
        )
        .parity_shards as usize
    }
    fn encode(&mut self, shards: &[&[u8]], parity_count: usize, out: &mut [Vec<u8>]) -> Result<()> {
        if parity_count == 0 {
            return Ok(());
        }
        let mut enc = FecEncoderImpl::new(shards.len(), parity_count)
            .map_err(|e| sr_core::Error::InvalidArgument(e.to_string()))?;
        for p in out.iter_mut() {
            if p.is_empty() {
                p.reserve(1);
            }
        }
        let max_len = shards.iter().map(|s| s.len()).max().unwrap_or(0);
        for p in out.iter_mut() {
            if p.len() < max_len {
                p.resize(max_len, 0);
            }
        }
        let mut parity_refs: Vec<&mut [u8]> = out.iter_mut().map(|p| p.as_mut_slice()).collect();
        enc.encode_packets(shards, &mut parity_refs)
            .map_err(|e| sr_core::Error::InvalidArgument(e.to_string()))?;
        Ok(())
    }
}

/// FEC decoder backed by `sr-fec`.
#[derive(Debug, Default, Clone)]
pub struct SrFecDecoder;

impl FecDecoder for SrFecDecoder {
    fn recover(
        &mut self,
        shards: &mut [Option<Vec<u8>>],
        data_count: usize,
        parity_count: usize,
    ) -> Result<usize> {
        if data_count == 0 || parity_count == 0 {
            return Ok(0);
        }
        let missing: Vec<usize> = (0..data_count).filter(|&i| shards[i].is_none()).collect();
        if missing.is_empty() {
            return Ok(0);
        }
        let shard_len = shards
            .iter()
            .filter_map(|s| s.as_ref())
            .map(|v| v.len())
            .max()
            .unwrap_or(0);
        // Pad received shards to the common shard length so sr-fec's
        // fixed-length reconstruct accepts variable-length fragments.
        let mut padded: Vec<Vec<u8>> = Vec::new();
        let mut indices: Vec<usize> = Vec::new();
        for (i, slot) in shards.iter().enumerate().take(data_count) {
            if let Some(ref v) = *slot {
                let mut buf = v.clone();
                if buf.len() < shard_len {
                    buf.resize(shard_len, 0);
                }
                padded.push(buf);
                indices.push(i);
            }
        }
        for j in 0..parity_count {
            let idx = data_count + j;
            if idx < shards.len() {
                if let Some(ref v) = shards[idx] {
                    let mut buf = v.clone();
                    if buf.len() < shard_len {
                        buf.resize(shard_len, 0);
                    }
                    padded.push(buf);
                    indices.push(idx);
                }
            }
        }
        let received: Vec<(usize, &[u8])> = indices
            .iter()
            .zip(padded.iter())
            .map(|(&i, b)| (i, b.as_slice()))
            .collect();
        let mut dec = FecDecoderImpl::new(data_count, parity_count)
            .map_err(|e| sr_core::Error::InvalidArgument(e.to_string()))?;
        let mut outs: Vec<Vec<u8>> = missing.iter().map(|_| vec![0u8; shard_len]).collect();
        let mut out_refs: Vec<&mut [u8]> = outs.iter_mut().map(|v| v.as_mut_slice()).collect();
        dec.reconstruct(shard_len, &received, &missing, &mut out_refs)
            .map_err(|e| sr_core::Error::InvalidArgument(e.to_string()))?;
        for (mi, &di) in missing.iter().enumerate() {
            shards[di] = Some(outs[mi].clone());
        }
        Ok(missing.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stages::{FecDecoder, FecEncoder};

    #[test]
    fn encoder_parity_count_callable() {
        let e = SrFecEncoder::default();
        let _ = e.parity_count(4, false);
        let _ = e.parity_count(4, true);
    }

    #[test]
    fn encoder_zero_parity_ok() {
        let mut e = SrFecEncoder::default();
        let shards: Vec<&[u8]> = vec![b"abcd", b"efgh"];
        let mut out: Vec<Vec<u8>> = vec![];
        assert!(e.encode(&shards, 0, &mut out).is_ok());
    }

    #[test]
    fn decoder_zero_returns_zero() {
        let mut d = SrFecDecoder;
        let mut shards: Vec<Option<Vec<u8>>> = vec![Some(vec![1, 2])];
        assert_eq!(d.recover(&mut shards, 1, 0).unwrap(), 0);
        let mut shards2: Vec<Option<Vec<u8>>> = vec![];
        assert_eq!(d.recover(&mut shards2, 0, 2).unwrap(), 0);
    }

    #[test]
    fn encoder_new_and_clone_debug() {
        let e = SrFecEncoder::new(0.1, 2.0, 50.0);
        let e2 = e.clone();
        assert_eq!(e2.parity_count(4, false), e.parity_count(4, false));
        let _ = format!("{:?}", e);
    }

    #[test]
    fn decoder_default_debug_clone() {
        let d = SrFecDecoder;
        let d2 = d.clone();
        let _ = (d, d2);
        let _ = format!("{:?}", SrFecDecoder);
    }
}
