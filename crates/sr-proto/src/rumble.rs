//! Gamepad rumble packet (host -> client).

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Rumble intensities (0..=65535) for one gamepad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// Rumble
pub struct Rumble {
    /// Weak motor, left.
    pub weak_left: u16,
    /// Weak motor, right.
    pub weak_right: u16,
    /// Strong motor, left.
    pub strong_left: u16,
    /// Strong motor, right.
    pub strong_right: u16,
}

impl Rumble {
    /// True when all motors are off.
    pub fn is_off(&self) -> bool {
        self.weak_left == 0
            && self.weak_right == 0
            && self.strong_left == 0
            && self.strong_right == 0
    }
}

/// Rumble packet sent to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// RumblePacket
pub struct RumblePacket {
    /// Gamepad index.
    pub gamepad_id: u8,
    /// Rumble intensities.
    pub rumble: Rumble,
    /// Duration in milliseconds (0 = until cancelled).
    pub duration_ms: u16,
}

impl RumblePacket {
    /// SIZE
    pub const SIZE: usize = 1 + 8 + 2;

    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u8(self.gamepad_id)?;
        w.u16(self.rumble.weak_left)?;
        w.u16(self.rumble.weak_right)?;
        w.u16(self.rumble.strong_left)?;
        w.u16(self.rumble.strong_right)?;
        w.u16(self.duration_ms)?;
        Ok(w.finish())
    }

    /// decode
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let gamepad_id = r.u8()?;
        let weak_left = r.u16()?;
        let weak_right = r.u16()?;
        let strong_left = r.u16()?;
        let strong_right = r.u16()?;
        let duration_ms = r.u16()?;
        r.finish()?;
        Ok(RumblePacket {
            gamepad_id,
            rumble: Rumble {
                weak_left,
                weak_right,
                strong_left,
                strong_right,
            },
            duration_ms,
        })
    }
}
