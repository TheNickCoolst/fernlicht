#![forbid(unsafe_code)]
//! Joy-Con 2 over Bluetooth LE, turned into input events for the host.
//!
//! This crate knows the protocol but no Bluetooth API: the platform side
//! scans, connects and hands the notifications to [`JoyCons::report`].
//!
//! Two Joy-Cons act as one upright controller, a single one is held sideways.
//! The C button (or holding the capture button) switches to mouse mode, where
//! the optical sensor moves the pointer. Buttons, calibration and speeds are
//! those of joycon2mouse.

mod ble;
mod stick;

pub use ble::{is_joycon, setup_commands, side_of, COMMAND_UUID, INPUT_UUID, MANUFACTURER_ID};

use sr_core::{GamepadButton as Pad, GamepadState, InputEvent, MouseButton};
use stick::Stick;

/// Which half a Joy-Con is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Minus button, directional buttons.
    Left,
    /// Plus button, A/B/X/Y.
    Right,
}

// Button bits of a report.
const Y: u32 = 0x1;
const X: u32 = 0x2;
const B: u32 = 0x4;
const A: u32 = 0x8;
const R_SR: u32 = 0x10;
const R_SL: u32 = 0x20;
const R: u32 = 0x40;
const ZR: u32 = 0x80;
const MINUS: u32 = 0x100;
const PLUS: u32 = 0x200;
const RS: u32 = 0x400;
const LS: u32 = 0x800;
const HOME: u32 = 0x1000;
const CAPTURE: u32 = 0x2000;
const C: u32 = 0x4000;
const DOWN: u32 = 0x1_0000;
const UP: u32 = 0x2_0000;
const RIGHT: u32 = 0x4_0000;
const LEFT: u32 = 0x8_0000;
const L_SR: u32 = 0x10_0000;
const L_SL: u32 = 0x20_0000;
const L: u32 = 0x40_0000;
const ZL: u32 = 0x80_0000;

/// Buttons a half really has; the other bits of its report mean nothing.
fn own_buttons(side: Side) -> u32 {
    match side {
        Side::Left => 0xFF_0000 | MINUS | LS | CAPTURE,
        Side::Right => 0xFF | PLUS | RS | HOME | C,
    }
}

type Table = &'static [(u32, Pad)];

/// Two halves held upright. A is the game's A, as printed on the button.
const UPRIGHT: Table = &[
    (A, Pad::South),
    (B, Pad::East),
    (X, Pad::West),
    (Y, Pad::North),
    (L, Pad::LeftBumper),
    (R, Pad::RightBumper),
    (ZL, Pad::LeftTrigger),
    (ZR, Pad::RightTrigger),
    (MINUS, Pad::Back),
    (PLUS, Pad::Start),
    (HOME, Pad::Guide),
    (LS, Pad::LeftStick),
    (RS, Pad::RightStick),
    (UP, Pad::DpadUp),
    (DOWN, Pad::DpadDown),
    (LEFT, Pad::DpadLeft),
    (RIGHT, Pad::DpadRight),
];

/// One half held sideways, SL and SR on top.
const SIDEWAYS_LEFT: Table = &[
    (DOWN, Pad::South),
    (LEFT, Pad::East),
    (RIGHT, Pad::West),
    (UP, Pad::North),
    (L_SL, Pad::LeftBumper),
    (L_SR, Pad::RightBumper),
    (MINUS, Pad::Start),
    (LS, Pad::LeftStick),
];
const SIDEWAYS_RIGHT: Table = &[
    (X, Pad::South),
    (A, Pad::East),
    (Y, Pad::West),
    (B, Pad::North),
    (R_SL, Pad::LeftBumper),
    (R_SR, Pad::RightBumper),
    (PLUS, Pad::Start),
    (HOME, Pad::Guide),
    (RS, Pad::LeftStick),
];

/// What a button does in mouse mode.
#[derive(Clone, Copy)]
enum Action {
    Click(MouseButton),
    /// Keys pressed together, as USB HID usages.
    Keys(&'static [u16]),
    /// A key that repeats while held.
    Repeat(u16),
}

const KEY_ENTER: u16 = 0x28;
const KEY_ESCAPE: u16 = 0x29;
const KEY_BACKSPACE: u16 = 0x2A;
const KEY_TAB: u16 = 0x2B;
const KEY_SPACE: u16 = 0x2C;
const KEY_RIGHT: u16 = 0x4F;
const KEY_LEFT: u16 = 0x50;
const KEY_DOWN: u16 = 0x51;
const KEY_UP: u16 = 0x52;
const KEY_ALT: u16 = 0xE2;
const KEY_GUI: u16 = 0xE3;

const MOUSE_MODE: &[(u32, Action)] = &[
    (
        R | L | L_SL | R_SL | LS | RS,
        Action::Click(MouseButton::Left),
    ),
    (ZR | ZL | L_SR | R_SR, Action::Click(MouseButton::Right)),
    (A, Action::Keys(&[KEY_ENTER])),
    (B, Action::Keys(&[KEY_ESCAPE])),
    (X, Action::Keys(&[KEY_SPACE])),
    (Y, Action::Repeat(KEY_BACKSPACE)),
    (UP, Action::Repeat(KEY_UP)),
    (DOWN, Action::Repeat(KEY_DOWN)),
    (LEFT, Action::Repeat(KEY_LEFT)),
    (RIGHT, Action::Repeat(KEY_RIGHT)),
    (PLUS, Action::Keys(&[KEY_ALT, KEY_TAB])),
    (MINUS, Action::Keys(&[KEY_GUI])),
    (HOME, Action::Keys(&[KEY_GUI, KEY_TAB])),
];

/// Pointer speed with the stick fully tilted, per second.
const CURSOR_SPEED: f64 = 1400.0;
/// Wheel units with the stick fully tilted, per second (120 are one notch).
const SCROLL_SPEED: f64 = 1200.0;
/// Stick play in mouse mode.
const POINTER_DEADZONE: f64 = 0.25;
/// Holding the capture button this long switches the mode.
const CAPTURE_HOLD_US: u64 = 800_000;
const REPEAT_DELAY_US: u64 = 450_000;
const REPEAT_INTERVAL_US: u64 = 50_000;
/// A half that went silent no longer counts for the shared controller.
const STALE_US: u64 = 300_000;
/// Shortest report with buttons, sticks and sensor.
const REPORT_LEN: usize = 0x18;

struct Half {
    stick: Stick,
    x: f64,
    y: f64,
    buttons: u32,
    /// Counters of the optical sensor at the last report.
    sensor: Option<(i16, i16)>,
    seen_us: u64,
    capture_us: Option<u64>,
    /// Index into `MOUSE_MODE` and when the key repeats next.
    repeat: Option<(usize, u64)>,
}

impl Half {
    fn new(now: u64) -> Half {
        Half {
            stick: Stick::default(),
            x: 0.0,
            y: 0.0,
            buttons: 0,
            sensor: None,
            seen_us: now,
            capture_us: None,
            repeat: None,
        }
    }
}

/// State of the connected Joy-Cons, one pair at most.
#[derive(Default)]
pub struct JoyCons {
    id: u8,
    halves: [Option<Half>; 2],
    mouse_mode: bool,
    sent: GamepadState,
    /// Bit per entry of `MOUSE_MODE` that is held.
    held: u32,
    motion: (f64, f64),
    scroll: (f64, f64),
}

impl JoyCons {
    /// Events carry `id` as the controller number.
    pub fn new(id: u8) -> JoyCons {
        JoyCons {
            id,
            ..JoyCons::default()
        }
    }

    /// Whether the Joy-Cons currently act as a mouse.
    pub fn mouse_mode(&self) -> bool {
        self.mouse_mode
    }

    /// Whether `side` has sent anything since it was connected.
    pub fn connected(&self, side: Side) -> bool {
        self.halves[side as usize].is_some()
    }

    /// Switch between controller and mouse; everything held is released.
    pub fn set_mouse_mode(&mut self, on: bool, out: &mut Vec<InputEvent>) {
        if on != self.mouse_mode {
            self.release(out);
            self.mouse_mode = on;
        }
    }

    /// The half is gone.
    pub fn disconnected(&mut self, side: Side, out: &mut Vec<InputEvent>) {
        self.halves[side as usize] = None;
        self.release(out);
    }

    /// Release everything that is held on the host.
    pub fn release(&mut self, out: &mut Vec<InputEvent>) {
        self.press(0, out);
        self.send_pad(GamepadState::default(), out);
        self.motion = (0.0, 0.0);
        self.scroll = (0.0, 0.0);
        for half in self.halves.iter_mut().flatten() {
            half.sensor = None;
            half.repeat = None;
        }
    }

    /// Take in one notification and append what the host should do.
    pub fn report(&mut self, side: Side, now_us: u64, data: &[u8], out: &mut Vec<InputEvent>) {
        if data.len() < REPORT_LEN {
            return;
        }
        let index = side as usize;
        if self.halves[index].is_none() {
            // The other half changes its role (sideways to upright).
            self.release(out);
        }
        let single = self.halves[1 - index].is_none();
        let half = self.halves[index].get_or_insert_with(|| Half::new(now_us));
        let elapsed = now_us.saturating_sub(half.seen_us).min(50_000) as f64 / 1e6;
        half.seen_us = now_us;

        let raw = u32::from_le_bytes([data[4], data[5], data[6], 0]) & own_buttons(side);
        let pressed = raw & !half.buttons;
        half.buttons = raw;
        let at = match side {
            Side::Left => 10,
            Side::Right => 13,
        };
        let (x, y) = half.stick.read([data[at], data[at + 1], data[at + 2]]);
        (half.x, half.y) = match (single, side) {
            (false, _) => (x, y),
            (true, Side::Left) => (-y, x),
            (true, Side::Right) => (y, -x),
        };

        if pressed & CAPTURE != 0 {
            half.capture_us = Some(now_us);
        } else if raw & CAPTURE == 0 {
            half.capture_us = None;
        }
        let held_long = half
            .capture_us
            .is_some_and(|t| now_us.saturating_sub(t) >= CAPTURE_HOLD_US);
        if held_long {
            half.capture_us = None;
        }
        if held_long || pressed & C != 0 {
            let on = !self.mouse_mode;
            self.set_mouse_mode(on, out);
            return;
        }

        if self.mouse_mode {
            let sensor = (
                i16::from_le_bytes([data[0x10], data[0x11]]),
                i16::from_le_bytes([data[0x12], data[0x13]]),
            );
            self.act_as_mouse(side, single, now_us, elapsed, sensor, out);
        } else {
            let state = self.pad(now_us);
            self.send_pad(state, out);
        }
    }

    /// The shared controller of all halves that are alive.
    fn pad(&self, now_us: u64) -> GamepadState {
        let single = self.halves.iter().flatten().count() == 1;
        let mut state = GamepadState::default();
        for (index, half) in self.halves.iter().enumerate() {
            let Some(half) = half else { continue };
            if now_us.saturating_sub(half.seen_us) > STALE_US {
                continue;
            }
            let table = match (single, index) {
                (false, _) => UPRIGHT,
                (true, 0) => SIDEWAYS_LEFT,
                (true, _) => SIDEWAYS_RIGHT,
            };
            for &(bit, button) in table {
                if half.buttons & bit != 0 {
                    state = state.with_button(button, true);
                }
            }
            let (x, y) = stick::shape(half.x, half.y);
            let axis = if single || index == 0 {
                GamepadState::AXIS_LEFT_X
            } else {
                GamepadState::AXIS_RIGHT_X
            };
            state.axes[axis] = x;
            // The protocol counts downwards, the stick upwards.
            state.axes[axis + 1] = -y;
        }
        for (button, axis) in [
            (Pad::LeftTrigger, GamepadState::AXIS_LEFT_TRIGGER),
            (Pad::RightTrigger, GamepadState::AXIS_RIGHT_TRIGGER),
        ] {
            if state.button(button) {
                state.axes[axis] = i16::MAX;
            }
        }
        state
    }

    fn send_pad(&mut self, state: GamepadState, out: &mut Vec<InputEvent>) {
        if state != self.sent {
            self.sent = state;
            out.push(InputEvent::Gamepad { id: self.id, state });
        }
    }

    fn act_as_mouse(
        &mut self,
        side: Side,
        single: bool,
        now_us: u64,
        elapsed: f64,
        sensor: (i16, i16),
        out: &mut Vec<InputEvent>,
    ) {
        let buttons = self
            .halves
            .iter()
            .flatten()
            .fold(0, |all, half| all | half.buttons);
        let mut wanted = 0;
        for (i, (bits, _)) in MOUSE_MODE.iter().enumerate() {
            if buttons & bits != 0 {
                wanted |= 1 << i;
            }
        }
        let fresh = wanted & !self.held;
        self.press(wanted, out);

        let Some(half) = &mut self.halves[side as usize] else {
            return;
        };
        for (i, (bits, action)) in MOUSE_MODE.iter().enumerate() {
            let Action::Repeat(hid_usage) = *action else {
                continue;
            };
            if half.buttons & bits == 0 {
                if half.repeat.is_some_and(|(k, _)| k == i) {
                    half.repeat = None;
                }
            } else if fresh & (1 << i) != 0 {
                half.repeat = Some((i, now_us + REPEAT_DELAY_US));
            } else if half.repeat.is_some_and(|(k, due)| k == i && now_us >= due) {
                half.repeat = Some((i, now_us + REPEAT_INTERVAL_US));
                out.push(InputEvent::key(hid_usage, true));
            }
        }

        if let Some((ox, oy)) = half.sensor.replace(sensor) {
            let dx = f64::from(sensor.0.wrapping_sub(ox));
            let dy = f64::from(sensor.1.wrapping_sub(oy));
            // Larger jumps are the counter starting over.
            if dx.abs() < 2000.0 && dy.abs() < 2000.0 {
                self.motion.0 += dx;
                self.motion.1 += dy;
            }
        }
        let tilt = half.x.hypot(half.y);
        if tilt > POINTER_DEADZONE {
            let speed = ((tilt - POINTER_DEADZONE) / (1.0 - POINTER_DEADZONE)).min(1.0);
            let speed = speed * speed / tilt * elapsed;
            if single || side == Side::Right {
                self.motion.0 += half.x * speed * CURSOR_SPEED;
                self.motion.1 -= half.y * speed * CURSOR_SPEED;
            } else {
                self.scroll.0 += half.x * speed * SCROLL_SPEED;
                self.scroll.1 += half.y * speed * SCROLL_SPEED;
            }
        }
        if let Some((dx, dy)) = whole(&mut self.motion) {
            out.push(InputEvent::MouseMoveRel { dx, dy });
        }
        if let Some((dx, dy)) = whole(&mut self.scroll) {
            out.push(InputEvent::Scroll { dx, dy });
        }
    }

    /// Hold exactly the actions in `wanted`.
    fn press(&mut self, wanted: u32, out: &mut Vec<InputEvent>) {
        for (i, (_, action)) in MOUSE_MODE.iter().enumerate() {
            let bit = 1 << i;
            if (wanted ^ self.held) & bit == 0 {
                continue;
            }
            let down = wanted & bit != 0;
            match *action {
                Action::Click(btn) => out.push(InputEvent::MouseButton { btn, down }),
                Action::Repeat(key) => out.push(InputEvent::key(key, down)),
                Action::Keys(keys) if down => {
                    out.extend(keys.iter().map(|&k| InputEvent::key(k, true)));
                }
                Action::Keys(keys) => {
                    out.extend(keys.iter().rev().map(|&k| InputEvent::key(k, false)));
                }
            }
        }
        self.held = wanted;
    }
}

/// Take the whole part out of `sum` and keep the rest for the next time.
fn whole(sum: &mut (f64, f64)) -> Option<(i16, i16)> {
    let (dx, dy) = (sum.0.trunc(), sum.1.trunc());
    if dx == 0.0 && dy == 0.0 {
        return None;
    }
    sum.0 -= dx;
    sum.1 -= dy;
    // `as` saturates.
    Some((dx as i16, dy as i16))
}

#[cfg(test)]
mod tests;
