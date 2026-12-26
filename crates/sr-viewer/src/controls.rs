//! Sends input to a running session and gives controllers their numbers.

use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use sr_core::{GamepadState, InputEvent};
use sr_joycon::{JoyCons, Side};
use sr_transport::Waker;

/// The host offers this many controllers.
const SLOTS: usize = 4;
/// The pair of Joy-Cons among the controller sources.
const JOYCONS: i64 = i64::MIN;

#[derive(Default)]
struct State {
    joycons: JoyCons,
    /// Which source uses which controller number.
    slots: [Option<i64>; SLOTS],
}

impl State {
    fn slot(&mut self, source: i64) -> Option<u8> {
        let free = || self.slots.iter().position(Option::is_none);
        let index = self
            .slots
            .iter()
            .position(|s| *s == Some(source))
            .or_else(free)?;
        self.slots[index] = Some(source);
        Some(index as u8)
    }

    /// Give the source's number back; the controller is left at rest.
    fn free(&mut self, source: i64) -> Option<InputEvent> {
        let index = self.slots.iter().position(|s| *s == Some(source))?;
        self.slots[index] = None;
        Some(InputEvent::Gamepad {
            id: index as u8,
            state: GamepadState::default(),
        })
    }
}

/// Input of one session, usable from any thread.
pub struct Controls {
    tx: Mutex<Sender<InputEvent>>,
    waker: Waker,
    start: Instant,
    state: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Controls {
    /// `tx` feeds the session that `waker` belongs to.
    pub fn new(tx: Sender<InputEvent>, waker: Waker) -> Controls {
        Controls {
            tx: Mutex::new(tx),
            waker,
            start: Instant::now(),
            state: Mutex::default(),
        }
    }

    /// Send events to the host right away.
    pub fn send(&self, events: impl IntoIterator<Item = InputEvent>) {
        let mut any = false;
        let tx = lock(&self.tx);
        for event in events {
            // Fails only after the session has ended.
            any |= tx.send(event).is_ok();
        }
        drop(tx);
        if any {
            self.waker.wake();
        }
    }

    /// State of an ordinary controller; `source` is any number that stays the
    /// same while it is connected.
    pub fn pad(&self, source: i64, state: GamepadState) {
        // Sent under the lock, so that states cannot overtake each other.
        let mut s = lock(&self.state);
        if let Some(id) = s.slot(source) {
            self.send([InputEvent::Gamepad { id, state }]);
        }
    }

    /// An ordinary controller was disconnected.
    pub fn pad_gone(&self, source: i64) {
        let mut s = lock(&self.state);
        let event = s.free(source);
        self.send(event);
    }

    /// A Joy-Con sent a report. Returns whether they act as a mouse.
    pub fn joycon(&self, side: Side, report: &[u8]) -> bool {
        let mut s = lock(&self.state);
        let mut events = Vec::new();
        let now = self.start.elapsed().as_micros() as u64;
        s.joycons.report(side, now, report, &mut events);
        self.send_joycons(&mut s, events);
        s.joycons.mouse_mode()
    }

    /// A Joy-Con was disconnected.
    pub fn joycon_gone(&self, side: Side) {
        let mut s = lock(&self.state);
        let mut events = Vec::new();
        s.joycons.disconnected(side, &mut events);
        self.send_joycons(&mut s, events);
        if !s.joycons.connected(Side::Left) && !s.joycons.connected(Side::Right) {
            s.free(JOYCONS);
        }
    }

    /// Let go of everything the Joy-Cons hold, for example because the app
    /// went to the background.
    pub fn release_joycons(&self) {
        let mut s = lock(&self.state);
        let mut events = Vec::new();
        s.joycons.release(&mut events);
        self.send_joycons(&mut s, events);
    }

    fn send_joycons(&self, s: &mut State, mut events: Vec<InputEvent>) {
        for event in &mut events {
            if let InputEvent::Gamepad { id, .. } = event {
                // Without a free number the last one is shared.
                *id = s.slot(JOYCONS).unwrap_or(SLOTS as u8 - 1);
            }
        }
        self.send(events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::GamepadButton;
    use sr_transport::{Stages, Transport, TransportConfig};

    #[test]
    fn controllers_keep_their_number_until_they_leave() {
        let loopback = "127.0.0.1:0".parse().unwrap();
        let transport = Transport::bind(
            loopback,
            "127.0.0.1:9".parse().unwrap(),
            TransportConfig::default(),
            Stages::default(),
            None,
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let controls = Controls::new(tx, transport.waker());
        let pressed = GamepadState::default().with_button(GamepadButton::South, true);
        let mut report = [0u8; 0x18];
        report[4] = 0x8; // A

        controls.pad(70, pressed);
        controls.joycon(Side::Right, &report);
        controls.pad(71, pressed);
        controls.pad(70, GamepadState::default());
        controls.pad_gone(70);
        controls.pad_gone(70);
        controls.pad(72, pressed);
        controls.joycon_gone(Side::Right);
        controls.pad(73, pressed);
        let ids: Vec<(u8, bool)> = rx
            .try_iter()
            .map(|e| match e {
                InputEvent::Gamepad { id, state } => (id, state != GamepadState::default()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            [
                (0, true),
                (1, true),
                (2, true),
                (0, false),
                (0, false),
                (0, true),
                (1, false),
                (1, true)
            ]
        );
    }
}
