//! A picture as good as the original, where the line has room for it.
//!
//! Left to itself, the host spends as little data as it can: what moves is
//! softer than the original. Over a cable that is not worth it. Data costs
//! nothing there but the moment that it takes to come through.
//!
//! Judged with VMAF on four recorded games while everything moves: 87 of 100
//! points with what the host spends by itself, 50 to 90 kbit for each picture,
//! and 99 with 140 to 460 kbit.

/// Answers that take no longer than this come over a cable: there it is 0.3 to
/// 1.5 ms, even with a busy PC, over Wi-Fi 5 to 10 ms.
pub const QUICK_US: u32 = 1_500;

/// For each picture. It takes 0.7 ms at 1 Gbit/s, and to decode a millisecond
/// more than a small one.
const PICTURE_KBIT: u32 = 625;

/// A stream that began on a cable gets along with this on any other way, and
/// with no more than this part of what a slow cable carries.
const BESIDE_KBPS: f64 = 25_000.0;
const SHARE: f64 = 0.3;
/// It changes by this part at least, or it would come and go all the time.
const WORTH_IT: f64 = 0.2;

/// Whether the host answered as quickly as over a cable. Not every time: a game
/// may keep it busy.
pub fn is_quick(times: &[Option<u32>]) -> bool {
    let quick = times.iter().flatten().filter(|&&us| us <= QUICK_US).count();
    quick > 0 && quick * 3 >= times.len()
}

/// The data rate to ask for in kbit/s.
pub fn kbps(fps: u8) -> u32 {
    let fps = if fps == 0 { 60 } else { fps.into() };
    PICTURE_KBIT * fps
}

/// The most of `asked` that the line should have to carry at the moment, if not
/// all: whether it is as `quick` as a cable, and at which `speed` the packets of
/// a picture come in, if known. All in kbit/s. `before` is what it was so far.
pub fn ceiling(asked: u32, quick: bool, speed: Option<f64>, before: Option<f64>) -> Option<f64> {
    let asked = f64::from(asked);
    let most = match speed {
        _ if !quick => BESIDE_KBPS,
        // Then a picture takes a third of the time until the next one, at most.
        Some(kbps) => kbps * SHARE,
        None => return before,
    };
    let old = before.unwrap_or(asked);
    if (most - old).abs() < old * WORTH_IT {
        return before;
    }
    (most < asked).then_some(most)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(us: &[u32]) -> Vec<Option<u32>> {
        us.iter().map(|&us| (us > 0).then_some(us)).collect()
    }

    #[test]
    fn a_cable_is_told_from_wifi() {
        // All of these are from one Mac and one PC, a game running there.
        let cable: [&[u32]; 4] = [
            &[2503, 603, 454, 808, 442, 1213, 1509, 759, 584, 687, 415],
            &[1564, 1008, 489, 767, 1424, 440, 545, 386, 449, 457, 1291],
            &[1297, 298, 406, 722, 715, 650, 1200, 432, 541, 595, 690],
            &[5474, 6792, 1303, 4335, 695, 693],
        ];
        for times in cable {
            assert!(is_quick(&answers(times)), "{times:?}");
        }
        let wifi: [&[u32]; 4] = [
            &[
                8020, 6516, 4521, 5106, 6156, 6142, 10084, 6673, 4861, 5766, 6305,
            ],
            &[
                9615, 12340, 10399, 16544, 16811, 13907, 0, 0, 23685, 1744, 6094,
            ],
            &[
                9645, 12348, 10693, 16954, 7312, 13846, 0, 0, 23606, 1570, 6425,
            ],
            &[5952, 5939, 5213, 0, 0, 0, 2952, 8539, 6774, 7675, 5509],
        ];
        for times in wifi {
            assert!(!is_quick(&answers(times)), "{times:?}");
        }
        // One lucky answer is not enough, and none at all even less.
        assert!(!is_quick(&answers(&[900, 6516, 4521, 5106, 6156, 6142])));
        assert!(!is_quick(&[]) && !is_quick(&[None; 11]));
    }

    #[test]
    fn a_better_picture_needs_a_better_line() {
        assert_eq!(kbps(144), 90_000);
        assert_eq!(kbps(0), kbps(60));

        assert_eq!(ceiling(90_000, true, None, None), None);
        assert_eq!(ceiling(90_000, true, Some(850_000.0), None), None);
        // 100 Mbit/s: the answers are as quick, the pictures are not.
        let slow = ceiling(90_000, true, Some(95_000.0), None).unwrap();
        assert!((25_000.0..32_000.0).contains(&slow), "{slow}");
        assert_eq!(
            ceiling(90_000, false, Some(400_000.0), None),
            Some(BESIDE_KBPS)
        );
        // Then the line gets faster, a little or a lot, or stands still.
        assert_eq!(
            ceiling(90_000, true, Some(100_000.0), Some(slow)),
            Some(slow)
        );
        for before in [BESIDE_KBPS, slow, 76_000.0, 89_000.0] {
            assert_eq!(ceiling(90_000, true, Some(400_000.0), Some(before)), None);
            assert_eq!(ceiling(90_000, true, None, Some(before)), Some(before));
        }
        // Whoever wants fewer pictures needs less anyway.
        assert_eq!(ceiling(kbps(30), false, None, None), None);
    }

    #[test]
    fn a_line_at_the_edge_does_not_change_the_picture_all_the_time() {
        let mut most = None;
        let mut changes = 0;
        for i in 0..100 {
            let speed = 260_000.0 + if i % 2 == 0 { 20_000.0 } else { -25_000.0 };
            let next = ceiling(90_000, true, Some(speed), most);
            changes += u32::from(next != most);
            most = next;
        }
        assert!(changes <= 1, "{changes} changes, {most:?}");
    }
}
