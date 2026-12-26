//! Virtual Xbox 360 controllers on Windows, through the ViGEmBus driver.

use sr_core::{GamepadButton, GamepadState};

/// What the driver takes, in XInput's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XboxReport {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    /// Left X, left Y, right X, right Y; up is positive here.
    pub sticks: [i16; 4],
}

const BUTTONS: [(GamepadButton, u16); 15] = [
    (GamepadButton::DpadUp, 0x0001),
    (GamepadButton::DpadDown, 0x0002),
    (GamepadButton::DpadLeft, 0x0004),
    (GamepadButton::DpadRight, 0x0008),
    (GamepadButton::Start, 0x0010),
    (GamepadButton::Back, 0x0020),
    (GamepadButton::LeftStick, 0x0040),
    (GamepadButton::RightStick, 0x0080),
    (GamepadButton::LeftBumper, 0x0100),
    (GamepadButton::RightBumper, 0x0200),
    (GamepadButton::Guide, 0x0400),
    (GamepadButton::South, 0x1000),
    (GamepadButton::East, 0x2000),
    (GamepadButton::West, 0x4000),
    (GamepadButton::North, 0x8000),
];

/// Translate the protocol's state.
pub fn xbox_report(state: &GamepadState) -> XboxReport {
    let trigger = |axis: usize, button| {
        let analog = (state.axes[axis].max(0) >> 7) as u8;
        // Controllers with plain trigger buttons only send the button.
        if analog == 0 && state.button(button) {
            u8::MAX
        } else {
            analog
        }
    };
    let up = |axis: usize| state.axes[axis].saturating_neg();
    XboxReport {
        buttons: BUTTONS
            .iter()
            .filter(|(b, _)| state.button(*b))
            .fold(0, |bits, (_, bit)| bits | bit),
        left_trigger: trigger(GamepadState::AXIS_LEFT_TRIGGER, GamepadButton::LeftTrigger),
        right_trigger: trigger(
            GamepadState::AXIS_RIGHT_TRIGGER,
            GamepadButton::RightTrigger,
        ),
        sticks: [
            state.axes[GamepadState::AXIS_LEFT_X],
            up(GamepadState::AXIS_LEFT_Y),
            state.axes[GamepadState::AXIS_RIGHT_X],
            up(GamepadState::AXIS_RIGHT_Y),
        ],
    }
}

#[cfg(target_os = "windows")]
pub use imp::VirtualPads;

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use sr_core::{Error, GamepadState, Result};
    use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

    /// XInput knows four controllers.
    const MAX_PADS: usize = 4;

    /// The driver only takes a state while Windows is asking the controller for one, and
    /// else says this: ERROR_NO_MORE_ITEMS. The state would be lost.
    const NOT_ASKED: vigem_client::Error = vigem_client::Error::WinError(259);
    /// So long may it take until Windows asks for the first time, and then for the next.
    const FIRST: Duration = Duration::from_millis(300);
    const NEXT: Duration = Duration::from_millis(5);
    const PAUSE: Duration = Duration::from_millis(1);

    struct Pad {
        target: Xbox360Wired<Arc<Client>>,
        /// How long to wait until a state is asked for.
        patience: Duration,
    }

    impl Pad {
        fn update(&mut self, state: &XGamepad) -> std::result::Result<(), vigem_client::Error> {
            let start = Instant::now();
            loop {
                match self.target.update(state) {
                    Err(e) if e == NOT_ASKED && start.elapsed() < self.patience => {
                        std::thread::sleep(PAUSE);
                    }
                    done => {
                        // A controller that does not work must not hold up all the rest.
                        self.patience = if done.is_ok() { NEXT } else { Duration::ZERO };
                        return done;
                    }
                }
            }
        }
    }

    /// The session's virtual controllers. Each is plugged in with its first
    /// state and unplugged on drop.
    #[derive(Default)]
    pub struct VirtualPads {
        bus: Option<Arc<Client>>,
        /// The driver is missing or refused; said once, then left alone.
        broken: bool,
        pads: [Option<Pad>; MAX_PADS],
    }

    impl std::fmt::Debug for VirtualPads {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let plugged = self.pads.iter().flatten().count();
            write!(f, "VirtualPads({plugged})")
        }
    }

    impl VirtualPads {
        /// Apply one state to controller `id`.
        pub fn update(&mut self, id: u8, state: &GamepadState) -> Result<()> {
            let index = usize::from(id);
            if self.broken || index >= MAX_PADS {
                return Ok(());
            }
            if self.pads[index].is_none() {
                match self.plug_in() {
                    Ok(pad) => {
                        log::info!("controller {} plugged in", index + 1);
                        self.pads[index] = Some(pad);
                    }
                    Err(e) => {
                        self.broken = true;
                        log::error!(
                            "no controllers for games: {e}. They need the ViGEmBus driver: \
                             run \"winget install ViGEm.ViGEmBus\" and connect again."
                        );
                        return Ok(());
                    }
                }
            }
            let Some(pad) = &mut self.pads[index] else {
                return Ok(());
            };
            let r = super::xbox_report(state);
            pad.update(&XGamepad {
                buttons: XButtons { raw: r.buttons },
                left_trigger: r.left_trigger,
                right_trigger: r.right_trigger,
                thumb_lx: r.sticks[0],
                thumb_ly: r.sticks[1],
                thumb_rx: r.sticks[2],
                thumb_ry: r.sticks[3],
            })
            .map_err(|e| Error::platform(format!("virtual controller: {e}")))
        }

        fn plug_in(&mut self) -> std::result::Result<Pad, vigem_client::Error> {
            let bus = match &self.bus {
                Some(bus) => Arc::clone(bus),
                None => {
                    let bus = Arc::new(Client::connect()?);
                    self.bus = Some(Arc::clone(&bus));
                    bus
                }
            };
            let mut target = Xbox360Wired::new(bus, TargetId::XBOX360_WIRED);
            target.plugin()?;
            target.wait_ready()?;
            Ok(Pad {
                target,
                patience: FIRST,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_becomes_an_xinput_report() {
        assert_eq!(xbox_report(&GamepadState::default()), XboxReport::default());
        let mut state = GamepadState::default()
            .with_button(GamepadButton::South, true)
            .with_button(GamepadButton::DpadRight, true)
            .with_button(GamepadButton::RightTrigger, true);
        state.axes = [i16::MIN, i16::MIN, 5, i16::MAX, i16::MAX, 0];
        assert_eq!(
            xbox_report(&state),
            XboxReport {
                buttons: 0x1008,
                left_trigger: 255,
                right_trigger: 255,
                // Up is negative on the wire and positive in XInput.
                sticks: [i16::MIN, i16::MAX, 5, -i16::MAX],
            }
        );
        state.axes[GamepadState::AXIS_LEFT_TRIGGER] = i16::MIN;
        assert_eq!(xbox_report(&state).left_trigger, 0);
    }
}
