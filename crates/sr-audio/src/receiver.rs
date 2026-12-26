//! Client side of the sound: packets from the network to samples.

use std::collections::BTreeMap;

use sr_core::{AudioConfig, Result};

use crate::opus::OpusDecoder;
use crate::pcm::PcmQueue;

/// Packets that may overtake a missing one before it is given up.
const REORDER: usize = 2;
/// Longer gaps are a pause of the host, not a loss.
const MAX_CONCEALED: u32 = 5;

/// Puts packets in order, decodes them and conceals losses.
pub struct AudioReceiver {
    decoder: OpusDecoder,
    queue: PcmQueue,
    next: Option<u32>,
    waiting: BTreeMap<u32, Vec<u8>>,
    concealed: u32,
}

impl AudioReceiver {
    /// Decoded samples go to `queue`.
    pub fn new(queue: PcmQueue) -> Result<AudioReceiver> {
        Ok(AudioReceiver {
            decoder: OpusDecoder::new(&AudioConfig::default())?,
            queue,
            next: None,
            waiting: BTreeMap::new(),
            concealed: 0,
        })
    }

    /// How many packets never came and were made up for.
    pub fn concealed(&self) -> u32 {
        self.concealed
    }

    /// Take in one packet.
    pub fn packet(&mut self, seq: u32, data: &[u8]) {
        let next = *self.next.get_or_insert(seq);
        let ahead = seq.wrapping_sub(next) as i32;
        if ahead < 0 {
            if ahead < -1000 {
                // The host started over.
                self.waiting.clear();
                self.next = Some(seq);
            } else {
                return; // late or repeated
            }
        }
        self.waiting.insert(seq, data.to_vec());
        self.drain();
        while self.waiting.len() > REORDER {
            self.conceal();
            self.drain();
        }
    }

    fn drain(&mut self) {
        while let Some(next) = self.next {
            let Some(data) = self.waiting.remove(&next) else {
                return;
            };
            self.next = Some(next.wrapping_add(1));
            self.play(&data);
        }
    }

    /// Bridge the gap before the oldest waiting packet.
    fn conceal(&mut self) {
        let (Some(next), Some(&seq)) = (self.next, self.waiting.keys().next()) else {
            return;
        };
        for _ in 0..seq.wrapping_sub(next).min(MAX_CONCEALED) {
            self.play(&[]);
            self.concealed += 1;
        }
        self.next = Some(seq);
    }

    fn play(&mut self, data: &[u8]) {
        match self.decoder.decode(data) {
            Ok(frame) => self.queue.push(
                frame
                    .data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b)),
            ),
            Err(e) => log::debug!("sound packet: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::OpusEncoder;
    use sr_core::AudioFrame;

    /// 10 ms of a tone per packet.
    fn packets(n: usize) -> Vec<Vec<u8>> {
        let config = AudioConfig::default();
        let mut encoder = OpusEncoder::new(&config, 128_000).unwrap();
        (0..n)
            .map(|i| {
                let bytes: Vec<u8> = (0..480)
                    .flat_map(|k| {
                        let t = (i * 480 + k) as f32 / 48_000.0;
                        let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
                        [v.to_le_bytes(), v.to_le_bytes()].concat()
                    })
                    .collect();
                let frame = AudioFrame::new(0, 48_000, 2, bytes.into());
                encoder.encode(&frame).unwrap().unwrap()
            })
            .collect()
    }

    const PACKET: usize = 960;

    #[test]
    fn reordered_and_repeated_packets_play_once_in_order() {
        let p = packets(5);
        let queue = PcmQueue::default();
        let mut r = AudioReceiver::new(queue.clone()).unwrap();
        for seq in [0usize, 2, 1, 1, 0, 3, 4, 4] {
            r.packet(seq as u32, &p[seq]);
        }
        assert_eq!(queue.len(), 5 * PACKET);
        let peak = queue.take_peak();
        assert!((10_000..14_000).contains(&peak), "{peak}");
    }

    #[test]
    fn a_lost_packet_is_bridged_and_a_long_gap_is_not_filled() {
        let p = packets(8);
        let queue = PcmQueue::default();
        let mut r = AudioReceiver::new(queue.clone()).unwrap();
        for seq in [0usize, 1, 3, 4, 5] {
            r.packet(seq as u32, &p[seq]);
        }
        assert_eq!((queue.len(), r.concealed()), (6 * PACKET, 1));
        for (i, seq) in [900u32, 901, 902].into_iter().enumerate() {
            r.packet(seq, &p[i]);
        }
        // The queue sheds single frames when it is this full.
        let expected = (6 + 3 + MAX_CONCEALED as usize) * PACKET;
        assert!(queue.len().abs_diff(expected) <= 20, "{}", queue.len());
    }

    #[test]
    fn a_host_that_starts_over_is_heard() {
        let p = packets(2);
        let queue = PcmQueue::default();
        let mut r = AudioReceiver::new(queue.clone()).unwrap();
        r.packet(5000, &p[0]);
        r.packet(0, &p[0]);
        r.packet(1, &p[1]);
        assert_eq!(queue.len(), 3 * PACKET);
        r.packet(2, &[0xFF; 3]);
    }
}
