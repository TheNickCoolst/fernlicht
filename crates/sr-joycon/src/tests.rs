use super::*;

struct Rig {
    joycons: JoyCons,
    now: u64,
}

impl Rig {
    /// Both sticks have had time to find their centre at (2000, 2100).
    fn new(sides: &[Side]) -> Rig {
        let mut rig = Rig {
            joycons: JoyCons::new(0),
            now: 0,
        };
        for _ in 0..12 {
            for &side in sides {
                assert!(rig.feed(side, 0, 2000, 2100, (0, 0)).is_empty());
            }
        }
        rig
    }

    fn feed(
        &mut self,
        side: Side,
        buttons: u32,
        x: u16,
        y: u16,
        sensor: (i16, i16),
    ) -> Vec<InputEvent> {
        self.now += 15_000;
        let mut data = [0u8; 0x3C];
        data[4..7].copy_from_slice(&buttons.to_le_bytes()[..3]);
        let at = if side == Side::Left { 10 } else { 13 };
        data[at] = x as u8;
        data[at + 1] = (x >> 8) as u8 | ((y & 0xF) << 4) as u8;
        data[at + 2] = (y >> 4) as u8;
        data[0x10..0x12].copy_from_slice(&sensor.0.to_le_bytes());
        data[0x12..0x14].copy_from_slice(&sensor.1.to_le_bytes());
        let mut out = Vec::new();
        self.joycons.report(side, self.now, &data, &mut out);
        out
    }

    fn buttons(&mut self, side: Side, buttons: u32) -> Vec<InputEvent> {
        self.feed(side, buttons, 2000, 2100, (0, 0))
    }
}

fn pad(events: &[InputEvent]) -> GamepadState {
    match events {
        [InputEvent::Gamepad { id: 0, state }] => *state,
        other => panic!("one gamepad event expected: {other:?}"),
    }
}

#[test]
fn a_pair_is_one_upright_controller() {
    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    let s = pad(&rig.buttons(Side::Right, A | ZR));
    assert!(s.button(Pad::South) && s.button(Pad::RightTrigger));
    assert_eq!(s.axes, [0, 0, 0, 0, 0, i16::MAX]);
    let s = pad(&rig.buttons(Side::Left, UP | L));
    assert!(s.button(Pad::South), "the other half stays pressed");
    assert!(s.button(Pad::DpadUp) && s.button(Pad::LeftBumper));
    // Nothing changed, nothing sent.
    assert!(rig.buttons(Side::Left, UP | L).is_empty());
    // Bits that belong to the other half are noise.
    assert!(rig.buttons(Side::Left, UP | L | B).is_empty());
}

#[test]
fn sticks_reach_their_ends_and_up_is_negative() {
    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    let s = pad(&rig.feed(Side::Left, 0, 2000, 2100 + 1200, (0, 0)));
    assert_eq!(s.axes[..4], [0, -i16::MAX, 0, 0]);
    let s = pad(&rig.feed(Side::Right, 0, 2000 - 1200, 2100, (0, 0)));
    assert_eq!(s.axes[..4], [0, -i16::MAX, -i16::MAX, 0]);
    let s = pad(&rig.feed(Side::Left, 0, 2030, 2120, (0, 0)));
    assert_eq!(s.axes[..2], [0, 0], "play around the centre");
}

#[test]
fn a_single_half_is_held_sideways() {
    let mut rig = Rig::new(&[Side::Left]);
    let s = pad(&rig.buttons(Side::Left, DOWN | L_SL | MINUS));
    assert!(s.button(Pad::South) && s.button(Pad::LeftBumper) && s.button(Pad::Start));
    // Upright "right" points down when the left half lies on its side.
    rig.buttons(Side::Left, 0);
    let s = pad(&rig.feed(Side::Left, 0, 2000 + 1200, 2100, (0, 0)));
    assert_eq!(s.axes[..2], [0, -i16::MAX]);

    let mut rig = Rig::new(&[Side::Right]);
    let s = pad(&rig.buttons(Side::Right, X | R_SR));
    assert!(s.button(Pad::South) && s.button(Pad::RightBumper));
}

#[test]
fn a_lost_half_releases_its_buttons() {
    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    rig.buttons(Side::Right, A);
    let mut out = Vec::new();
    rig.joycons.disconnected(Side::Right, &mut out);
    assert_eq!(pad(&out), GamepadState::default());
    assert!(!rig.joycons.connected(Side::Right));

    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    rig.buttons(Side::Right, A);
    rig.now += 400_000;
    assert_eq!(pad(&rig.buttons(Side::Left, 0)), GamepadState::default());
}

#[test]
fn the_c_button_turns_the_joycons_into_a_mouse() {
    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    assert!(rig.buttons(Side::Right, C).is_empty());
    assert!(rig.joycons.mouse_mode());
    // The first reading only sets the reference.
    assert!(rig
        .feed(Side::Right, 0, 2000, 2100, (100, -30_000))
        .is_empty());
    assert_eq!(
        rig.feed(Side::Right, R, 2000, 2100, (107, -30_004)),
        [
            InputEvent::MouseButton {
                btn: MouseButton::Left,
                down: true
            },
            InputEvent::MouseMoveRel { dx: 7, dy: -4 },
        ]
    );
    // Counters wrap around, jumps are ignored.
    rig.feed(Side::Right, R, 2000, 2100, (32_767, 0));
    assert_eq!(
        rig.feed(Side::Right, R, 2000, 2100, (-32_767, 0)),
        [InputEvent::MouseMoveRel { dx: 2, dy: 0 }]
    );
    // Switching back releases the button.
    assert_eq!(
        rig.buttons(Side::Right, C),
        [InputEvent::MouseButton {
            btn: MouseButton::Left,
            down: false
        },]
    );
    assert!(!rig.joycons.mouse_mode());
}

#[test]
fn mouse_mode_types_repeats_and_scrolls() {
    let mut rig = Rig::new(&[Side::Left, Side::Right]);
    rig.buttons(Side::Right, C);
    assert_eq!(
        rig.buttons(Side::Right, PLUS),
        [
            InputEvent::key(KEY_ALT, true),
            InputEvent::key(KEY_TAB, true)
        ]
    );
    assert_eq!(
        rig.buttons(Side::Right, 0),
        [
            InputEvent::key(KEY_TAB, false),
            InputEvent::key(KEY_ALT, false)
        ]
    );
    let downs = (0..100)
        .flat_map(|_| rig.buttons(Side::Left, DOWN))
        .collect::<Vec<_>>();
    // 1.5 s: the press, then a repeat every 60 ms after 0.45 s.
    assert!((15..=20).contains(&downs.len()), "{}", downs.len());
    assert_eq!(
        rig.buttons(Side::Left, 0),
        [InputEvent::key(KEY_DOWN, false)]
    );
    let scrolled: i32 = (0..10)
        .flat_map(|_| rig.feed(Side::Left, 0, 2000, 3300, (0, 0)))
        .map(|e| match e {
            InputEvent::Scroll { dx: 0, dy } => i32::from(dy),
            other => panic!("{other:?}"),
        })
        .sum();
    assert!((170..=180).contains(&scrolled), "{scrolled}");
}

#[test]
fn holding_capture_switches_the_mode_once() {
    let mut rig = Rig::new(&[Side::Left]);
    for _ in 0..200 {
        rig.buttons(Side::Left, CAPTURE);
    }
    assert!(rig.joycons.mouse_mode());
    rig.buttons(Side::Left, 0);
    rig.buttons(Side::Left, CAPTURE);
    rig.buttons(Side::Left, 0);
    assert!(rig.joycons.mouse_mode(), "a short press does nothing");
}

#[test]
fn short_reports_and_foreign_devices_are_ignored() {
    let mut joycons = JoyCons::new(0);
    let mut out = Vec::new();
    joycons.report(Side::Left, 0, &[0xFF; REPORT_LEN - 1], &mut out);
    assert!(out.is_empty() && !joycons.connected(Side::Left));
    assert!(is_joycon(&[1, 0, 3, 0x7E, 5, 0x20]) && !is_joycon(&[1, 0, 3]));
    assert_eq!(side_of("Joy-Con 2 (L)", &[]), Some(Side::Left));
    assert_eq!(side_of("Joy-Con 2 (R)", &[]), Some(Side::Right));
    assert_eq!(
        side_of("", &[1, 0, 3, 0x7E, 5, 0x67, 0x20]),
        Some(Side::Left)
    );
    assert_eq!(
        side_of("", &[1, 0, 3, 0x7E, 5, 0x66, 0x20]),
        Some(Side::Right)
    );
    assert_eq!(
        side_of("Pro Controller", &[1, 0, 3, 0x7E, 5, 0x69, 0x20]),
        None
    );
    for (_, command) in setup_commands() {
        assert_eq!(command.len(), 8 + usize::from(command[5]));
    }
}
