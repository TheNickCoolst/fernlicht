//! Input model shared by the client (capture) and the host (injection).

/// Mouse button identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Left button.
    Left,
    /// Right button.
    Right,
    /// Middle (wheel) button.
    Middle,
    /// Back (X1) button.
    Back,
    /// Forward (X2) button.
    Forward,
    /// Any other button, 0-based.
    Other(u8),
}

impl MouseButton {
    /// Stable wire value: Left=0, Right=1, Middle=2, Back=3, Forward=4,
    /// Other(n)=8+n.
    #[inline]
    pub fn to_u8(&self) -> u8 {
        match self {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
            MouseButton::Back => 3,
            MouseButton::Forward => 4,
            MouseButton::Other(n) => 8u8.saturating_add((*n).min(247)),
        }
    }

    /// Inverse of [`MouseButton::to_u8`].
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::MouseButton;
    /// assert_eq!(MouseButton::from_u8(0), MouseButton::Left);
    /// ```
    #[inline]
    pub fn from_u8(v: u8) -> MouseButton {
        match v {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            n if n >= 8 => MouseButton::Other(n - 8),
            _ => MouseButton::Other(0),
        }
    }
}

/// Gamepad digital button bits for [`GamepadState::buttons`].
///
/// Button names follow the SDL/Xbox layout: `South` = A / Cross,
/// `East` = B / Circle, `West` = X / Square, `North` = Y / Triangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum GamepadButton {
    /// A / Cross.
    South = 1 << 0,
    /// B / Circle.
    East = 1 << 1,
    /// X / Square.
    West = 1 << 2,
    /// Y / Triangle.
    North = 1 << 3,
    /// Left bumper.
    LeftBumper = 1 << 4,
    /// Right bumper.
    RightBumper = 1 << 5,
    /// Left trigger pressed past the digital threshold.
    LeftTrigger = 1 << 6,
    /// Right trigger pressed past the digital threshold.
    RightTrigger = 1 << 7,
    /// Select / Back / Share.
    Back = 1 << 8,
    /// Start / Menu / Options.
    Start = 1 << 9,
    /// Guide / Home / Xbox button.
    Guide = 1 << 10,
    /// Left stick click.
    LeftStick = 1 << 11,
    /// Right stick click.
    RightStick = 1 << 12,
    /// D-pad up.
    DpadUp = 1 << 13,
    /// D-pad down.
    DpadDown = 1 << 14,
    /// D-pad left.
    DpadLeft = 1 << 15,
    /// D-pad right.
    DpadRight = 1 << 16,
}

/// Full state of one gamepad, sent as a snapshot every time it changes.
///
/// Stick axes are signed 16-bit values in the range `-32768..=32767`
/// (negative = left / up). Triggers run from `0` (released) to `32767`, so
/// the default state is a controller at rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GamepadState {
    /// Bitmask of [`GamepadButton`] bits (`buttons & GamepadButton::South as u32 != 0`).
    pub buttons: u32,
    /// Axis values: `[LX, LY, RX, RY, LT, RT]`. Left stick X/Y, right stick
    /// X/Y (each `i16::MIN..=i16::MAX`) and left/right trigger (`0..=i16::MAX`).
    pub axes: [i16; 6],
}

impl GamepadState {
    /// Axis index: left stick X.
    pub const AXIS_LEFT_X: usize = 0;
    /// Axis index: left stick Y.
    pub const AXIS_LEFT_Y: usize = 1;
    /// Axis index: right stick X.
    pub const AXIS_RIGHT_X: usize = 2;
    /// Axis index: right stick Y.
    pub const AXIS_RIGHT_Y: usize = 3;
    /// Axis index: left trigger.
    pub const AXIS_LEFT_TRIGGER: usize = 4;
    /// Axis index: right trigger.
    pub const AXIS_RIGHT_TRIGGER: usize = 5;

    /// True when the given button bit is set.
    #[inline]
    pub fn button(&self, button: GamepadButton) -> bool {
        self.buttons & (button as u32) != 0
    }

    /// Set or clear a button bit, returning the new state.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{GamepadButton, GamepadState};
    /// let s = GamepadState::default().with_button(GamepadButton::South, true);
    /// assert!(s.button(GamepadButton::South));
    /// ```
    #[inline]
    pub fn with_button(mut self, button: GamepadButton, pressed: bool) -> Self {
        let bit = button as u32;
        if pressed {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        self
    }
}

/// Rumble amounts for a gamepad, mirrored on both sides.
///
/// Values are in `0..=65535`, consistent with the gamepad axis range used
/// elsewhere in the input model. Hosted in `sr-core` so it is not
/// `sr-input`-specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rumble {
    /// Weak (left) rumble motor intensity.
    pub weak_left: u16,
    /// Weak (right) rumble motor intensity.
    pub weak_right: u16,
    /// Strong (left) rumble motor intensity.
    pub strong_left: u16,
    /// Strong (right) rumble motor intensity.
    pub strong_right: u16,
}

impl Rumble {
    /// Create a rumble with the same value on all four motors.
    pub fn uniform(value: u16) -> Self {
        Rumble {
            weak_left: value,
            weak_right: value,
            strong_left: value,
            strong_right: value,
        }
    }

    /// True when any motor is non-zero.
    pub fn is_nonzero(&self) -> bool {
        self.weak_left != 0
            || self.weak_right != 0
            || self.strong_left != 0
            || self.strong_right != 0
    }
}

/// Touch contact phase for [`InputEvent::Touch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TouchPhase {
    /// Finger went down.
    Start,
    /// Finger moved while down.
    Move,
    /// Finger lifted.
    End,
    /// Touch cancelled by the system.
    Cancel,
}

/// One input event. Coordinates for absolute mouse and touch are normalized
/// to `0..=65535` across the full captured area (host scales to its desktop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// Absolute mouse position, normalized (`0..=65535`).
    MouseMoveAbs {
        /// Normalized X.
        x: u16,
        /// Normalized Y.
        y: u16,
    },
    /// Relative mouse motion in pixels (pointer-lock / FPS mode).
    MouseMoveRel {
        /// Horizontal delta in pixels (positive = right).
        dx: i16,
        /// Vertical delta in pixels (positive = down).
        dy: i16,
    },
    /// Mouse button press or release.
    MouseButton {
        /// Which button.
        btn: MouseButton,
        /// True = pressed, false = released.
        down: bool,
    },
    /// Scroll / wheel motion, high resolution (1/120 wheel detent = 120
    /// units, positive = right and up).
    Scroll {
        /// Horizontal amount.
        dx: i16,
        /// Vertical amount.
        dy: i16,
    },
    /// Keyboard key transition, USB HID usage page 0x07 usage id
    /// (for example `0x04` = A, `0x29` = Escape).
    Key {
        /// HID usage id (keyboard page).
        hid_usage: u16,
        /// True = pressed, false = released.
        down: bool,
    },
    /// Keyboard text input (IME / dead keys / unicode), UTF-8.
    Text(String),
    /// Gamepad state snapshot (`id` = 0-based gamepad index).
    Gamepad {
        /// Gamepad index.
        id: u8,
        /// New state.
        state: GamepadState,
    },
    /// Touch contact, normalized coordinates (`0..=65535`).
    Touch {
        /// Contact id.
        id: u8,
        /// Normalized X.
        x: u16,
        /// Normalized Y.
        y: u16,
        /// Contact phase.
        phase: TouchPhase,
    },
}

impl InputEvent {
    /// Convenience constructor for a key press/release.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::InputEvent;
    /// assert_eq!(InputEvent::key(0x04, true), InputEvent::Key { hid_usage: 0x04, down: true });
    /// ```
    pub fn key(hid_usage: u16, down: bool) -> Self {
        InputEvent::Key { hid_usage, down }
    }

    /// Convenience constructor for an absolute mouse move.
    pub fn mouse_abs(x: u16, y: u16) -> Self {
        InputEvent::MouseMoveAbs { x, y }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_button_wire_roundtrip() {
        for b in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Back,
            MouseButton::Forward,
            MouseButton::Other(0),
            MouseButton::Other(7),
        ] {
            assert_eq!(MouseButton::from_u8(b.to_u8()), b);
        }
    }

    #[test]
    fn gamepad_bits() {
        let s = GamepadState::default()
            .with_button(GamepadButton::South, true)
            .with_button(GamepadButton::DpadLeft, true);
        assert!(s.button(GamepadButton::South));
        assert!(s.button(GamepadButton::DpadLeft));
        assert!(!s.button(GamepadButton::North));
        let s2 = s.with_button(GamepadButton::South, false);
        assert!(!s2.button(GamepadButton::South));
        assert!(s2.button(GamepadButton::DpadLeft));
        assert_eq!(GamepadState::AXIS_RIGHT_TRIGGER, 5);
    }

    #[test]
    fn touch_phase_variants() {
        assert_ne!(TouchPhase::Start, TouchPhase::End);
        assert_eq!(TouchPhase::Cancel, TouchPhase::Cancel);
    }

    #[test]
    fn input_event_variants_equality() {
        assert_eq!(
            InputEvent::mouse_abs(1, 2),
            InputEvent::MouseMoveAbs { x: 1, y: 2 }
        );
        assert_eq!(
            InputEvent::Scroll { dx: 1, dy: 2 },
            InputEvent::Scroll { dx: 1, dy: 2 }
        );
        assert_eq!(
            InputEvent::Touch {
                id: 1,
                x: 2,
                y: 3,
                phase: TouchPhase::Start
            },
            InputEvent::Touch {
                id: 1,
                x: 2,
                y: 3,
                phase: TouchPhase::Start
            }
        );
    }

    #[test]
    fn mouse_button_other_roundtrip_all() {
        for n in 0..=200u8 {
            let b = MouseButton::Other(n);
            // to_u8 saturates at 255; roundtrip only guaranteed for n <= 247
            if n <= 247 {
                assert_eq!(MouseButton::from_u8(b.to_u8()), b);
            }
        }
    }

    #[test]
    fn gamepad_default_state() {
        let s = GamepadState::default();
        assert_eq!(s.buttons, 0);
        assert_eq!(s.axes, [0; 6]);
        assert!(!s.button(GamepadButton::South));
    }

    #[test]
    fn rumble_uniform_and_nonzero() {
        let r = Rumble::uniform(5);
        assert!(r.is_nonzero());
        assert!(!Rumble::default().is_nonzero());
    }

    #[test]
    fn event_helpers() {
        assert_eq!(
            InputEvent::key(0x04, true),
            InputEvent::Key {
                hid_usage: 0x04,
                down: true
            }
        );
        assert_eq!(
            InputEvent::mouse_abs(0, 65535),
            InputEvent::MouseMoveAbs { x: 0, y: 65535 }
        );
    }

    #[test]
    fn mouse_button_from_u8_roundtrip() {
        for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            let u = b.to_u8();
            assert_eq!(MouseButton::from_u8(u), b);
        }
        // Other(n) round-trips for small n
        let o = MouseButton::Other(3);
        assert_eq!(MouseButton::from_u8(o.to_u8()), o);
        // High values saturate
        assert_eq!(MouseButton::from_u8(255).to_u8(), 255);
    }

    #[test]
    fn gamepad_with_button() {
        let mut s = GamepadState::default();
        s = s.with_button(GamepadButton::South, true);
        assert!(s.button(GamepadButton::South));
        s = s.with_button(GamepadButton::South, false);
        assert!(!s.button(GamepadButton::South));
    }
}
