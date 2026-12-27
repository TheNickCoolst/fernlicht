//! Puts video frames back together and hands them out in order.
//!
//! A video stream only decodes when every frame arrives exactly once and in
//! the order it was encoded. So a frame is handed out after its predecessor
//! was, or after that one is given up, and fragments of frames that are
//! already dealt with are ignored (resent fragments often arrive twice).
//! Frame ids are consecutive, which also makes a frame visible of which not a
//! single fragment arrived.
//!
//! What is missing is asked for again. That takes a round trip and room on the
//! line, so it only goes on as long as it is worth it: when sending all of it
//! again takes longer than a keyframe, or when one frame is gone already, a
//! keyframe is what helps, and nothing before it is waited for.

use std::collections::VecDeque;

use crate::buffer::{BufferPool, PooledBuf};
use crate::config::TransportConfig;
use crate::least::Least;
use crate::parity::{self, Parity};
use crate::wire::{Header, Kind, FLAG_KEYFRAME, HEADER_LEN};
use crate::{AssembledFrame, FrameLost, TransportEvent};

/// Largest frame accepted, in fragments (about 4.7 MB at the default MTU).
const MAX_FRAGMENTS: usize = 4096;
/// An id this far behind is not a late packet but a sender that started over.
const RESTART_DISTANCE: i32 = 1 << 16;
/// A frame that has not come in by then is of no use, even if more of it keeps
/// coming.
const LONGEST_US: u64 = 2_000_000;
/// Between two fragments of a frame, until the line has shown how fast it is.
const FIRST_GAP_US: u64 = 10_000;
/// No line that carries video at all takes this long for one fragment. Then it
/// stood still for a moment, as a radio does that visits another channel.
const STILL_US: u64 = 40_000;
/// Sound comes every 10 ms. When nothing at all came for this long, then hardly
/// because there was nothing to send.
const SILENT_US: u64 = 12_000;
/// What came just before and what comes just after arrives within this time.
const BACK_US: u64 = 30_000;
/// The speed of the line is that of about this long. It is time and not a number
/// of fragments, so that one break of a fast line does not make it a slow one.
const PACE_US: f64 = 20_000.0;
/// When sending again takes longer than this, a new keyframe is quicker. No more
/// than that is asked for at a time, or the answers would fill the line.
const REPAIR_US: u64 = 100_000;
/// About the fragments of a small keyframe: that many are always all right.
const FEW_FRAGMENTS: usize = 40;
/// No round trip within a house takes this long.
const LONG_WAY_US: u64 = 15_000;

/// Fragments to ask for again. No `missing` indices: the whole frame.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resend {
    pub frame_id: u32,
    pub missing: Vec<u16>,
}

/// One fragment of a frame.
#[derive(Clone, Copy)]
struct Part {
    here: bool,
    /// When to ask for it, [`NOT_YET`] while nothing says that it is missing, or
    /// when it was asked for last.
    ask_us: u64,
    asked: u32,
}

const NOT_YET: u64 = u64::MAX;

struct Slot {
    pts_us: u64,
    keyframe: bool,
    /// Empty while nothing of the frame has arrived.
    parts: Vec<Part>,
    missing: usize,
    /// Fragments below this index should be here already.
    highest: usize,
    data: Option<PooledBuf>,
    parity: Vec<Parity>,
    len: usize,
    /// When the frame was first seen or noticed to be missing.
    first_us: u64,
    /// When its last new fragment arrived.
    last_us: u64,
    /// When something came that was sent later: this one should be here by then.
    passed_us: Option<u64>,
    /// The number that the sender gave to the next packet after the fragments.
    next_seq: Option<u32>,
    /// How often the whole frame was asked for, while there was nothing of it.
    nacks: u32,
    /// When that was last.
    ask_us: u64,
}

impl Slot {
    fn new(now: u64) -> Slot {
        Slot {
            pts_us: 0,
            keyframe: false,
            parts: Vec::new(),
            missing: 0,
            highest: 0,
            data: None,
            parity: Vec::new(),
            len: 0,
            first_us: now,
            last_us: now,
            passed_us: None,
            next_seq: None,
            nacks: 0,
            ask_us: NOT_YET,
        }
    }

    fn complete(&self) -> bool {
        self.missing == 0 && !self.parts.is_empty()
    }

    /// Whether everything that is missing was asked for `most` times and is `lost`.
    fn asked_enough(&self, most: u32, lost: impl Fn(u64) -> bool) -> bool {
        if self.parts.is_empty() {
            return self.nacks >= most && lost(self.ask_us);
        }
        self.parts
            .iter()
            .all(|p| p.here || p.asked >= most && lost(p.ask_us))
    }
}

/// Reassembly state of one video stream.
pub(crate) struct Reassembly {
    /// Payload bytes of every fragment but the last.
    frag_payload: usize,
    max_frames: usize,
    deadline_us: u64,
    nack_first_us: u64,
    nack_interval_us: u64,
    max_nacks: u32,
    /// Id of the first slot, i.e. of the next frame to hand out.
    next_id: Option<u32>,
    slots: VecDeque<Slot>,
    /// The usual time between two fragments of a frame, with all pauses: how long
    /// to wait for the next one.
    gap_us: u64,
    /// How much later than expected something may come that is not lost: the end of
    /// a frame, or an answer. Wi-Fi takes a break after every few fragments, and
    /// other radios nearby may use it. Longer whenever that was asked for in vain,
    /// and shorter when it was not.
    patience_us: u64,
    /// How long the last fragments took to come, apart from when the line stood
    /// still and from what was asked for, and how many they were: its speed. Wi-Fi
    /// brings many at once.
    busy_us: f64,
    came: f64,
    /// The age of fragments that did not have to wait on the way.
    youngest: Least,
    /// How long they have to wait now, because there is more than the line
    /// carries. What is asked for has to wait as well.
    behind_us: u64,
    /// When the last fragment that was made would have come without any wait. All
    /// keep their order on the way: what should have come before is lost.
    newest_us: i64,
    /// A frame is gone, and what follows is of no use up to the next keyframe.
    broken: bool,
    /// The number of fragments of the last frame that came in.
    usual_parts: usize,
    /// When parity came last. Then a hole may yet close without a request.
    parity_us: Option<u64>,
    /// When anything came last, video or not, and when something came again after
    /// the line had stood still.
    heard_us: u64,
    back_us: Option<u64>,
    /// The shortest round trip.
    rtt_us: u64,
}

impl Reassembly {
    pub fn new(cfg: &TransportConfig, tag_overhead: usize) -> Reassembly {
        Reassembly {
            frag_payload: cfg.mtu.saturating_sub(HEADER_LEN + tag_overhead).max(64),
            max_frames: cfg.max_inflight_frames.max(1),
            deadline_us: cfg.frame_deadline_ms * 1000,
            nack_first_us: cfg.nack_first_delay_us,
            nack_interval_us: cfg.nack_interval_us,
            max_nacks: cfg.max_nacks,
            next_id: None,
            slots: VecDeque::new(),
            gap_us: FIRST_GAP_US,
            busy_us: FIRST_GAP_US as f64,
            came: 1.0,
            patience_us: cfg.nack_first_delay_us,
            youngest: Least::new(10_000_000),
            behind_us: 0,
            newest_us: i64::MIN,
            broken: false,
            usual_parts: 1,
            parity_us: None,
            heard_us: 0,
            back_us: None,
            rtt_us: 0,
        }
    }

    /// Take note that something came, whatever it is. To be called before
    /// [`insert`](Self::insert).
    pub fn heard(&mut self, now: u64) {
        if self.heard_us > 0 && now >= self.heard_us + STILL_US {
            self.back_us = Some(now);
        }
        self.heard_us = now;
    }

    /// Everything comes another way from now on, with a round trip of `rtt_us`.
    /// What is missing was lost on the old one, and how long anything takes has to
    /// be learned anew.
    pub fn new_way(&mut self, now: u64, rtt_us: u64) {
        if rtt_us >= LONG_WAY_US {
            // Hardly as fast as the old one, and nobody wants to find that out by
            // asking for all that is missing.
            (self.gap_us, self.busy_us, self.came) = (FIRST_GAP_US, FIRST_GAP_US as f64, 1.0);
        }
        self.youngest = Least::new(10_000_000);
        self.newest_us = i64::MIN;
        self.behind_us = 0;
        self.back_us = Some(now);
        self.heard_us = now;
    }

    /// Take note of sound with the number `seq` of its sender. Nothing can be sent
    /// while a frame goes out, so all that has a lower number was sent before.
    pub fn sound(&mut self, now: u64, seq: u32) {
        let before = |s: &&mut Slot| {
            s.next_seq
                .is_some_and(|next| seq.wrapping_sub(next) as i32 >= 0)
        };
        for slot in self.slots.iter_mut().filter(before) {
            slot.passed_us.get_or_insert(now);
        }
    }

    /// An idle sender reports its last frame in a ping. Make a missing tail
    /// visible to the normal NACK and loss timers, even if no fragment arrived.
    pub fn video_sent(&mut self, now: u64, last: u32, out: &mut dyn FnMut(TransportEvent)) {
        // Before the first frame the viewer already asks for a keyframe.
        let Some(first) = self.next_id else { return };
        let ahead = last.wrapping_sub(first) as i32;
        if ahead < 0 || (ahead as usize) < self.slots.len() {
            return;
        }
        if ahead as usize >= self.max_frames {
            // A whole window was missed. One loss report suffices.
            self.slots.clear();
            self.broken = true;
            self.next_id = Some(last.wrapping_add(1));
            out(TransportEvent::FrameLost(FrameLost {
                frame_id: last,
                keyframe: false,
                missing: ahead as u32 + 1,
            }));
            return;
        }
        while self.slots.len() <= ahead as usize {
            self.slots.push_back(Slot::new(now));
        }
    }

    /// Take in one fragment, or one of parity, and hand out every frame that is
    /// ready now.
    pub fn insert(
        &mut self,
        now: u64,
        h: &Header,
        payload: &[u8],
        pool: &BufferPool,
        out: &mut dyn FnMut(TransportEvent),
    ) {
        let index = usize::from(h.frag_index);
        let count = usize::from(h.frag_count);
        let is_parity = h.kind == Kind::VideoParity;
        if (index >= count && !is_parity)
            || count == 0
            || count > MAX_FRAGMENTS
            || payload.len() > self.frag_payload
        {
            return;
        }
        let first = *self.next_id.get_or_insert(h.frame_id);
        let mut ahead = h.frame_id.wrapping_sub(first) as i32;
        if ahead <= -RESTART_DISTANCE {
            self.slots.clear();
            self.next_id = Some(h.frame_id);
            self.newest_us = i64::MIN;
            ahead = 0;
        }
        if let Some(least) = self.youngest.get() {
            self.newest_us = self.newest_us.max(h.pts_us as i64 + least);
        }
        if ahead < 0 {
            return; // already handed out or given up
        }
        let mut ahead = ahead as usize;
        // Make room: the frames at the front have waited longest.
        while ahead >= self.max_frames {
            if self.slots.is_empty() {
                // A gap wider than the window: one loss stands for all of it.
                out(TransportEvent::FrameLost(FrameLost {
                    frame_id: h.frame_id.wrapping_sub(1),
                    keyframe: false,
                    missing: ahead as u32,
                }));
                self.next_id = Some(h.frame_id);
                ahead = 0;
            } else {
                let before = self.slots.len();
                self.give_up_front(out);
                self.hand_out(out);
                ahead -= before - self.slots.len();
            }
        }
        while self.slots.len() <= ahead {
            self.slots.push_back(Slot::new(now));
        }

        for slot in self.slots.range_mut(..ahead) {
            slot.passed_us.get_or_insert(now);
        }
        let settle = self.settle_us(now);
        let slot = &mut self.slots[ahead];
        if slot.parts.is_empty() {
            // If the whole of it was asked for, all the others are on their way too.
            let asked = slot.nacks.min(1);
            slot.parts = vec![
                Part {
                    here: false,
                    ask_us: slot.ask_us,
                    asked
                };
                count
            ];
            slot.missing = count;
            let mut data = pool.checkout(count * self.frag_payload);
            data.resize(count * self.frag_payload, 0);
            slot.data = Some(data);
        }
        if slot.parts.len() != count {
            return;
        }
        slot.keyframe |= h.flags & FLAG_KEYFRAME != 0;
        slot.pts_us = h.pts_us;
        if is_parity {
            self.parity_us = Some(now);
            slot.len = (h.aux as usize).min(count * self.frag_payload);
            let one = Parity::from_index(index, count, payload);
            if slot.complete() || slot.parity.contains(&one) {
                return;
            }
            slot.last_us = now;
            slot.parity.push(one);
        } else {
            if slot.parts[index].here {
                return;
            }
            slot.next_seq = Some(h.seq.wrapping_add((count - index) as u32));
            let start = index * self.frag_payload;
            if let Some(data) = &mut slot.data {
                data[start..start + payload.len()].copy_from_slice(payload);
            }
            if index + 1 == count {
                slot.len = start + payload.len();
            }
            // One that was sent again says nothing about the line.
            if index == slot.highest {
                let age = now as i64 - h.pts_us as i64;
                self.youngest.add(now, age);
                let waited = age - self.youngest.get().unwrap_or(age);
                self.behind_us = (waited as u64).min(LONGEST_US);
                if index > 0 {
                    let gap = (now - slot.last_us).min(100_000);
                    // If it was asked for, this is the answer, unless that cannot be
                    // here so soon.
                    let Part { asked, ask_us, .. } = slot.parts[index];
                    let in_vain = asked > 0 && now < ask_us + self.rtt_us * 7 / 8;
                    let answer = asked > 0 && !(in_vain && asked == 1);
                    // One pause may well be followed by another.
                    let weight = if gap > self.gap_us && !answer { 2 } else { 8 };
                    self.gap_us = (self.gap_us * (weight - 1) + gap) / weight;
                    if in_vain {
                        let late = if asked == 1 {
                            gap
                        } else {
                            self.patience_us + now - ask_us
                        };
                        self.patience_us = self.patience_us.max((late * 5 / 4).min(STILL_US));
                    }
                    if gap < STILL_US && !answer {
                        self.busy_us += gap as f64;
                        self.came += 1.0;
                        if self.busy_us > PACE_US {
                            self.busy_us /= 2.0;
                            self.came /= 2.0;
                        }
                    }
                }
            }
            slot.parts[index].here = true;
            slot.missing -= 1;
            slot.last_us = now;
            if index >= slot.highest {
                // Those before it should be here already, or come very soon,
                // unless parity makes up for them at the end of the frame.
                let parity = self.parity_us.is_some_and(|t| now - t < 1_000_000);
                for part in &mut slot.parts[slot.highest..index] {
                    if !parity && part.asked == 0 {
                        part.ask_us = part.ask_us.min(now + settle);
                    }
                }
                slot.highest = index + 1;
            }
        }
        if !slot.parity.is_empty() && !slot.complete() {
            let here: Vec<bool> = slot.parts.iter().map(|p| p.here).collect();
            let group = Parity::from_index(index, count, &[]).group;
            let filled = slot.data.as_mut().map_or(Vec::new(), |data| {
                parity::repair(data, self.frag_payload, &here, &slot.parity, group)
            });
            slot.missing -= filled.len();
            for k in filled {
                slot.parts[k].here = true;
            }
        }

        if slot.complete() {
            // Nothing before a complete keyframe is needed any more.
            if slot.keyframe {
                for _ in 0..ahead {
                    self.give_up_front(out);
                }
            }
            self.hand_out(out);
        }
    }

    /// How long fragments may take to overtake each other. What is missing after
    /// the line stood still is lost: there was no room for it to wait.
    fn settle_us(&self, now: u64) -> u64 {
        let back = self.back_us.is_some_and(|at| now - at < BACK_US);
        if back {
            0
        } else {
            self.nack_first_us
        }
    }

    /// How many fragments the line can bring again without taking too long.
    fn repairable(&self) -> usize {
        FEW_FRAGMENTS.max((REPAIR_US as f64 * self.came / self.busy_us.max(1.0)) as usize)
    }

    /// How many frames to give up because a new keyframe helps sooner than all
    /// that is missing: all before the last keyframe that is coming in, or
    /// before the newest frame.
    fn too_much_missing(&self) -> usize {
        let from = self
            .slots
            .iter()
            .rposition(|s| s.keyframe)
            .unwrap_or(self.slots.len().max(1) - 1);
        let missing: usize = self
            .slots
            .iter()
            .take(from)
            .map(|s| match s.parts.len() {
                0 => self.usual_parts,
                _ => s.missing,
            })
            .sum();
        if missing > self.repairable() {
            from
        } else {
            0
        }
    }

    /// Give up overdue frames and report what to ask for again.
    pub fn poll(
        &mut self,
        now: u64,
        rtt_us: u64,
        out: &mut dyn FnMut(TransportEvent),
        resend: &mut dyn FnMut(Resend),
    ) {
        self.rtt_us = rtt_us;
        // What was asked for is lost if something that left the host later is here,
        // and only then: asking for it again while it waits on the way would make
        // the wait even longer. A request cannot leave either while the line stands
        // still. Without any newer video there is only the time to go by.
        let interval = self.nack_interval_us.max(rtt_us * 5 / 4);
        let back = self.back_us.unwrap_or(0);
        let silent = now.saturating_sub(self.heard_us) >= SILENT_US;
        let (newest, spare) = (self.newest_us, self.behind_us + self.patience_us);
        let lost = |asked_us: u64| {
            let due_us = asked_us.max(back) + interval;
            newest >= due_us as i64 || !silent && now >= due_us + spare
        };
        // A lost frame freezes the picture until the next keyframe, which takes
        // longer than another request, even over a slow path.
        let deadline = self.deadline_us.max(4 * (interval + self.behind_us));
        // Fragments are not lost, just because the line is slow or takes a break.
        let patience = self.patience_us.max(4 * self.gap_us);
        for _ in 0..self.too_much_missing() {
            self.give_up_front(out);
        }
        self.hand_out(out);
        while let Some(slot) = self.slots.front() {
            let useless = self.broken && !slot.keyframe && slot.passed_us.is_some();
            let overdue = now.saturating_sub(slot.last_us.max(back)) >= deadline
                || now.saturating_sub(slot.first_us) >= LONGEST_US;
            let hopeless = slot.asked_enough(self.max_nacks, |asked_us| lost(asked_us + interval));
            if slot.complete() || !(useless || overdue || hopeless) {
                break;
            }
            self.give_up_front(out);
            self.hand_out(out);
        }
        let Some(first) = self.next_id else { return };
        let settle = self.settle_us(now);
        let on_the_way = |s: &Slot| match s.parts.len() {
            0 if s.nacks > 0 && !lost(s.ask_us) => self.usual_parts,
            _ => s
                .parts
                .iter()
                .filter(|p| !p.here && p.asked > 0 && !lost(p.ask_us))
                .count(),
        };
        let mut room = self
            .repairable()
            .saturating_sub(self.slots.iter().map(on_the_way).sum());
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.complete() || (self.broken && !slot.keyframe) {
                continue;
            }
            // Fragments still on their way are not missing: wait until the
            // frame has gone quiet, or for a hole until it had time to close.
            let quiet = now.saturating_sub(slot.last_us) >= patience
                || slot
                    .passed_us
                    .is_some_and(|t| now.saturating_sub(t) >= settle);
            let (mut missing, mut right) = (Vec::new(), false);
            if slot.parts.is_empty() {
                let asked = slot.nacks > 0 && !lost(slot.ask_us);
                if !quiet || asked || slot.nacks >= self.max_nacks || room == 0 {
                    continue;
                }
                slot.nacks += 1;
                slot.ask_us = now;
                room = room.saturating_sub(self.usual_parts);
            } else {
                for (k, part) in slot.parts.iter_mut().enumerate() {
                    let due = match part.asked {
                        0 => part.ask_us <= now || quiet && part.ask_us == NOT_YET,
                        _ => lost(part.ask_us),
                    };
                    if due && !part.here && part.asked < self.max_nacks && room > 0 {
                        right |= part.ask_us == NOT_YET || part.asked > 0;
                        room -= 1;
                        part.asked += 1;
                        part.ask_us = now;
                        missing.push(k as u16);
                    }
                }
                if missing.is_empty() {
                    continue;
                }
            }
            if right {
                self.patience_us = (self.patience_us * 15 / 16).max(self.nack_first_us);
            }
            resend(Resend {
                frame_id: first.wrapping_add(i as u32),
                missing,
            });
        }
    }

    fn pop_front(&mut self) -> Option<(u32, Slot)> {
        let slot = self.slots.pop_front()?;
        let id = self.next_id?;
        self.next_id = Some(id.wrapping_add(1));
        Some((id, slot))
    }

    /// Drop the frame at the front and report it as lost.
    fn give_up_front(&mut self, out: &mut dyn FnMut(TransportEvent)) {
        if let Some((frame_id, slot)) = self.pop_front() {
            self.broken = true;
            out(TransportEvent::FrameLost(FrameLost {
                frame_id,
                keyframe: slot.keyframe,
                missing: slot.missing.max(1) as u32,
            }));
        }
    }

    /// Hand out the complete frames at the front.
    fn hand_out(&mut self, out: &mut dyn FnMut(TransportEvent)) {
        while self.slots.front().is_some_and(Slot::complete) {
            let Some((frame_id, slot)) = self.pop_front() else {
                return;
            };
            self.broken &= !slot.keyframe;
            self.usual_parts = slot.parts.len();
            let Some(mut data) = slot.data else { continue };
            data.resize(slot.len, 0);
            out(TransportEvent::VideoFrame(AssembledFrame {
                frame_id,
                pts_us: slot.pts_us,
                keyframe: slot.keyframe,
                data,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Kind;

    struct Rig {
        reasm: Reassembly,
        pool: BufferPool,
        log: Vec<String>,
        /// When each frame was made: when its first fragment came, unless it is
        /// here already.
        made: std::collections::HashMap<u32, u64>,
    }

    impl Rig {
        fn new() -> Rig {
            let cfg = TransportConfig {
                mtu: HEADER_LEN + 100,
                max_inflight_frames: 8,
                ..TransportConfig::default()
            };
            Rig {
                reasm: Reassembly::new(&cfg, 0),
                pool: BufferPool::new(8),
                log: Vec::new(),
                made: Default::default(),
            }
        }

        /// A line that has shown how fast it is. Frame 0 is through.
        fn fast() -> Rig {
            let mut rig = Rig::new();
            for i in 0..60 {
                rig.frag(0, 0, i, 60, 0);
            }
            rig.log.clear();
            rig
        }

        fn frag(&mut self, now: u64, id: u32, index: u16, count: u16, flags: u8) {
            let len = if index + 1 == count { 10 } else { 100 };
            let h = Header {
                kind: Kind::Video,
                flags,
                seq: 0,
                frame_id: id,
                pts_us: *self.made.entry(id).or_insert(now),
                frag_index: index,
                frag_count: count,
                payload_len: len as u16,
                aux: 0,
            };
            let log = &mut self.log;
            self.reasm.heard(now);
            self.reasm
                .insert(now, &h, &vec![index as u8; len], &self.pool, &mut |e| {
                    log.push(describe(e))
                });
        }

        /// While sound comes in.
        fn poll(&mut self, now: u64) {
            self.reasm.heard(now);
            self.poll_silent(now);
        }

        /// While nothing at all comes in.
        fn poll_silent(&mut self, now: u64) {
            let mut resends = Vec::new();
            let log = &mut self.log;
            self.reasm
                .poll(now, 1000, &mut |e| log.push(describe(e)), &mut |r| {
                    resends.push(format!("again {} {:?}", r.frame_id, r.missing))
                });
            self.log.extend(resends);
        }

        fn take(&mut self) -> Vec<String> {
            std::mem::take(&mut self.log)
        }
    }

    fn describe(event: TransportEvent) -> String {
        match event {
            TransportEvent::VideoFrame(f) => format!("frame {} {}", f.frame_id, f.data.len()),
            TransportEvent::FrameLost(l) => format!("lost {}", l.frame_id),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn idle_ping_recovers_a_completely_missing_last_frame_once() {
        let mut r = Rig::new();
        r.frag(1, u32::MAX, 0, 1, FLAG_KEYFRAME);
        r.take();
        r.reasm.video_sent(100_000, 0, &mut |_| panic!());
        r.reasm.video_sent(101_000, 0, &mut |_| panic!());
        r.poll(145_000);
        assert_eq!(r.take(), ["again 0 []"]);
        r.frag(146_000, 0, 0, 1, 0);
        r.reasm.video_sent(200_000, u32::MAX, &mut |_| panic!());
        r.reasm.video_sent(300_000, 0, &mut |_| panic!());
        r.poll(500_000);
        assert_eq!(r.take(), ["frame 0 10"]);
    }

    #[test]
    fn a_gap_larger_than_the_window_requests_one_refresh() {
        let mut r = Rig::fast();
        for _ in 0..2 {
            r.reasm
                .video_sent(10_000, 100, &mut |e| r.log.push(describe(e)));
        }
        r.frag(12_000, 101, 0, 1, FLAG_KEYFRAME);
        assert_eq!(r.take(), ["lost 100", "frame 101 10"]);
    }

    #[test]
    fn a_resent_frame_is_handed_out_once() {
        let mut r = Rig::new();
        for _ in 0..3 {
            r.frag(0, 4, 0, 2, 0);
            r.frag(0, 4, 1, 2, 0);
        }
        r.poll(500_000);
        assert_eq!(r.take(), ["frame 4 110"]);
    }

    #[test]
    fn frames_leave_in_order() {
        let mut r = Rig::new();
        r.frag(0, 1, 0, 1, 0);
        r.frag(0, 2, 0, 2, 0);
        r.frag(0, 3, 0, 1, 0);
        r.frag(0, 4, 0, 1, 0);
        assert_eq!(r.take(), ["frame 1 10"]);
        r.frag(1, 2, 1, 2, 0);
        assert_eq!(r.take(), ["frame 2 110", "frame 3 10", "frame 4 10"]);
    }

    #[test]
    fn only_what_is_missing_is_asked_for() {
        let mut r = Rig::fast();
        r.frag(0, 1, 0, 5, 0);
        r.frag(100, 1, 2, 5, 0);
        // The frame is still coming in: only the hole counts.
        r.frag(3_100, 1, 3, 5, 0);
        r.poll(3_200);
        assert_eq!(r.take(), ["again 1 [1]"]);
        r.poll(3_300);
        assert!(r.take().is_empty());
        // Quiet for a while: the end is missing as well.
        r.poll(14_000);
        assert_eq!(r.take(), ["again 1 [4]"]);
        // Something that left after the answer is here, so that is lost as well.
        r.frag(16_000, 2, 0, 1, 0);
        r.poll(16_100);
        assert_eq!(r.take(), ["again 1 [1]"]);
    }

    #[test]
    fn a_long_frame_is_not_asked_for_while_it_arrives() {
        let mut r = Rig::new();
        for i in 0..20 {
            let now = u64::from(i) * 1000;
            r.frag(now, 1, i, 20, 0);
            r.poll(now);
        }
        assert_eq!(r.take(), ["frame 1 1910"]);
    }

    #[test]
    fn a_frame_without_any_fragment_is_noticed() {
        let mut r = Rig::new();
        r.frag(0, 1, 0, 1, 0);
        r.frag(0, 3, 0, 1, 0);
        r.poll(3_000);
        assert_eq!(r.take(), ["frame 1 10", "again 2 []"]);
        (4_000..=100_000).step_by(1_000).for_each(|t| r.poll(t));
        let log = r.take();
        assert_eq!(log[log.len() - 2..], ["lost 2", "frame 3 10"]);
        // Too late now.
        r.frag(100_001, 2, 0, 1, 0);
        assert!(r.take().is_empty());
    }

    #[test]
    fn unanswered_requests_end_the_wait_early() {
        let mut r = Rig::fast();
        r.frag(0, 1, 0, 2, 0);
        for now in (0..50_000).step_by(1000) {
            if now % 7_000 == 0 && now > 0 {
                r.frag(now, 1 + now as u32 / 7_000, 0, 1, 0);
            }
            r.poll(now);
        }
        let log = r.take();
        assert_eq!(
            log[..4],
            ["again 1 [1]", "again 1 [1]", "again 1 [1]", "lost 1"]
        );
    }

    #[test]
    fn a_slow_path_gets_time_to_answer() {
        let mut r = Rig::new();
        r.frag(0, 1, 0, 2, 0);
        let mut requests = 0;
        for now in (0..190_000).step_by(1000) {
            r.reasm.heard(now);
            r.reasm
                .poll(now, 45_000, &mut |e| panic!("{e:?}"), &mut |_| {
                    requests += 1
                });
        }
        assert_eq!(requests, 3);
        r.frag(190_000, 1, 1, 2, 0);
        assert_eq!(r.take(), ["frame 1 110"]);
    }

    #[test]
    fn what_a_slow_line_still_brings_is_not_asked_for() {
        for gap in [2_000, 5_000, 10_000] {
            let mut r = Rig::fast();
            for (id, start) in [(1, 0), (2, 30 * gap)] {
                for i in 0..30 {
                    let now = 1_000 + start + u64::from(i) * gap;
                    r.frag(now, id, i, 30, 0);
                    (now..now + gap).step_by(1_000).for_each(|t| r.poll(t));
                }
            }
            let log = r.take();
            assert_eq!(log[log.len() - 2..], ["frame 1 2910", "frame 2 2910"]);
            // At first it looks like a fast one.
            assert!(log.len() <= 5, "{gap}: {log:?}");
        }
    }

    #[test]
    fn breaks_that_a_line_usually_takes_are_no_reason_to_ask() {
        let (mut r, mut asked) = (Rig::fast(), Vec::new());
        for id in 1..5u32 {
            // Ten fragments at a time, then nothing for 8 ms.
            for i in 0..30u16 {
                let now = u64::from(id) * 50_000 + u64::from(i / 10) * 8_000;
                r.frag(now, id, i, 30, 0);
                for t in (now..now + 8_000).step_by(1_000).filter(|_| i % 10 == 9) {
                    r.reasm
                        .poll(t, 6_000, &mut |e| panic!("{e:?}"), &mut |_| asked.push(id));
                }
            }
        }
        assert!(
            asked.iter().all(|&id| id == 1),
            "only before it was known: {asked:?}"
        );
        // A line that brings nothing but the answer so late takes no breaks.
        let mut r = Rig::fast();
        for id in 1..5u32 {
            let now = u64::from(id) * 50_000;
            (0..29).for_each(|i| r.frag(now, id, i, 30, 0));
            (now..now + 12_000).step_by(1_000).for_each(|t| r.poll(t));
            r.frag(now + 12_000, id, 29, 30, 0);
        }
        let asked = r.take().iter().filter(|l| l.starts_with("again")).count();
        assert_eq!(asked, 4);
    }

    #[test]
    fn a_frame_is_asked_for_as_soon_as_the_next_one_comes() {
        let mut r = Rig::new();
        for i in 0..20 {
            r.frag(u64::from(i) * 9_000, 1, i, 20, 0);
        }
        r.frag(180_000, 2, 0, 3, 0);
        r.frag(189_000, 3, 0, 3, 0);
        r.take();
        r.poll(191_900);
        assert!(r.take().is_empty());
        r.poll(192_000);
        assert_eq!(
            r.take(),
            ["again 2 [1, 2]"],
            "but not yet for the one after it"
        );
    }

    #[test]
    fn a_queue_on_the_way_delays_the_answer_too() {
        let mut r = Rig::fast();
        for id in 1..=30 {
            // Made every 10 ms, but it takes 20 ms to come in.
            r.made.insert(id, u64::from(id) * 10_000);
            r.frag(u64::from(id) * 20_000, id, 0, 1, 0);
        }
        r.take();
        // One is lost, and those behind it are older than the request.
        for id in 32..39 {
            let now = u64::from(id) * 20_000 - 20_000;
            r.made.insert(id, u64::from(id) * 10_000);
            r.frag(now, id, 0, 1, 0);
            (now..now + 20_000).step_by(1_000).for_each(|t| r.poll(t));
        }
        assert_eq!(r.take(), ["again 31 []"]);
        r.frag(760_000, 31, 0, 1, 0);
        assert_eq!(r.take().len(), 8);
    }

    #[test]
    fn every_fragment_has_its_own_time_to_be_asked_for() {
        let mut r = Rig::fast();
        r.frag(0, 1, 1, 6, 0);
        r.frag(2_500, 1, 3, 6, 0);
        r.poll(3_000);
        assert_eq!(r.take(), ["again 1 [0]"]);
        r.frag(5_000, 1, 4, 6, 0);
        r.poll(5_500);
        assert_eq!(r.take(), ["again 1 [2]"], "the answer for 0 is not due yet");
        r.poll(13_500);
        assert_eq!(r.take(), ["again 1 [5]"]);
        r.frag(14_000, 2, 0, 1, 0);
        r.poll(14_100);
        assert_eq!(r.take(), ["again 1 [0]"]);
        r.frag(16_000, 3, 0, 1, 0);
        r.poll(16_100);
        assert_eq!(r.take(), ["again 1 [2]"]);
    }

    #[test]
    fn answers_do_not_fill_a_slow_line() {
        // 100 fragments a second, and a large keyframe of which little came.
        let mut r = Rig::new();
        (0..30).for_each(|i| r.frag(u64::from(i) * 10_000, 1, i, 30, 0));
        r.frag(300_000, 2, 99, 100, FLAG_KEYFRAME);
        r.take();
        let mut asked = Vec::new();
        for now in (300_000..320_000).step_by(1_000) {
            r.reasm
                .poll(now, 90_000, &mut |e| panic!("{e:?}"), &mut |r| {
                    asked.extend(r.missing)
                });
        }
        assert_eq!(asked, (0..FEW_FRAGMENTS as u16).collect::<Vec<_>>());
        // More as soon as those are here.
        asked
            .iter()
            .for_each(|&i| r.frag(420_000, 2, i, 100, FLAG_KEYFRAME));
        r.reasm
            .poll(424_000, 90_000, &mut |e| panic!("{e:?}"), &mut |r| {
                assert_eq!(r.missing[0], FEW_FRAGMENTS as u16)
            });
    }

    #[test]
    fn after_one_break_lost_ends_are_soon_asked_for_quickly_again() {
        // The end of a frame comes 20 ms late, in spite of the request.
        let mut rig = Rig::fast();
        rig.frag(1_000, 1, 0, 2, 0);
        (2_000..21_000)
            .step_by(1_000)
            .for_each(|t| rig.reasm.heard(t));
        rig.reasm.poll(5_000, 30_000, &mut |_| (), &mut |_| ());
        rig.frag(21_000, 1, 1, 2, 0);
        // Then every end is lost, and a frame comes every 16 ms.
        let (mut waits, mut answers) = (Vec::new(), VecDeque::new());
        for now in (32_000..1_000_000).step_by(1_000) {
            if now % 16_000 == 0 {
                (0..20).for_each(|i| rig.frag(now, (now / 16_000) as u32, i, 21, 0));
            }
            while let Some((_, id)) = answers.pop_front_if(|(at, _)| *at == now) {
                rig.frag(now, id, 20, 21, 0);
            }
            rig.reasm.heard(now);
            rig.reasm.poll(now, 30_000, &mut |_| (), &mut |r| {
                assert_eq!(r.missing, [20]);
                waits.push(now - u64::from(r.frame_id) * 16_000);
                answers.push_back((now + 31_000, r.frame_id));
            });
        }
        assert!(
            waits[0] >= 15_000 && *waits.last().unwrap() == 3_000,
            "{waits:?}"
        );
    }

    #[test]
    fn later_sound_shows_that_the_end_of_a_frame_is_lost() {
        let mut rig = Rig::fast();
        rig.reasm.patience_us = 20_000;
        // The number of its last fragment is 5.
        for i in 0..3 {
            let h = Header {
                frame_id: 1,
                seq: 2 + i,
                frag_index: i as u16,
                frag_count: 4,
                ..Header::default()
            };
            rig.reasm
                .insert(1_000, &h, &[0; 100], &rig.pool, &mut |_| ());
        }
        rig.reasm.sound(2_000, 5);
        rig.poll(6_000);
        assert!(
            rig.take().is_empty(),
            "that left before the frame was complete"
        );
        rig.reasm.sound(7_000, 6);
        rig.poll(9_000);
        assert!(rig.take().is_empty(), "it may have overtaken something");
        rig.poll(10_000);
        assert_eq!(rig.take(), ["again 1 [3]"]);
    }

    #[test]
    fn one_break_does_not_make_a_fast_line_a_slow_one() {
        // Ten fragments a millisecond, then nothing for 25 ms.
        let mut rig = Rig::fast();
        (0..200).for_each(|i| rig.frag(1_000 + u64::from(i) * 100, 1, i, 201, 0));
        let fast = rig.reasm.repairable();
        rig.frag(45_900, 1, 200, 201, 0);
        assert!(
            rig.reasm.repairable() > 300,
            "{fast}, then {}",
            rig.reasm.repairable()
        );
        // Now it is one, with one fragment in 4 ms: after 0.1 s that is known.
        (0..25).for_each(|i| rig.frag(50_000 + u64::from(i) * 4_000, 2, i, 26, 0));
        assert_eq!(rig.reasm.repairable(), FEW_FRAGMENTS);
    }

    #[test]
    fn after_a_pause_a_fast_line_brings_everything_again() {
        let mut rig = Rig::fast();
        // The radio leaves in the middle of a frame. What is sent meanwhile is
        // lost apart from the beginning: 40 fragments each of three frames.
        rig.frag(1_000, 1, 0, 10, 0);
        for i in 1..10 {
            rig.frag(76_000, 1, i, 10, 0);
        }
        rig.frag(76_100, 5, 0, 1, 0);
        for id in 2..5 {
            rig.frag(76_100, id, 0, 41, 0);
        }
        rig.log.clear();
        rig.poll(79_200);
        let again = rig.take();
        assert_eq!(again.len(), 3, "{again:?}");
        assert!(again.iter().all(|l| l.starts_with("again")), "{again:?}");
    }

    #[test]
    fn a_frame_asked_for_as_a_whole_is_not_asked_for_again_while_it_comes() {
        let mut rig = Rig::fast();
        rig.frag(1_000, 2, 0, 1, 0);
        rig.poll(5_000);
        assert_eq!(rig.take(), ["again 1 []"]);
        // Its answer comes in, but for one fragment.
        for i in 0..9 {
            rig.frag(7_000 + u64::from(i) * 100, 1, i, 10, 0);
            rig.poll(7_000 + u64::from(i) * 100);
        }
        rig.frag(14_000, 3, 0, 1, 0);
        rig.poll(17_000);
        assert!(rig.take().is_empty(), "that left before the answer");
        rig.frag(17_100, 4, 0, 1, 0);
        rig.poll(17_200);
        assert_eq!(rig.take(), ["again 1 [9]"]);
    }

    #[test]
    fn nothing_is_asked_for_twice_while_the_line_is_silent() {
        // The radio leaves in the middle of a frame.
        let mut rig = Rig::fast();
        (0..5).for_each(|i| rig.frag(1_000, 1, i, 12, 0));
        (2_000..71_000)
            .step_by(1_000)
            .for_each(|t| rig.poll_silent(t));
        assert_eq!(rig.take(), ["again 1 [5, 6, 7, 8, 9, 10, 11]"]);
        // The answer comes after it is back, although not at once.
        (71_000..80_000).step_by(1_000).for_each(|t| rig.poll(t));
        (5..12).for_each(|i| rig.frag(80_000, 1, i, 12, 0));
        assert_eq!(rig.take(), ["frame 1 1110"]);
        // Without any other video there is no telling, but it is not waited for
        // forever.
        (0..5).for_each(|i| rig.frag(100_000, 2, i, 12, 0));
        (101_000..171_000)
            .step_by(1_000)
            .for_each(|t| rig.poll_silent(t));
        assert_eq!(rig.take().len(), 1);
        (171_000..190_000).step_by(1_000).for_each(|t| rig.poll(t));
        assert_eq!(rig.take().len(), 1);
    }

    #[test]
    fn a_long_answer_is_not_asked_for_again_while_it_comes() {
        // Ten fragments a millisecond, and 200 are lost: they take 20 ms.
        let mut rig = Rig::fast();
        (0..200).for_each(|i| rig.frag(1_000 + u64::from(i) * 100, 1, i, 200, 0));
        rig.frag(21_000, 3, 0, 1, 0);
        rig.take();
        rig.poll(24_000);
        assert_eq!(rig.take(), ["again 2 []"]);
        for i in 0..200 {
            let now = 33_000 + u64::from(i) * 100;
            rig.frag(now, 2, i, 200, 0);
            rig.poll(now);
        }
        assert_eq!(rig.take(), ["frame 2 19910", "frame 3 10"]);
    }

    #[test]
    fn a_new_keyframe_beats_too_much_repair() {
        // Frames 2 to 7 are mostly lost on a line that brings 100 fragments a
        // second: that would take almost a second.
        let mut r = Rig::new();
        (0..30).for_each(|i| r.frag(u64::from(i) * 10_000, 1, i, 30, 0));
        (2..8).for_each(|id| r.frag(300_000 + u64::from(id), id, 0, 15, 0));
        r.take();
        r.poll(304_000);
        assert_eq!(
            r.take(),
            (2..7).map(|id| format!("lost {id}")).collect::<Vec<_>>()
        );
        // What builds on them is of no use either.
        r.frag(310_000, 8, 0, 15, 0);
        r.poll(320_000);
        assert_eq!(r.take(), ["lost 7"]);
        // The keyframe is, and it is worth asking for the rest of it.
        r.frag(330_000, 9, 1, 2, FLAG_KEYFRAME);
        r.poll(340_000);
        assert_eq!(r.take(), ["lost 8", "again 9 [0]"]);
        r.frag(341_000, 9, 0, 2, FLAG_KEYFRAME);
        assert_eq!(r.take(), ["frame 9 110"]);
    }

    #[test]
    fn parity_makes_requests_unnecessary() {
        let mut r = Rig::fast();
        let frame: Vec<u8> = (0..730).map(|i| i as u8).collect();
        let parity = parity::encode(&frame, 100, 30, false);
        assert_eq!(parity.len(), 3);
        let mut got = Vec::new();
        for id in 1..3 {
            let header = |kind, index: usize, len: usize, aux| Header {
                kind,
                frame_id: id,
                frag_index: index as u16,
                frag_count: 8,
                payload_len: len as u16,
                aux,
                ..Header::default()
            };
            let mut packets: Vec<_> = frame
                .chunks(100)
                .enumerate()
                .map(|(i, c)| (header(Kind::Video, i, c.len(), 0), c))
                .collect();
            packets.extend(parity.iter().map(|p| {
                (
                    header(Kind::VideoParity, p.index(8), p.bytes.len(), 730),
                    p.bytes.as_slice(),
                )
            }));
            // Three get lost, the short one at the end among them. It takes long
            // until the parity comes, but with the second frame that is known.
            let start = u64::from(id) * 20_000;
            for (i, (h, payload)) in packets
                .iter()
                .enumerate()
                .filter(|(i, _)| ![2, 5, 7].contains(i))
            {
                let now = start + i as u64 * 1_000;
                r.reasm.insert(now, h, payload, &r.pool, &mut |e| match e {
                    TransportEvent::VideoFrame(f) => got.push(f.data.to_vec()),
                    other => panic!("{other:?}"),
                });
                r.poll(now);
            }
            assert_eq!(r.take().is_empty(), id == 2);
        }
        assert_eq!(got, [frame.clone(), frame]);
    }

    #[test]
    fn a_keyframe_makes_older_frames_unnecessary() {
        let mut r = Rig::new();
        r.frag(0, 1, 0, 2, 0);
        r.frag(0, 2, 0, 1, 0);
        r.frag(0, 3, 0, 1, FLAG_KEYFRAME);
        assert_eq!(r.take(), ["lost 1", "lost 2", "frame 3 10"]);
    }

    #[test]
    fn a_wide_gap_and_a_restart_do_not_stall_the_stream() {
        let mut r = Rig::new();
        r.frag(0, 1, 0, 1, 0);
        r.frag(0, 500, 0, 1, 0);
        assert_eq!(r.take(), ["frame 1 10", "lost 499", "frame 500 10"]);
        r.frag(0, 501, 0, 2, 0);
        r.frag(0, 509, 0, 1, 0);
        assert_eq!(r.take(), ["lost 501"]);
        let mut r = Rig::new();
        r.frag(0, 1 << 20, 0, 1, 0);
        r.frag(0, 0, 0, 1, 0);
        assert_eq!(r.take(), ["frame 1048576 10", "frame 0 10"]);
    }

    #[test]
    fn ids_wrap_around() {
        let mut r = Rig::new();
        r.frag(0, u32::MAX, 0, 1, 0);
        r.frag(0, 1, 0, 1, 0);
        r.frag(0, 0, 0, 1, 0);
        assert_eq!(
            r.take(),
            ["frame 4294967295 10", "frame 0 10", "frame 1 10"]
        );
    }
}
