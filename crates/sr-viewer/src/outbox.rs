//! Input on its way to the host.
//!
//! A packet can get lost, and sometimes the line stands still for a moment. A
//! mouse that moves on makes up for a lost move, but nothing does for a key: the
//! game never sees it, or it stays down there. So every packet repeats all such
//! input until the host is sure to have it. To find that out, a question goes
//! right after a packet: if the line lets that through and the host answers, it
//! has most likely got the packet as well.

use std::collections::VecDeque;

use sr_core::{GamepadState, InputEvent};
use sr_proto::input::{input_event_size, InputBatch};
use sr_proto::MAX_INPUT_REDUNDANCY;

/// Most likely, because a single packet can get lost while the next one arrives.
/// After so many answers it is sure enough.
const SURE: u32 = 3;
/// Whatever they are, the last batches are in every packet, up to this many.
const LAST: usize = 5;
/// If nothing new comes, the packet is repeated after this time.
const REPEAT_US: u64 = 15_000;
/// Questions are at least this far apart, and an answer to one before the last so
/// many is of no use any more.
const ASK_US: u64 = 10_000;
const QUESTIONS: usize = 100;
/// Limits for one batch, and the bytes of all in one packet. That is well below
/// what a datagram can carry.
const EVENTS: usize = 16;
const BYTES: usize = 400;
const ROOM: usize = 1000;
/// Longest text in one event, in bytes.
const TEXT: usize = 160;
/// A trigger that is pulled this far counts as pressed.
const PULLED: i16 = 8_000;

struct Kept {
    /// The first packet it was in, which is its own number as well.
    number: u32,
    /// As it goes over the network.
    bytes: Vec<u8>,
    /// What comes later does not make up for it.
    matters: bool,
    /// How many questions that followed a packet with it have been answered.
    answers: u32,
}

/// What is held down on a gamepad: buttons and the two triggers.
type Held = (u32, bool, bool);

fn held(state: &GamepadState) -> Held {
    let pulled = |axis: usize| state.axes[axis] >= PULLED;
    (
        state.buttons,
        pulled(GamepadState::AXIS_LEFT_TRIGGER),
        pulled(GamepadState::AXIS_RIGHT_TRIGGER),
    )
}

/// What the host may not have yet.
#[derive(Default)]
pub struct Outbox {
    /// Movement-only events waiting to coalesce, when they last went out, and
    /// the minimum gap between movement-only packets (0 sends immediately).
    waiting: Vec<InputEvent>,
    fresh_us: u64,
    pace_us: u64,
    /// Number of the last packet, and when it went out.
    number: u32,
    sent_us: u64,
    kept: VecDeque<Kept>,
    /// When questions were sent that nobody has answered yet, and the packet that
    /// each one followed.
    asked: VecDeque<(u64, u32)>,
    /// The last such packet with an answer.
    answered: u32,
    /// The mouse was last put here, and with which packet.
    pointer: Option<(InputEvent, u32)>,
    /// What is held down on each gamepad.
    pads: Vec<(u8, Held)>,
}

impl Outbox {
    /// Minimum interval in microseconds between movement-only packets.
    /// Buttons, keys, and state transitions always bypass the wait.
    pub fn set_pace(&mut self, us: u64) {
        self.pace_us = us;
    }

    /// Queue `new` events, returning batches ready to send now. When every
    /// pending event is pure movement and `pace_us` has not elapsed, returns
    /// empty so consecutive moves coalesce into one packet.
    pub fn collect(
        &mut self,
        new: impl Iterator<Item = InputEvent>,
        now: u64,
    ) -> Vec<Vec<InputEvent>> {
        self.waiting.extend(new);
        if self.waiting.is_empty()
            || self.pause(now) > 0 && self.waiting.iter().all(|e| self.moves(e))
        {
            return Vec::new();
        }
        self.fresh_us = now;
        batches(self.waiting.drain(..))
    }

    /// How long until movements may go out again.
    fn pause(&self, now: u64) -> u64 {
        (self.fresh_us + self.pace_us).saturating_sub(now)
    }

    /// How long nothing has to be done, if nothing else happens.
    pub fn rest(&self, now: u64) -> Option<u64> {
        let moves = (!self.waiting.is_empty()).then(|| self.pause(now));
        let repeat = self
            .waits()
            .then(|| (self.sent_us + self.patience()).saturating_sub(now));
        moves.into_iter().chain(repeat).min()
    }

    /// Take in new events, not more than [`batches`] allows. They have to go out
    /// with [`Outbox::packet`] before there can be more.
    pub fn add(&mut self, mut events: Vec<InputEvent>) {
        let number = self.number + 1;
        // A click is meant for the place where the mouse was, and the host may not
        // know that yet.
        let click = events
            .iter()
            .position(|e| matches!(e, InputEvent::MouseButton { .. }));
        let known = |e: &InputEvent| matches!(e, InputEvent::MouseMoveAbs { .. });
        if let Some((place, since)) = &self.pointer {
            if *since > self.answered && click.is_some_and(|i| !events[..i].iter().any(known)) {
                events.insert(0, place.clone());
            }
        }
        for event in &events {
            match event {
                InputEvent::MouseMoveAbs { .. } => self.pointer = Some((event.clone(), number)),
                InputEvent::MouseMoveRel { .. } => self.pointer = None,
                _ => {}
            }
        }
        // All of them, for each has to be compared with the one before.
        let matters = events.iter().fold(false, |m, e| self.matters(e) | m);
        let batch = InputBatch {
            seq: number,
            events,
        };
        let mut bytes = vec![0; batch.encoded_len()];
        match batch.encode(&mut bytes) {
            Ok(_) => self.kept.push_back(Kept {
                number,
                bytes,
                matters,
                answers: 0,
            }),
            Err(e) => log::warn!("input not sent: {e}"),
        }
    }

    /// Whether that is only a movement, so that what comes later makes up for it.
    fn moves(&self, event: &InputEvent) -> bool {
        match event {
            InputEvent::MouseMoveAbs { .. }
            | InputEvent::MouseMoveRel { .. }
            | InputEvent::Scroll { .. }
            | InputEvent::Touch {
                phase: sr_core::TouchPhase::Move,
                ..
            } => true,
            InputEvent::Gamepad { id, state } => self.pads.contains(&(*id, held(state))),
            _ => false,
        }
    }

    fn matters(&mut self, event: &InputEvent) -> bool {
        let matters = !self.moves(event);
        if let InputEvent::Gamepad { id, state } = event {
            match self.pads.iter_mut().find(|pad| pad.0 == *id) {
                Some(pad) => pad.1 = held(state),
                None => self.pads.push((*id, held(state))),
            }
        }
        matters
    }

    /// The host has answered a question sent at this time. Only those from here
    /// count: others may have come through after a gap, or by another way.
    pub fn answered(&mut self, asked_us: u64) {
        let Some(i) = self.asked.iter().position(|q| q.0 == asked_us) else {
            return;
        };
        self.answered = self.asked[i].1;
        self.asked.drain(..=i);
        self.kept.retain_mut(|k| {
            k.answers += u32::from(k.number <= self.answered);
            k.answers < SURE
        });
    }

    /// The next packet: its number, and what is in it, the oldest first. The host
    /// skips what it has already.
    pub fn packet(&mut self, now: u64) -> (u32, Vec<Vec<u8>>) {
        self.number += 1;
        self.sent_us = now;
        let mut later = self.kept.len();
        self.kept.retain(|k| {
            later -= 1;
            k.matters || later < LAST
        });
        let mut room = ROOM;
        let fit = self.kept.iter().rev().take_while(|k| {
            let fits = k.bytes.len() <= room;
            room = room.saturating_sub(k.bytes.len());
            fits
        });
        let fit = fit.count();
        self.kept.drain(..self.kept.len() - fit);
        let parts = self.kept.make_contiguous().chunks(MAX_INPUT_REDUNDANCY + 1);
        let mut parts: Vec<Vec<u8>> = parts
            .map(|part| {
                let batches = part.iter().flat_map(|k| &k.bytes);
                std::iter::once(part.len() as u8)
                    .chain(batches.copied())
                    .collect()
            })
            .collect();
        if parts.is_empty() {
            parts.push(vec![0]); // only a sign of life
        }
        (self.number, parts)
    }

    /// Whether to ask the host now, right after a packet.
    pub fn asks(&mut self, now: u64) -> bool {
        // Not as long as a mouse just moves on.
        let repeated = self.kept.back().is_some_and(|k| k.number < self.number);
        let ask = (repeated || self.kept.iter().any(|k| k.matters))
            && self.asked.back().is_none_or(|q| now >= q.0 + ASK_US);
        if ask {
            self.asked.push_back((now, self.number));
            if self.asked.len() > QUESTIONS {
                self.asked.pop_front();
            }
        }
        ask
    }

    /// Whether the host may be waiting for something.
    pub fn waits(&self) -> bool {
        !self.kept.is_empty()
    }

    /// How long a packet waits before it is repeated. If it only holds movements,
    /// the next ones should have had a chance to come first.
    fn patience(&self) -> u64 {
        if self.kept.iter().any(|k| k.matters) {
            REPEAT_US
        } else {
            REPEAT_US.max(self.pace_us * 3 / 2)
        }
    }

    /// Whether it is time for the packet to be repeated.
    pub fn is_due(&self, now: u64) -> bool {
        self.waits() && now >= self.sent_us + self.patience()
    }
}

/// Of consecutive mouse positions and stick movements only the last counts,
/// consecutive relative moves add up, long texts are split. All that in portions
/// for one packet each.
pub fn batches(events: impl Iterator<Item = InputEvent>) -> Vec<Vec<InputEvent>> {
    let mut out: Vec<Vec<InputEvent>> = Vec::new();
    let mut bytes = 0;
    for event in merged(events) {
        let size = input_event_size(&event);
        match out.last_mut() {
            Some(last) if last.len() < EVENTS && bytes + size <= BYTES => {
                bytes += size;
                last.push(event);
            }
            _ => {
                bytes = size;
                out.push(vec![event]);
            }
        }
    }
    out
}

fn merged(events: impl Iterator<Item = InputEvent>) -> Vec<InputEvent> {
    let mut out: Vec<InputEvent> = Vec::new();
    for event in events {
        match (out.last_mut(), event) {
            (
                Some(last @ InputEvent::MouseMoveAbs { .. }),
                event @ InputEvent::MouseMoveAbs { .. },
            ) => *last = event,
            (
                Some(InputEvent::MouseMoveRel { dx, dy }),
                InputEvent::MouseMoveRel { dx: x, dy: y },
            ) => {
                *dx = dx.saturating_add(x);
                *dy = dy.saturating_add(y);
            }
            // Never across a button: a short press must reach the game.
            (
                Some(InputEvent::Gamepad { id, state }),
                InputEvent::Gamepad {
                    id: new_id,
                    state: new,
                },
            ) if *id == new_id && state.buttons == new.buttons => *state = new,
            (_, InputEvent::Text(text)) => {
                let mut rest = text.as_str();
                while !rest.is_empty() {
                    let mut n = rest.len().min(TEXT);
                    while !rest.is_char_boundary(n) {
                        n -= 1;
                    }
                    let (part, tail) = rest.split_at(n);
                    out.push(InputEvent::Text(part.to_string()));
                    rest = tail;
                }
            }
            (_, event) => out.push(event),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::{GamepadButton, MouseButton};
    use sr_proto::input::InputPacket;

    /// Applies packets the way a host does.
    #[derive(Default)]
    struct Host {
        last: u32,
        seen: Vec<InputEvent>,
    }

    impl Host {
        fn take(&mut self, parts: &[Vec<u8>]) {
            for part in parts {
                for batch in InputPacket::decode(part).unwrap().batches {
                    if batch.seq > self.last {
                        self.last = batch.seq;
                        self.seen.extend(batch.events);
                    }
                }
            }
        }
    }

    const WAY_US: u64 = 10_000;

    /// One event per millisecond, `event` for each, and `lost` says what the line
    /// does. Then half a second for the rest. Returns what the host has seen, and
    /// how many packets there were after the last event.
    fn run(
        ms: u64,
        event: impl Fn(u64) -> Option<InputEvent>,
        lost: impl Fn(u64) -> bool,
    ) -> (Vec<InputEvent>, u32) {
        let (mut outbox, mut host) = (Outbox::default(), Host::default());
        let mut packets: VecDeque<(u64, Vec<Vec<u8>>)> = VecDeque::new();
        // Questions, and then their answers.
        let mut questions: VecDeque<(u64, u64)> = VecDeque::new();
        let mut after = 0;
        for t in 0..ms + 500 {
            let now = 1_000_000 + t * 1000;
            while packets.front().is_some_and(|p| p.0 <= now) {
                host.take(&packets.pop_front().unwrap().1);
            }
            while questions.front().is_some_and(|q| q.0 <= now) {
                let asked = questions.pop_front().unwrap().1;
                if !lost(t) {
                    outbox.answered(asked);
                }
            }
            if t % 50 == 49 && !lost(t) && !lost(t.saturating_sub(20)) {
                // Others ask as well.
                outbox.answered(now - 2 * WAY_US + 7);
            }
            let new = event(t).filter(|_| t < ms);
            let is_new = new.is_some();
            if let Some(event) = new {
                outbox.add(vec![event]);
            }
            if is_new || outbox.is_due(now) {
                after = if is_new { 0 } else { after + 1 };
                let (_, parts) = outbox.packet(now);
                assert!(parts.iter().map(Vec::len).sum::<usize>() <= ROOM + parts.len());
                if !lost(t) {
                    packets.push_back((now + WAY_US, parts));
                }
                if outbox.asks(now) && !lost(t) {
                    questions.push_back((now + 2 * WAY_US, now));
                }
            }
        }
        assert!(!outbox.waits(), "still not sure");
        (host.seen, after)
    }

    fn keys(events: &[InputEvent]) -> Vec<InputEvent> {
        events
            .iter()
            .filter(|e| matches!(e, InputEvent::Key { .. }))
            .cloned()
            .collect()
    }

    /// The mouse never rests, and every 50 ms a key goes down or up.
    fn play(t: u64) -> Option<InputEvent> {
        Some(match t % 50 {
            20 => InputEvent::key((t / 100) as u16, t % 100 < 50),
            _ => InputEvent::MouseMoveRel { dx: 1, dy: 0 },
        })
    }

    #[test]
    fn a_key_outlasts_a_gap_however_much_the_mouse_moves() {
        let all: Vec<InputEvent> = (0..3000).filter_map(play).collect();
        for (from, to) in [(0, 0), (1000, 1070), (1000, 1500), (15, 2000)] {
            let (seen, _) = run(3000, play, |t| (from..to).contains(&t));
            assert_eq!(keys(&seen), keys(&all), "gap from {from} to {to} ms");
        }
        // Without a gap nothing at all is missing.
        assert_eq!(run(3000, play, |_| false).0, all);
    }

    #[test]
    fn a_key_arrives_even_if_much_gets_lost() {
        let all: Vec<InputEvent> = (0..20_000).filter_map(play).collect();
        let lost = |t: u64| t.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60 < 3; // 19 of 100
        let (seen, _) = run(20_000, play, lost);
        assert_eq!(keys(&seen), keys(&all));
    }

    #[test]
    fn the_last_state_arrives_and_then_there_is_silence() {
        let stick = |x: i16| InputEvent::Gamepad {
            id: 0,
            state: GamepadState {
                buttons: 0,
                axes: [x, 0, 0, 0, 0, 0],
            },
        };
        // The stick is let go while nothing gets through.
        let event = |t: u64| Some(stick(if t < 190 { 30_000 } else { 0 }));
        let (seen, _) = run(200, event, |t| (150..400).contains(&t));
        assert_eq!(seen.last(), Some(&stick(0)));
        let (_, after) = run(200, event, |_| false);
        assert!((2..=5).contains(&after), "{after} packets");
        // One key on its own.
        let (seen, after) = run(1, |_| Some(InputEvent::key(4, true)), |_| false);
        assert_eq!(seen, [InputEvent::key(4, true)]);
        assert!((2..=5).contains(&after), "{after} packets");
    }

    #[test]
    fn what_moves_does_not_matter_but_buttons_do() {
        let mut outbox = Outbox::default();
        let state = GamepadState::default();
        let pressed = state.with_button(GamepadButton::South, true);
        let mut turned = pressed;
        turned.axes[0] = 20_000;
        let mut pulled = turned;
        pulled.axes[GamepadState::AXIS_RIGHT_TRIGGER] = i16::MAX;
        let mut matters = |id, state| outbox.matters(&InputEvent::Gamepad { id, state });
        assert!(matters(0, state) && !matters(0, state));
        assert!(matters(0, pressed) && !matters(0, turned) && matters(0, pulled));
        assert!(matters(1, pulled), "another one");
        assert!(matters(0, state));
    }

    #[test]
    fn with_a_pace_movements_go_together_and_keys_at_once() {
        const PACE: u64 = 33_000;
        let mut outbox = Outbox::default();
        outbox.set_pace(PACE);
        let step = || InputEvent::MouseMoveRel { dx: 1, dy: 0 };
        // A mouse that moves a thousand times a second, and one key.
        let (mut packets, mut moved, mut key_at) = (0, 0, None);
        for ms in 0..990u64 {
            let now = 1_000_000 + ms * 1000;
            let mut new = vec![step()];
            if ms == 510 {
                new.push(InputEvent::key(4, true));
            }
            for events in outbox.collect(new.into_iter(), now) {
                for event in &events {
                    match event {
                        InputEvent::MouseMoveRel { dx, .. } => moved += i32::from(*dx),
                        _ => key_at = Some(ms),
                    }
                }
                outbox.add(events);
                outbox.packet(now);
                packets += 1;
            }
            if outbox.is_due(now) {
                outbox.packet(now);
                packets += 1;
                assert!((511..600).contains(&ms), "only the key is repeated: {ms}");
            }
            if ms % 20 == 0 && outbox.asks(now) {
                outbox.answered(now);
            }
            assert!(outbox.rest(now).is_none_or(|us| us <= PACE * 3 / 2));
        }
        assert_eq!(key_at, Some(510));
        assert!(moved > 950, "{moved}");
        assert!((30..=40).contains(&packets), "{packets} packets");

        // After a pause the first one does not wait, nor does any without a pace.
        assert_eq!(outbox.collect(std::iter::once(step()), 9_000_000).len(), 1);
        assert!(outbox
            .collect(std::iter::once(step()), 9_001_000)
            .is_empty());
        outbox.set_pace(0);
        assert_eq!(outbox.collect(std::iter::once(step()), 9_002_000).len(), 1);
    }

    #[test]
    fn a_click_knows_its_place() {
        let click = |down| InputEvent::MouseButton {
            btn: MouseButton::Left,
            down,
        };
        let mut outbox = Outbox::default();
        // Everything gets lost.
        for x in 0..10 {
            outbox.add(vec![InputEvent::mouse_abs(x, 9)]);
            outbox.packet(1000);
        }
        outbox.add(vec![click(true)]);
        // The packet with the click may be so late that the moves are gone.
        let mut host = Host {
            last: outbox.number,
            ..Host::default()
        };
        host.take(&outbox.packet(2000).1);
        assert_eq!(host.seen, [InputEvent::mouse_abs(9, 9), click(true)]);
        // Then it knows.
        assert!(outbox.asks(2000));
        outbox.answered(2000);
        outbox.add(vec![click(false)]);
        host.take(&outbox.packet(3000).1);
        assert_eq!(host.seen[2..], [click(false)]);
    }

    #[test]
    fn only_consecutive_moves_are_merged() {
        let events = [
            InputEvent::mouse_abs(1, 1),
            InputEvent::mouse_abs(2, 2),
            InputEvent::key(4, true),
            InputEvent::mouse_abs(3, 3),
        ];
        assert_eq!(merged(events.iter().cloned()), events[1..]);
        let rel = |dx, dy| InputEvent::MouseMoveRel { dx, dy };
        assert_eq!(merged([rel(3, -1), rel(4, -2)].into_iter()), [rel(7, -3)]);
    }

    #[test]
    fn stick_moves_merge_but_button_presses_do_not() {
        let pad = |id, x, south| {
            let mut state = GamepadState::default().with_button(GamepadButton::South, south);
            state.axes[0] = x;
            InputEvent::Gamepad { id, state }
        };
        let events = [
            pad(0, 1, false),
            pad(0, 2, false),
            pad(0, 2, true),
            pad(0, 3, false),
            pad(1, 3, false),
        ];
        assert_eq!(merged(events.iter().cloned()), events[1..]);
    }

    #[test]
    fn long_texts_are_split_between_characters_and_packets() {
        let text = "ä".repeat(2000);
        let batches = batches([InputEvent::Text(text.clone())].into_iter());
        let mut joined = String::new();
        for batch in &batches {
            assert!(batch.iter().map(input_event_size).sum::<usize>() <= BYTES);
            for event in batch {
                let InputEvent::Text(part) = event else {
                    panic!("{event:?}")
                };
                assert!(part.len() <= TEXT);
                joined += part;
            }
        }
        assert_eq!(joined, text);
        // Nor may there be too many events in one.
        let many = super::batches((0..40).map(|k| InputEvent::key(k, true)));
        assert_eq!(many.iter().map(Vec::len).collect::<Vec<_>>(), [16, 16, 8]);
    }

    #[test]
    fn paced_moves_coalesce_while_keys_go_at_once() {
        let mut outbox = Outbox::default();
        outbox.set_pace(8_000); // 125 Hz
        let mut sent = 0u32;
        let mut total_dx = 0i32;
        // 500 Hz relative mouse stream for 200 ms (100 reports).
        for i in 0..100u64 {
            let now = 1_000_000 + i * 2_000;
            for batch in
                outbox.collect([InputEvent::MouseMoveRel { dx: 1, dy: 0 }].into_iter(), now)
            {
                sent += 1;
                for e in batch {
                    if let InputEvent::MouseMoveRel { dx, .. } = e {
                        total_dx += i32::from(dx);
                    }
                }
            }
        }
        // Flush any remaining pending move after pace elapses.
        for batch in outbox.collect(std::iter::empty(), 1_300_000) {
            sent += 1;
            for e in batch {
                if let InputEvent::MouseMoveRel { dx, .. } = e {
                    total_dx += i32::from(dx);
                }
            }
        }
        assert_eq!(total_dx, 100, "no motion lost");
        assert!(sent <= 27, "expected ~75% fewer packets, got {sent}/100");
        // Buttons bypass pace immediately.
        assert!(!outbox
            .collect([InputEvent::key(4, true)].into_iter(), 1_301_000)
            .is_empty());
        assert!(outbox
            .collect(
                [InputEvent::MouseMoveRel { dx: 1, dy: 0 }].into_iter(),
                1_302_000
            )
            .is_empty());
        assert!(outbox.rest(1_302_000).is_some_and(|w| w <= 8_000));
    }
}
