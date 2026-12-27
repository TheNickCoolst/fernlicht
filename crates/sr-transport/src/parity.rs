//! More fragments than a frame has, so that it is complete without those that
//! get lost on the way.
//!
//! Asking for a lost fragment takes a round trip. Over a long way that is too
//! late for a picture that is due now. With parity the receiver calculates what
//! is missing instead, from any fragments of the same group.

use sr_fec::{Decoder, Encoder};

/// Data fragments in a group at most: the work for each grows with it.
const GROUP: usize = 48;
/// One more parity fragment has to save this part of the groups for each
/// fragment that the group has then: the picture gets coarser for it. Where data is
/// scarce that is more: now and then a picture may come late.
fn worth(sparing: bool) -> f64 {
    if sparing {
        0.1
    } else {
        0.02
    }
}

/// The number of groups that so many fragments are dealt to, one by one in
/// turn, so that a few lost in a row are of different groups.
fn groups(fragments: usize) -> usize {
    fragments.div_ceil(GROUP).max(1)
}

/// How many parity fragments are worth sending with a group of `data` fragments
/// when `loss_permille` of a thousand packets get lost, and whether to be `sparing`.
/// What is beyond repair has to be asked for, and until then the picture stands
/// still.
fn parity_for(data: usize, loss_permille: u16, sparing: bool) -> usize {
    let loss = f64::from(loss_permille.min(500)) / 1000.0;
    let helps = |parity: usize| {
        let all = data + parity;
        beyond_repair(all, parity, loss) * (all + 1) as f64 > worth(sparing)
    };
    (0..data).find(|&parity| !helps(parity)).unwrap_or(data)
}

/// The probability that more than `parity` of `all` fragments get lost.
fn beyond_repair(all: usize, parity: usize, loss: f64) -> f64 {
    let mut exactly = (1.0 - loss).powi(all as i32);
    let mut at_most = 0.0;
    for lost in 0..=parity {
        at_most += exactly;
        exactly *= (all - lost) as f64 / (lost + 1) as f64 * loss / (1.0 - loss);
    }
    1.0 - at_most
}

/// The part of what goes out that is parity, for video of `kbps` with `fps`
/// pictures a second. `sparing` as in [`TransportSender::be_sparing`].
///
/// [`TransportSender::be_sparing`]: crate::TransportSender::be_sparing
pub fn parity_share(kbps: u32, fps: u32, loss_permille: u16, sparing: bool) -> f64 {
    let kilobytes = f64::from(kbps) / 8.0 / f64::from(fps.max(1));
    let fragments = (kilobytes / 1.15).ceil().max(1.0) as usize;
    let data = fragments.div_ceil(groups(fragments));
    let parity = parity_for(data, loss_permille, sparing);
    parity as f64 / (data + parity) as f64
}

/// A parity fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Parity {
    pub group: usize,
    /// Which one of the group it is.
    pub row: usize,
    pub bytes: Vec<u8>,
}

impl Parity {
    /// The number that stands for `group` and `row` in the header.
    pub fn index(&self, fragments: usize) -> usize {
        self.row * groups(fragments) + self.group
    }

    pub fn from_index(index: usize, fragments: usize, bytes: &[u8]) -> Parity {
        let groups = groups(fragments);
        Parity {
            group: index % groups,
            row: index / groups,
            bytes: bytes.to_vec(),
        }
    }
}

/// The parity for a frame that goes out in fragments of `room` bytes.
pub(crate) fn encode(frame: &[u8], room: usize, loss_permille: u16, sparing: bool) -> Vec<Parity> {
    let fragments: Vec<&[u8]> = frame.chunks(room).collect();
    let groups = groups(fragments.len());
    let mut all = Vec::new();
    for group in 0..groups {
        let data: Vec<&[u8]> = fragments
            .iter()
            .skip(group)
            .step_by(groups)
            .copied()
            .collect();
        let rows = parity_for(data.len(), loss_permille, sparing);
        let longest = data.iter().map(|d| d.len()).max().unwrap_or(0);
        let mut bytes = vec![vec![0; longest]; rows];
        let mut out: Vec<&mut [u8]> = bytes.iter_mut().map(Vec::as_mut_slice).collect();
        let done =
            Encoder::new(data.len(), rows).and_then(|mut e| e.encode_packets(&data, &mut out));
        if rows > 0 && done.is_ok() {
            all.extend(bytes.into_iter().enumerate().map(|(row, bytes)| Parity {
                group,
                row,
                bytes,
            }));
        }
    }
    all
}

/// Fill in the fragments of `group` that are not `here`, if there is enough
/// parity. `frame` has `room` bytes for every fragment, with zeros after a
/// shorter one. Returns which ones it has filled in.
pub(crate) fn repair(
    frame: &mut [u8],
    room: usize,
    here: &[bool],
    parity: &[Parity],
    group: usize,
) -> Vec<usize> {
    let groups = groups(here.len());
    let members: Vec<usize> = (group..here.len()).step_by(groups).collect();
    let rows: Vec<&Parity> = parity.iter().filter(|p| p.group == group).collect();
    let missing: Vec<usize> = (0..members.len()).filter(|&k| !here[members[k]]).collect();
    let (Some(most), false) = (rows.iter().map(|p| p.row + 1).max(), missing.is_empty()) else {
        return Vec::new();
    };
    // A frame of a single short fragment has short parity as well.
    let length = rows[0].bytes.len().min(room);
    let mut filled = vec![vec![0; length]; missing.len()];
    let done = {
        let of = |k: usize| &frame[members[k] * room..][..length];
        let mut shards: Vec<(usize, &[u8])> = (0..members.len())
            .filter(|&k| here[members[k]])
            .map(|k| (k, of(k)))
            .collect();
        shards.extend(
            rows.iter()
                .map(|p| (members.len() + p.row, p.bytes.as_slice())),
        );
        let mut out: Vec<&mut [u8]> = filled.iter_mut().map(Vec::as_mut_slice).collect();
        Decoder::new(members.len(), most)
            .and_then(|mut d| d.reconstruct(length, &shards, &missing, &mut out))
    };
    if done.is_err() {
        return Vec::new(); // not enough yet
    }
    missing
        .iter()
        .zip(filled)
        .map(|(&k, bytes)| {
            frame[members[k] * room..][..length].copy_from_slice(&bytes);
            members[k]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: usize = 100;

    /// Lose the fragments `lost` of a frame of `len` bytes and repair it.
    fn survives(len: usize, loss_permille: u16, lost: &[usize], lost_parity: usize) -> bool {
        let frame: Vec<u8> = (0..len).map(|i| (i * 7 + i / 100) as u8).collect();
        let parity = encode(&frame, ROOM, loss_permille, false);
        let count = len.div_ceil(ROOM);
        let parity: Vec<Parity> = parity
            .iter()
            .skip(lost_parity)
            .map(|p| Parity::from_index(p.index(count), count, &p.bytes))
            .collect();
        let mut here = vec![true; count];
        let mut got = frame.clone();
        got.resize(count * ROOM, 0);
        for &i in lost {
            here[i] = false;
            got[i * ROOM..(i + 1) * ROOM].fill(0);
        }
        for group in 0..groups(count) {
            for i in repair(&mut got, ROOM, &here, &parity, group) {
                here[i] = true;
            }
        }
        got.truncate(len);
        here.iter().all(|&h| h) && got == frame
    }

    #[test]
    fn a_frame_survives_the_loss_of_some_fragments() {
        // 25 fragments, the last one short, and 5 of parity.
        assert_eq!(encode(&[1; 2_430], ROOM, 30, false).len(), 5);
        for lost in [&[0][..], &[24], &[3, 4, 24], &[0, 1, 2, 3, 4]] {
            assert!(survives(2_430, 30, lost, 0), "{lost:?}");
        }
        assert!(survives(2_430, 30, &[7], 4), "parity may get lost too");
        assert!(!survives(2_430, 30, &[7, 8], 4));
        assert!(!survives(2_430, 30, &[1, 2, 3, 4, 5, 6], 0));
        // A single fragment, shorter than the others would be.
        assert!(survives(42, 30, &[0], 0));
    }

    #[test]
    fn large_frames_are_split_into_groups() {
        // Nine in a row, dealt to five groups.
        assert!(survives(20_050, 30, &(60..69).collect::<Vec<_>>(), 0));
        assert_eq!(groups(201), 5);
    }

    #[test]
    fn without_loss_there_is_no_parity() {
        assert!(encode(&[1; 5_000], ROOM, 0, false).is_empty());
        assert_eq!(parity_share(3_000, 60, 0, false), 0.0);
    }

    #[test]
    fn parity_is_worth_what_it_takes() {
        // Data fragments, lost of a thousand, parity.
        let known = [
            (1, 1, 0),
            (1, 20, 1),
            (4, 1, 0),
            (12, 1, 1),
            (12, 5, 2),
            (30, 1, 1),
            (30, 10, 3),
            (30, 50, 7),
        ];
        for (data, loss, parity) in known {
            assert_eq!(
                parity_for(data, loss, false),
                parity,
                "{data} fragments, {loss} of 1000 lost"
            );
        }
        assert_eq!(
            parity_for(2, 1000, false),
            2,
            "never more than twice as much"
        );
        assert_eq!(parity_share(3_000, 60, 10, false), 1.0 / 7.0);
        assert!(parity_share(15_000, 60, 10, false) < 0.11);
        // Hardly ever beyond repair, and the more it takes, the more so.
        for data in 1..=GROUP {
            for (loss, sparing) in [1, 3, 10, 30, 100]
                .iter()
                .flat_map(|l| [(*l, false), (*l, true)])
            {
                let parity = parity_for(data, loss, sparing);
                let left = beyond_repair(data + parity, parity, f64::from(loss) / 1000.0);
                assert!(
                    parity == data || left * (data + parity + 1) as f64 <= worth(sparing),
                    "{data} {loss}"
                );
            }
        }
    }

    #[test]
    fn where_data_is_scarce_few_losses_are_asked_for_instead() {
        // Pictures of 600 kbit/s with 20 a second take four packets each, and one or two
        // more with parity.
        let share = |loss, sparing| parity_share(600, 20, loss, sparing);
        assert_eq!((share(3, false), share(3, true)), (0.2, 0.0));
        assert_eq!((share(20, false), share(20, true)), (1.0 / 3.0, 0.2));
        // One picture in a hundred comes late for that.
        assert!(beyond_repair(4, 0, 0.003) < 0.012);
        for data in 1..=GROUP {
            for loss in [1, 3, 10, 30, 100] {
                assert!(parity_for(data, loss, true) <= parity_for(data, loss, false));
            }
        }
    }
}
