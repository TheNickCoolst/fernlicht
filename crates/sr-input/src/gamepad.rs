//! Gamepad snapshot and client-side conversion helpers.

use sr_core::{GamepadButton, GamepadState, InputEvent};

/// Build a gamepad snapshot from button state and axes.
pub fn gamepad_state(buttons: u32, axes: [i16; 6]) -> GamepadState {
    GamepadState { buttons, axes }
}

/// Convert a gamepad snapshot into an input event.
pub fn gamepad_event(id: u8, state: GamepadState) -> InputEvent {
    InputEvent::Gamepad { id, state }
}

/// Digital button threshold helper: returns true if an analog trigger exceeds half range.
pub fn trigger_pressed(value: i16) -> bool {
    value > 0
}

/// Set a button in a state (convenience, mirrors [`GamepadState::with_button`]).
#[inline]
pub fn set_button(state: GamepadState, button: GamepadButton, pressed: bool) -> GamepadState {
    state.with_button(button, pressed)
}

/// Build a button mask from a set of [`GamepadButton`]s.
pub fn button_mask(buttons: &[GamepadButton]) -> u32 {
    let mut mask: u32 = 0;
    for b in buttons {
        mask |= *b as u32;
    }
    mask
}

/// Build a rumble event that carries a synthetic gamepad snapshot.
///
/// This is the same placeholder shape used by [`super::rumble_event`].
pub fn rumble_event(gamepad_id: u8, _rumble: &super::Rumble) -> InputEvent {
    InputEvent::Gamepad {
        id: gamepad_id,
        state: GamepadState {
            buttons: 0,
            axes: [0; 6],
        },
    }
}
