//! Input packet encoding/decoding.

use sr_core::InputEvent;

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

// Tag bytes for InputEvent variants.
const TAG_MOUSE_MOVE_ABS: u8 = 1;
const TAG_MOUSE_MOVE_REL: u8 = 2;
const TAG_MOUSE_BUTTON: u8 = 3;
const TAG_SCROLL: u8 = 4;
const TAG_KEY: u8 = 5;
const TAG_TEXT: u8 = 6;
const TAG_GAMEPAD: u8 = 7;
const TAG_TOUCH: u8 = 8;

/// Encoded size of a single input event.
pub fn input_event_size(e: &InputEvent) -> usize {
    match e {
        InputEvent::MouseMoveAbs { .. } => 1 + 4,
        InputEvent::MouseMoveRel { .. } => 1 + 4,
        InputEvent::MouseButton { .. } => 1 + 2,
        InputEvent::Scroll { .. } => 1 + 4,
        InputEvent::Key { .. } => 1 + 3,
        InputEvent::Text(s) => 1 + 2 + s.len(),
        InputEvent::Gamepad { .. } => 1 + 1 + 4 + 12,
        InputEvent::Touch { .. } => 1 + 1 + 2 + 2 + 1,
    }
}

/// Encode one input event into `w`.
pub fn write_input_event(e: &InputEvent, w: &mut Writer<'_>) -> Result<()> {
    match e {
        InputEvent::MouseMoveAbs { x, y } => {
            w.u8(TAG_MOUSE_MOVE_ABS)?;
            w.u16(*x)?;
            w.u16(*y)?;
        }
        InputEvent::MouseMoveRel { dx, dy } => {
            w.u8(TAG_MOUSE_MOVE_REL)?;
            w.i16(*dx)?;
            w.i16(*dy)?;
        }
        InputEvent::MouseButton { btn, down } => {
            w.u8(TAG_MOUSE_BUTTON)?;
            w.u8(btn.to_u8())?;
            w.u8(if *down { 1 } else { 0 })?;
        }
        InputEvent::Scroll { dx, dy } => {
            w.u8(TAG_SCROLL)?;
            w.i16(*dx)?;
            w.i16(*dy)?;
        }
        InputEvent::Key { hid_usage, down } => {
            w.u8(TAG_KEY)?;
            w.u16(*hid_usage)?;
            w.u8(if *down { 1 } else { 0 })?;
        }
        InputEvent::Text(s) => {
            if s.len() > u16::MAX as usize {
                return Err(Error::TooLarge(s.len()));
            }
            w.u8(TAG_TEXT)?;
            w.u16(s.len() as u16)?;
            w.str_raw(s)?;
        }
        InputEvent::Gamepad { id, state } => {
            w.u8(TAG_GAMEPAD)?;
            w.u8(*id)?;
            w.u32(state.buttons)?;
            for a in &state.axes {
                w.i16(*a)?;
            }
        }
        InputEvent::Touch { id, x, y, phase } => {
            w.u8(TAG_TOUCH)?;
            w.u8(*id)?;
            w.u16(*x)?;
            w.u16(*y)?;
            w.u8(match phase {
                sr_core::TouchPhase::Start => 0,
                sr_core::TouchPhase::Move => 1,
                sr_core::TouchPhase::End => 2,
                sr_core::TouchPhase::Cancel => 3,
            })?;
        }
    }
    Ok(())
}

/// Encode one input event into `buf`. Returns bytes written.
pub fn encode_input_event(e: &InputEvent, buf: &mut [u8]) -> Result<usize> {
    let mut w = Writer::new(buf);
    write_input_event(e, &mut w)?;
    Ok(w.finish())
}

/// Decode one input event from `r`.
pub fn decode_input_event(r: &mut Reader<'_>) -> Result<InputEvent> {
    let tag = r.u8()?;
    match tag {
        TAG_MOUSE_MOVE_ABS => {
            let x = r.u16()?;
            let y = r.u16()?;
            Ok(InputEvent::MouseMoveAbs { x, y })
        }
        TAG_MOUSE_MOVE_REL => {
            let dx = r.i16()?;
            let dy = r.i16()?;
            Ok(InputEvent::MouseMoveRel { dx, dy })
        }
        TAG_MOUSE_BUTTON => {
            let btn = r.u8()?;
            let down = r.u8()?;
            Ok(InputEvent::MouseButton {
                btn: sr_core::MouseButton::from_u8(btn),
                down: down != 0,
            })
        }
        TAG_SCROLL => {
            let dx = r.i16()?;
            let dy = r.i16()?;
            Ok(InputEvent::Scroll { dx, dy })
        }
        TAG_KEY => {
            let hid_usage = r.u16()?;
            let down = r.u8()?;
            Ok(InputEvent::Key {
                hid_usage,
                down: down != 0,
            })
        }
        TAG_TEXT => {
            let len = r.u16()? as usize;
            let bytes = r.bytes(len)?;
            let s = std::str::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)?;
            Ok(InputEvent::Text(s.to_string()))
        }
        TAG_GAMEPAD => {
            let id = r.u8()?;
            let buttons = r.u32()?;
            let mut axes = [0i16; 6];
            for a in &mut axes {
                *a = r.i16()?;
            }
            Ok(InputEvent::Gamepad {
                id,
                state: sr_core::GamepadState { buttons, axes },
            })
        }
        TAG_TOUCH => {
            let id = r.u8()?;
            let x = r.u16()?;
            let y = r.u16()?;
            let phase = match r.u8()? {
                0 => sr_core::TouchPhase::Start,
                1 => sr_core::TouchPhase::Move,
                2 => sr_core::TouchPhase::End,
                _ => sr_core::TouchPhase::Cancel,
            };
            Ok(InputEvent::Touch { id, x, y, phase })
        }
        _ => Err(Error::InvalidValue("unknown input event tag")),
    }
}

/// A batch of input events with a sequence number.
#[derive(Debug, Clone, PartialEq, Eq)]
/// InputBatch
pub struct InputBatch {
    /// Batch sequence number (for dedupe).
    pub seq: u32,
    /// Events in this batch.
    pub events: Vec<InputEvent>,
}

impl InputBatch {
    /// Encoded size of this batch.
    pub fn encoded_len(&self) -> usize {
        4 + 1 + self.events.iter().map(input_event_size).sum::<usize>()
    }

    /// Encode this batch into `buf`. Returns bytes written.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if self.events.len() > crate::MAX_INPUT_EVENTS {
            return Err(Error::TooLarge(self.events.len()));
        }
        let mut w = Writer::new(buf);
        w.u32(self.seq)?;
        w.u8(self.events.len() as u8)?;
        for e in &self.events {
            write_input_event(e, &mut w)?;
        }
        Ok(w.finish())
    }

    /// Decode a batch from `r` (reads seq, count, events).
    pub fn decode_from(r: &mut Reader<'_>) -> Result<Self> {
        let mut events = Vec::new();
        let seq = Self::decode_into(r, &mut events)?;
        Ok(InputBatch { seq, events })
    }

    /// Decode a batch into caller-provided `events` (cleared first). Returns seq.
    /// No allocation if `events` already has capacity.
    pub fn decode_into(r: &mut Reader<'_>, events: &mut Vec<InputEvent>) -> Result<u32> {
        events.clear();
        let seq = r.u32()?;
        let count = r.u8()? as usize;
        if count > crate::MAX_INPUT_EVENTS {
            return Err(Error::TooLarge(count));
        }
        if events.capacity() < count {
            events.reserve(count - events.capacity());
        }
        for _ in 0..count {
            events.push(decode_input_event(r)?);
        }
        Ok(seq)
    }

    /// Decode a batch from a complete slice.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let b = Self::decode_from(&mut r)?;
        r.finish()?;
        Ok(b)
    }
}

/// Input packet: one or more batches (first is new, rest redundant).
#[derive(Debug, Clone, PartialEq, Eq)]
/// InputPacket
pub struct InputPacket {
    /// Batches (new + redundant repeats).
    pub batches: Vec<InputBatch>,
}

impl InputPacket {
    /// Encoded size of this packet.
    pub fn encoded_len(&self) -> usize {
        1 + self.batches.iter().map(|b| b.encoded_len()).sum::<usize>()
    }

    /// Encode into `buf`. Returns bytes written.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if self.batches.len() > u8::MAX as usize {
            return Err(Error::TooLarge(self.batches.len()));
        }
        let mut w = Writer::new(buf);
        w.u8(self.batches.len() as u8)?;
        for b in &self.batches {
            if b.events.len() > u8::MAX as usize {
                return Err(Error::TooLarge(b.events.len()));
            }
            w.u32(b.seq)?;
            w.u8(b.events.len() as u8)?;
            for e in &b.events {
                write_input_event(e, &mut w)?;
            }
        }
        Ok(w.finish())
    }

    /// Decode from payload bytes.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let count = r.u8()? as usize;
        if count > crate::MAX_INPUT_REDUNDANCY + 1 {
            return Err(Error::TooLarge(count));
        }
        let mut batches = Vec::with_capacity(count);
        for _ in 0..count {
            batches.push(InputBatch::decode_from(&mut r)?);
        }
        r.finish()?;
        Ok(InputPacket { batches })
    }
}
