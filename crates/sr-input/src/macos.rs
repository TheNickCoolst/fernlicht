//! macOS input injection through CoreGraphics events.
//!
//! Needs the Accessibility permission; without it macOS silently drops events.

/// Value stored in every injected event's source user data, so that a client
/// running on the same machine can ignore them instead of sending them back.
pub const INJECTED_EVENT_TAG: i64 = 0x5352_494E;

#[cfg(target_os = "macos")]
pub use imp::*;

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use sr_core::{Error, InputEvent, InputInjector, Result};

    use super::INJECTED_EVENT_TAG;
    use crate::keymap::mac_from_hid;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Point {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct Rect {
        origin: Point,
        size: Point,
    }

    type Event = *mut c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> Rect;
        fn CGEventSourceCreate(state: i32) -> *mut c_void;
        fn CGEventCreateMouseEvent(src: *mut c_void, kind: u32, at: Point, button: u32) -> Event;
        fn CGEventCreateKeyboardEvent(src: *mut c_void, key: u16, down: bool) -> Event;
        fn CGEventCreateScrollWheelEvent2(
            src: *mut c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> Event;
        fn CGEventKeyboardSetUnicodeString(event: Event, len: usize, chars: *const u16);
        fn CGEventSetIntegerValueField(event: Event, field: u32, value: i64);
        fn CGEventGetFlags(event: Event) -> u64;
        fn CGEventSetFlags(event: Event, flags: u64);
        fn CGEventPost(tap: u32, event: Event);
        fn CGEventCreate(source: *const c_void) -> Event;
        fn CGEventGetLocation(event: Event) -> Point;
        fn CGPreflightPostEventAccess() -> bool;
        fn CGRequestPostEventAccess() -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn LMGetKbdType() -> u8;
        fn KBGetLayoutType(keyboard_type: i16) -> u32;
    }

    /// `kKeyboardISO`
    const KEYBOARD_ISO: u32 = u32::from_be_bytes(*b"ISO ");
    const HID_SYSTEM_STATE: i32 = 1;
    const HID_EVENT_TAP: u32 = 0;
    const FIELD_CLICK_STATE: u32 = 1;
    const FIELD_DELTA_X: u32 = 4;
    const FIELD_DELTA_Y: u32 = 5;
    const FIELD_SOURCE_USER_DATA: u32 = 42;
    const MOUSE_MOVED: u32 = 5;

    const FLAG_SHIFT: u64 = 0x2_0000;
    const FLAG_CONTROL: u64 = 0x4_0000;
    const FLAG_OPTION: u64 = 0x8_0000;
    const FLAG_COMMAND: u64 = 0x10_0000;
    const MODIFIER_FLAGS: u64 = FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;

    /// Scroll units per wheel detent are 120; one detent scrolls 10 pixels.
    const UNITS_PER_PIXEL: i32 = 12;
    const DOUBLE_CLICK: Duration = Duration::from_millis(500);
    const DOUBLE_CLICK_SLOP: f64 = 4.0;

    /// Where the cursor is right now.
    fn cursor() -> Point {
        // SAFETY: a null source is allowed; the event is released once.
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return Point::default();
            }
            let at = CGEventGetLocation(event);
            CFRelease(event);
            at
        }
    }

    /// Apple's ISO keyboards number the keys next to Shift and 1 the other way
    /// round (on a German one: `<` and `^`).
    fn for_keyboard(vk: u16, iso: bool) -> u16 {
        match vk {
            10 if iso => 50,
            50 if iso => 10,
            _ => vk,
        }
    }

    fn modifier_flags(held: &[u16]) -> u64 {
        held.iter().fold(0, |flags, vk| {
            flags
                | match vk {
                    0x38 | 0x3C => FLAG_SHIFT,
                    0x3B | 0x3E => FLAG_CONTROL,
                    0x3A | 0x3D => FLAG_OPTION,
                    0x37 | 0x36 => FLAG_COMMAND,
                    _ => 0,
                }
        })
    }

    /// Normalized `0..=65535` position to a point on the display.
    fn to_point(bounds: Rect, x: u16, y: u16) -> Point {
        let scale = |v: u16, len: f64| f64::from(v) / f64::from(u16::MAX) * (len - 1.0);
        Point {
            x: bounds.origin.x + scale(x, bounds.size.x),
            y: bounds.origin.y + scale(y, bounds.size.y),
        }
    }

    /// `(down, dragged, up)` event types for a CoreGraphics button number.
    fn button_events(button: u32) -> (u32, u32, u32) {
        match button {
            0 => (1, 6, 2),
            1 => (3, 7, 4),
            _ => (25, 27, 26),
        }
    }

    #[derive(Clone, Copy)]
    struct Click {
        button: u32,
        at: Instant,
        pos: Point,
        count: i64,
    }

    /// Click count macOS should see for a press (2 = double click).
    fn click_count(last: Option<Click>, button: u32, at: Instant, pos: Point) -> i64 {
        match last {
            Some(c)
                if c.button == button
                    && at.duration_since(c.at) <= DOUBLE_CLICK
                    && (c.pos.x - pos.x).abs() <= DOUBLE_CLICK_SLOP
                    && (c.pos.y - pos.y).abs() <= DOUBLE_CLICK_SLOP =>
            {
                c.count + 1
            }
            _ => 1,
        }
    }

    /// Injects input on one display. Releases everything still held on drop.
    pub struct MacInjector {
        source: *mut c_void,
        display: u32,
        pos: Point,
        /// Bit per CoreGraphics button number.
        buttons: u8,
        /// Virtual key codes currently down.
        keys: Vec<u16>,
        click: Option<Click>,
        scroll: (i32, i32),
    }

    // SAFETY: the event source is owned by this value and only used through
    // `&mut self`, so it is never touched from two threads at once.
    unsafe impl Send for MacInjector {}

    impl MacInjector {
        /// `display` is a `CGDirectDisplayID`; 0 means the main display.
        pub fn new(display: u32) -> Self {
            // SAFETY: plain CoreGraphics calls without pointer arguments.
            let (source, display) = unsafe {
                let display = if display == 0 {
                    CGMainDisplayID()
                } else {
                    display
                };
                (CGEventSourceCreate(HID_SYSTEM_STATE), display)
            };
            MacInjector {
                source,
                display,
                pos: cursor(),
                buttons: 0,
                keys: Vec::with_capacity(8),
                click: None,
                scroll: (0, 0),
            }
        }

        fn bounds(&self) -> Rect {
            // SAFETY: CGDisplayBounds accepts any id.
            unsafe { CGDisplayBounds(self.display) }
        }

        fn post(&self, event: Event) -> Result<()> {
            if event.is_null() {
                return Err(Error::platform("could not create input event"));
            }
            // SAFETY: `event` is a freshly created, non-null event we own.
            unsafe {
                CGEventSetIntegerValueField(event, FIELD_SOURCE_USER_DATA, INJECTED_EVENT_TAG);
                let flags = CGEventGetFlags(event) & !MODIFIER_FLAGS;
                CGEventSetFlags(event, flags | modifier_flags(&self.keys));
                CGEventPost(HID_EVENT_TAP, event);
                CFRelease(event);
            }
            Ok(())
        }

        fn mouse(&self, kind: u32, button: u32, clicks: i64, delta: (i16, i16)) -> Result<()> {
            // SAFETY: source is valid or null (both accepted); fields are only
            // set on a non-null event.
            let event = unsafe {
                let e = CGEventCreateMouseEvent(self.source, kind, self.pos, button);
                if !e.is_null() {
                    CGEventSetIntegerValueField(e, FIELD_CLICK_STATE, clicks);
                    CGEventSetIntegerValueField(e, FIELD_DELTA_X, i64::from(delta.0));
                    CGEventSetIntegerValueField(e, FIELD_DELTA_Y, i64::from(delta.1));
                }
                e
            };
            self.post(event)
        }

        fn moved(&self, delta: (i16, i16)) -> Result<()> {
            // A move with a button held has to be a drag event.
            match (0..5).find(|b| self.buttons & (1 << b) != 0) {
                Some(b) => self.mouse(button_events(b).1, b, 1, delta),
                None => self.mouse(MOUSE_MOVED, 0, 0, delta),
            }
        }

        fn button(&mut self, button: u32, down: bool) -> Result<()> {
            let (down_kind, _, up_kind) = button_events(button);
            if down {
                let now = Instant::now();
                let count = click_count(self.click, button, now, self.pos);
                self.click = Some(Click {
                    button,
                    at: now,
                    pos: self.pos,
                    count,
                });
                self.buttons |= 1 << button;
            } else {
                self.buttons &= !(1 << button);
            }
            let clicks = self.click.map_or(1, |c| c.count);
            self.mouse(
                if down { down_kind } else { up_kind },
                button,
                clicks,
                (0, 0),
            )
        }

        fn key(&mut self, vk: u16, down: bool) -> Result<()> {
            self.keys.retain(|&k| k != vk);
            if down {
                self.keys.push(vk);
            }
            // SAFETY: source is valid or null (both accepted).
            let event = unsafe { CGEventCreateKeyboardEvent(self.source, vk, down) };
            self.post(event)
        }

        fn scroll(&mut self, dx: i16, dy: i16) -> Result<()> {
            self.scroll.0 += i32::from(dx);
            self.scroll.1 += i32::from(dy);
            let (px, py) = (
                self.scroll.0 / UNITS_PER_PIXEL,
                self.scroll.1 / UNITS_PER_PIXEL,
            );
            if px == 0 && py == 0 {
                return Ok(());
            }
            self.scroll.0 -= px * UNITS_PER_PIXEL;
            self.scroll.1 -= py * UNITS_PER_PIXEL;
            // CoreGraphics counts leftwards as positive, the protocol rightwards.
            // SAFETY: source is valid or null (both accepted); unit 0 = pixels.
            let event = unsafe { CGEventCreateScrollWheelEvent2(self.source, 0, 2, py, -px, 0) };
            self.post(event)
        }

        fn text(&mut self, text: &str) -> Result<()> {
            for ch in text.chars() {
                let mut units = [0u16; 2];
                let units = ch.encode_utf16(&mut units);
                for down in [true, false] {
                    // SAFETY: `units` outlives the call, which copies it.
                    let event = unsafe {
                        let e = CGEventCreateKeyboardEvent(self.source, 0, down);
                        if !e.is_null() {
                            CGEventKeyboardSetUnicodeString(e, units.len(), units.as_ptr());
                        }
                        e
                    };
                    self.post(event)?;
                }
            }
            Ok(())
        }

        /// Release every key and button that is still down.
        pub fn release_all(&mut self) {
            while let Some(&vk) = self.keys.last() {
                let _ = self.key(vk, false);
            }
            for b in 0..5 {
                if self.buttons & (1 << b) != 0 {
                    let _ = self.button(b, false);
                }
            }
        }
    }

    impl InputInjector for MacInjector {
        fn inject(&mut self, event: &InputEvent) -> Result<()> {
            match event {
                InputEvent::MouseMoveAbs { x, y } => {
                    self.pos = to_point(self.bounds(), *x, *y);
                    self.moved((0, 0))
                }
                InputEvent::MouseMoveRel { dx, dy } => {
                    let b = self.bounds();
                    self.pos = Point {
                        x: (self.pos.x + f64::from(*dx))
                            .clamp(b.origin.x, b.origin.x + b.size.x - 1.0),
                        y: (self.pos.y + f64::from(*dy))
                            .clamp(b.origin.y, b.origin.y + b.size.y - 1.0),
                    };
                    self.moved((*dx, *dy))
                }
                InputEvent::MouseButton { btn, down } => match btn.to_u8() {
                    b @ 0..=4 => self.button(u32::from(b), *down),
                    _ => Err(Error::unsupported("mouse button")),
                },
                InputEvent::Scroll { dx, dy } => self.scroll(*dx, *dy),
                InputEvent::Key { hid_usage, down } => {
                    let vk = mac_from_hid(*hid_usage).ok_or_else(|| {
                        Error::invalid_argument(crate::at::unmapped_hid(*hid_usage))
                    })?;
                    // SAFETY: plain calls without pointer arguments.
                    let iso = unsafe { KBGetLayoutType(i16::from(LMGetKbdType())) } == KEYBOARD_ISO;
                    self.key(for_keyboard(vk, iso), *down)
                }
                InputEvent::Text(text) => self.text(text),
                InputEvent::Gamepad { .. } => Err(Error::unsupported(
                    "gamepads: macOS has no virtual controllers",
                )),
                InputEvent::Touch { .. } => Err(Error::unsupported("touch input")),
            }
        }
    }

    impl Drop for MacInjector {
        fn drop(&mut self) {
            self.release_all();
            if !self.source.is_null() {
                // SAFETY: created by CGEventSourceCreate and released once.
                unsafe { CFRelease(self.source) };
            }
        }
    }

    /// Whether macOS lets this process post input events.
    pub fn permission_granted() -> bool {
        // SAFETY: no arguments.
        unsafe { CGPreflightPostEventAccess() }
    }

    pub fn permission_status() -> bool {
        permission_granted()
    }

    /// Ask macOS for the permission (shows the system prompt once).
    pub fn request_permission() -> Result<()> {
        // SAFETY: no arguments.
        if unsafe { CGRequestPostEventAccess() } {
            Ok(())
        } else {
            Err(Error::permission_denied(
                "allow this app under System Settings > Privacy & Security > Accessibility",
            ))
        }
    }

    pub fn default_injector() -> impl InputInjector {
        MacInjector::new(0)
    }

    // These tests never post events: that would move the real mouse.
    #[cfg(test)]
    mod tests {
        use super::*;

        const BOUNDS: Rect = Rect {
            origin: Point { x: 100.0, y: 0.0 },
            size: Point {
                x: 1800.0,
                y: 1169.0,
            },
        };

        #[test]
        fn normalized_positions_cover_the_display() {
            assert_eq!(to_point(BOUNDS, 0, 0), Point { x: 100.0, y: 0.0 });
            assert_eq!(
                to_point(BOUNDS, u16::MAX, u16::MAX),
                Point {
                    x: 1899.0,
                    y: 1168.0
                }
            );
        }

        #[test]
        fn quick_clicks_in_place_count_up() {
            let now = Instant::now();
            let pos = Point { x: 5.0, y: 5.0 };
            assert_eq!(click_count(None, 0, now, pos), 1);
            let last = Some(Click {
                button: 0,
                at: now,
                pos,
                count: 1,
            });
            assert_eq!(click_count(last, 0, now, pos), 2);
            assert_eq!(click_count(last, 1, now, pos), 1);
            assert_eq!(click_count(last, 0, now + Duration::from_secs(1), pos), 1);
            assert_eq!(click_count(last, 0, now, Point { x: 50.0, y: 5.0 }), 1);
        }

        /// Moves the real cursor and puts it back: `cargo test -- --ignored`.
        #[test]
        #[ignore = "moves the mouse; needs the Accessibility permission"]
        fn injected_move_reaches_the_cursor() {
            assert!(permission_granted(), "permission missing");
            let before = cursor();
            let mut injector = MacInjector::new(0);
            let target = to_point(injector.bounds(), 16384, 49152);
            injector
                .inject(&InputEvent::mouse_abs(16384, 49152))
                .expect("inject");
            std::thread::sleep(Duration::from_millis(100));
            let after = cursor();
            injector.pos = before;
            injector.moved((0, 0)).expect("restore");
            assert!(
                (after.x - target.x).abs() < 1.5 && (after.y - target.y).abs() < 1.5,
                "cursor at {after:?}, wanted {target:?}"
            );
        }

        #[test]
        fn iso_keyboards_swap_exactly_two_keys() {
            for vk in 0..128 {
                assert_eq!(for_keyboard(vk, false), vk);
                assert_eq!(for_keyboard(for_keyboard(vk, true), true), vk);
            }
            assert_eq!((for_keyboard(10, true), for_keyboard(50, true)), (50, 10));
            assert_eq!(for_keyboard(0, true), 0);
        }

        #[test]
        fn held_modifiers_become_flags() {
            assert_eq!(modifier_flags(&[]), 0);
            assert_eq!(
                modifier_flags(&[0x37, 0x3C, 0x00]),
                FLAG_COMMAND | FLAG_SHIFT
            );
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use stub::*;

#[cfg(not(target_os = "macos"))]
mod stub {
    use sr_core::{InputEvent, InputInjector, Result};

    pub fn permission_granted() -> bool {
        false
    }

    pub fn permission_status() -> bool {
        false
    }

    pub fn request_permission() -> Result<()> {
        Ok(())
    }

    pub fn default_injector() -> impl InputInjector {
        NoInjector
    }

    struct NoInjector;

    impl InputInjector for NoInjector {
        fn inject(&mut self, _event: &InputEvent) -> Result<()> {
            Ok(())
        }
    }
}
