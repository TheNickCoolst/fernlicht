//! Sound packets that get lost on the way.
//!
//! Each one holds only 10 ms, and the listener waits for it hardly longer than
//! that. So there are two ways to make up for a loss: with a short way to the
//! peer the packet is asked for again as soon as a later one is here, otherwise
//! every packet is sent twice where more than a few get lost.

use std::collections::VecDeque;

/// How many of the latest packets can be sent again.
const KEPT: usize = 8;
/// A packet goes out for the second time after this many others: losses often
/// come in a row. It is also how many later ones may arrive before the listener
/// gives it up.
pub(crate) const APART: u32 = 2;
/// Below so many lost of a thousand packets that is not worth it: hardly anybody
/// hears a single gap. Where data is scarce, there may be a few more of them.
pub(crate) fn twice_from(sparing: bool) -> u16 {
    if sparing {
        15
    } else {
        3
    }
}
/// With a longer round trip the answer comes too late.
const SHORT_WAY_US: u64 = 15_000;
/// More than this in a row is a pause, not a loss.
const LONGEST_GAP: i32 = 5;
/// An answer may take this much longer than the round trip.
const SPARE_US: u64 = 2_000;

/// The latest packets as they were sent, with their numbers.
#[derive(Default)]
pub(crate) struct SoundSent(VecDeque<(u32, Vec<u8>)>);

impl SoundSent {
    pub fn keep(&mut self, number: u32, packet: Vec<u8>) {
        if self.0.len() >= KEPT {
            self.0.pop_front();
        }
        self.0.push_back((number, packet));
    }

    pub fn get(&self, number: u32) -> Option<&[u8]> {
        self.0
            .iter()
            .find(|(n, _)| *n == number)
            .map(|(_, packet)| &packet[..])
    }
}

struct Missing {
    number: u32,
    asked: u32,
    ask_us: u64,
}

/// The packets that a later one has overtaken.
#[derive(Default)]
pub(crate) struct SoundGaps {
    next: Option<u32>,
    missing: Vec<Missing>,
}

impl SoundGaps {
    /// Packet `number` is here.
    pub fn here(&mut self, now: u64, number: u32) {
        let next = self.next.unwrap_or(number);
        let ahead = number.wrapping_sub(next) as i32;
        if (-1000..0).contains(&ahead) {
            self.missing.retain(|m| m.number != number);
            return;
        }
        if (0..=LONGEST_GAP).contains(&ahead) {
            let gap = (0..ahead as u32).map(|k| next.wrapping_add(k));
            self.missing.extend(gap.map(|number| Missing {
                number,
                asked: 0,
                ask_us: now,
            }));
        }
        self.missing
            .retain(|m| number.wrapping_sub(m.number) <= APART);
        self.next = Some(number.wrapping_add(1));
    }

    /// Whether to ask for a packet now, and for which. Call until it is none.
    pub fn ask(&mut self, now: u64, rtt_us: u64) -> Option<u32> {
        if rtt_us > SHORT_WAY_US {
            return None;
        }
        let m = self
            .missing
            .iter_mut()
            .find(|m| m.asked < 2 && m.ask_us <= now)?;
        m.asked += 1;
        m.ask_us = now + rtt_us + SPARE_US;
        Some(m.number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gap_is_asked_for_twice_at_most() {
        let mut gaps = SoundGaps::default();
        gaps.here(0, 7);
        assert_eq!(gaps.ask(0, 5_000), None);
        gaps.here(20_000, 9);
        assert_eq!(gaps.ask(20_000, SHORT_WAY_US + 1), None, "too far away");
        assert_eq!(
            (gaps.ask(20_000, 5_000), gaps.ask(20_000, 5_000)),
            (Some(8), None)
        );
        assert_eq!(
            (gaps.ask(26_999, 5_000), gaps.ask(27_000, 5_000)),
            (None, Some(8))
        );
        assert_eq!(gaps.ask(90_000, 5_000), None);
    }

    #[test]
    fn what_came_after_all_or_is_too_old_is_not_asked_for() {
        let mut gaps = SoundGaps::default();
        gaps.here(0, u32::MAX - 1);
        gaps.here(10_000, 0);
        gaps.here(11_000, u32::MAX);
        assert_eq!(gaps.ask(11_000, 0), None);
        gaps.here(20_000, 2);
        gaps.here(30_000, 4);
        assert_eq!(
            (gaps.ask(30_000, 0), gaps.ask(30_000, 0)),
            (Some(3), None),
            "not 1 any more"
        );
        gaps.here(40_000, 400);
        assert_eq!(gaps.ask(40_000, 0), None, "a pause");
    }

    #[test]
    fn only_the_latest_are_kept() {
        let mut sent = SoundSent::default();
        for number in 0..20u32 {
            sent.keep(number, vec![number as u8]);
        }
        assert_eq!(
            (sent.get(19), sent.get(12), sent.get(11)),
            (Some(&[19][..]), Some(&[12][..]), None)
        );
    }
}
