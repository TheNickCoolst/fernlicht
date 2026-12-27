//! Client side of the sound: packets from the network to samples.

use std::collections::BTreeMap;

use sr_core::{AudioConfig, Result};

use crate::opus::OpusDecoder;
use crate::pcm::PcmQueue;

/// So much later sound may overtake a missing packet before it is given up, in ms.
const PATIENCE_MS: usize = 20;
/// Longer gaps are a pause of the host, not a loss, in ms.
const MAX_CONCEALED_MS: usize = 50;
/// Stereo samples in 10 ms.
const PIECE: usize = 960;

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
        // A long packet is needed at once: the sound breaks off without it.
        while self.waiting.len() > PATIENCE_MS / self.decoder.last_ms().max(1) {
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
        let most = (MAX_CONCEALED_MS / self.decoder.last_ms().max(1)).max(1) as u32;
        for _ in 0..seq.wrapping_sub(next).min(most) {
            self.play(&[]);
            self.concealed += 1;
        }
        self.next = Some(seq);
    }

    fn play(&mut self, data: &[u8]) {
        match self.decoder.decode(data) {
            Ok(frame) => {
                // The queue evens out what it can with every push.
                for piece in frame.data.as_chunks::<2>().0.chunks(PIECE) {
                    self.queue
                        .push(piece.iter().map(|b| i16::from_le_bytes(*b)));
                }
            }
            Err(e) => log::debug!("sound packet: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::OpusEncoder;
    use sr_core::AudioFrame;

    /// `ms` of a tone per packet.
    fn packets_of(ms: usize, n: usize) -> Vec<Vec<u8>> {
        let config = AudioConfig::default();
        let mut encoder = OpusEncoder::new(&config, 128_000).unwrap();
        encoder.set_frame_ms(ms as u8).unwrap();
        (0..n)
            .map(|i| {
                let bytes: Vec<u8> = (0..48 * ms)
                    .flat_map(|k| {
                        let t = (i * 48 * ms + k) as f32 / 48_000.0;
                        let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
                        [v.to_le_bytes(), v.to_le_bytes()].concat()
                    })
                    .collect();
                let frame = AudioFrame::new(0, 48_000, 2, bytes.into());
                encoder.encode(&frame).unwrap().unwrap()
            })
            .collect()
    }

    fn packets(n: usize) -> Vec<Vec<u8>> {
        packets_of(10, n)
    }

    const PACKET: usize = PIECE;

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
        let expected = (6 + 3 + 5) * PACKET;
        assert!(queue.len().abs_diff(expected) <= 20, "{}", queue.len());
    }

    #[test]
    fn long_packets_are_bridged_as_soon_as_a_later_one_is_here() {
        for (ms, later) in [(20, 2), (40, 1)] {
            let p = packets_of(ms, 6);
            let (per_packet, queue) = (ms / 10 * PACKET, PcmQueue::default());
            let mut r = AudioReceiver::new(queue.clone()).unwrap();
            // The second one is only late.
            for seq in [0usize, 1, 0] {
                r.packet(seq as u32, &p[seq]);
            }
            assert_eq!(queue.len(), 2 * per_packet, "{ms} ms");
            let mut out = vec![0; per_packet];
            queue.fill(&mut out);
            for k in 1..=later {
                assert_eq!(r.concealed(), 0, "{ms} ms: {k} of {later}");
                r.packet(2 + k as u32, &p[2 + k]);
            }
            assert_eq!(r.concealed(), 1, "{ms} ms");
            // A long gap is not filled up.
            r.packet(50, &p[4]);
            r.packet(51, &p[5]);
            let most = 1 + MAX_CONCEALED_MS / ms;
            assert_eq!(r.concealed() as usize, most, "{ms} ms");
        }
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
