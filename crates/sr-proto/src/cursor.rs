//! Cursor position and cursor shape packets.

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

/// Cursor position update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// CursorPosition
pub struct CursorPosition {
    /// Normalized X (0..=65535).
    pub x: u16,
    /// Normalized Y (0..=65535).
    pub y: u16,
    /// True when visible.
    pub visible: bool,
}

impl CursorPosition {
    /// SIZE
    pub const SIZE: usize = 5;

    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::SIZE {
            return Err(Error::BufferTooSmall {
                need: Self::SIZE,
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u16(self.x)?;
        w.u16(self.y)?;
        w.u8(if self.visible { 1 } else { 0 })?;
        Ok(w.finish())
    }

    /// decode
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let x = r.u16()?;
        let y = r.u16()?;
        let v = r.u8()?;
        r.finish()?;
        Ok(CursorPosition {
            x,
            y,
            visible: v != 0,
        })
    }
}

/// Cursor shape encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
/// CursorEncoding
pub enum CursorEncoding {
    /// Raw RGBA8888.
    Raw = 0,
    /// PackBits RLE.
    Rle = 1,
}

impl CursorEncoding {
    /// from_u8
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(CursorEncoding::Raw),
            1 => Ok(CursorEncoding::Rle),
            _ => Err(Error::InvalidValue("unknown cursor encoding")),
        }
    }
}

/// Cursor shape packet (borrowed payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// CursorShapePacket
pub struct CursorShapePacket<'a> {
    /// width
    pub width: u16,
    /// height
    pub height: u16,
    /// hotspot_x
    pub hotspot_x: u16,
    /// hotspot_y
    pub hotspot_y: u16,
    /// encoding
    pub encoding: CursorEncoding,
    /// data
    pub data: &'a [u8],
}

impl<'a> CursorShapePacket<'a> {
    /// encoded_len
    pub fn encoded_len(data_len: usize) -> usize {
        2 + 2 + 2 + 2 + 1 + 4 + data_len
    }

    /// encode
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Self::encoded_len(self.data.len()) {
            return Err(Error::BufferTooSmall {
                need: Self::encoded_len(self.data.len()),
                have: buf.len(),
            });
        }
        let mut w = Writer::new(buf);
        w.u16(self.width)?;
        w.u16(self.height)?;
        w.u16(self.hotspot_x)?;
        w.u16(self.hotspot_y)?;
        w.u8(self.encoding as u8)?;
        w.u32(self.data.len() as u32)?;
        w.slice(self.data)?;
        Ok(w.finish())
    }

    /// decode
    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let width = r.u16()?;
        let height = r.u16()?;
        let hotspot_x = r.u16()?;
        let hotspot_y = r.u16()?;
        let enc = r.u8()?;
        let encoding = CursorEncoding::from_u8(enc)?;
        let len = r.u32()? as usize;
        if len > r.remaining() {
            return Err(Error::TooLarge(len));
        }
        let data = r.bytes(len)?;
        r.finish()?;
        Ok(CursorShapePacket {
            width,
            height,
            hotspot_x,
            hotspot_y,
            encoding,
            data,
        })
    }
}

/// PackBits RLE encode: returns number of bytes written into `out`.
pub fn rle_encode(input: &[u8], out: &mut [u8]) -> Result<usize> {
    let mut w = Writer::new(out);
    let n = input.len();
    let mut i = 0usize;
    while i < n {
        // find run length
        let mut run = 1usize;
        while i + run < n && input[i + run] == input[i] && run < 128 {
            run += 1;
        }
        if run >= 3 {
            // repeat control: 257 - run
            w.u8((257 - run) as u8)?;
            w.u8(input[i])?;
            i += run;
        } else {
            // literal run up to 128
            let mut lit = 1usize;
            while i + lit < n && lit < 128 {
                // stop if a 3-run starts
                if i + lit + 2 < n
                    && input[i + lit] == input[i + lit + 1]
                    && input[i + lit] == input[i + lit + 2]
                {
                    break;
                }
                lit += 1;
            }
            if lit > 128 {
                lit = 128;
            }
            w.u8((lit - 1) as u8)?;
            w.slice(&input[i..i + lit])?;
            i += lit;
        }
    }
    Ok(w.finish())
}

/// PackBits RLE decode. Returns number of bytes written into `out`.
pub fn rle_decode(input: &[u8], out: &mut [u8]) -> Result<usize> {
    let mut r = Reader::new(input);
    let mut pos = 0usize;
    while r.remaining() > 0 {
        let ctrl = r.u8()? as i8;
        if ctrl >= 0 {
            let count = ctrl as usize + 1;
            if pos + count > out.len() {
                return Err(Error::BufferTooSmall {
                    need: pos + count,
                    have: out.len(),
                });
            }
            let src = r.bytes(count)?;
            out[pos..pos + count].copy_from_slice(src);
            pos += count;
        } else if ctrl != -128 {
            let count = ctrl.wrapping_neg() as usize + 1;
            // ctrl -1 => 2, ..., -127 => 128
            let val = r.u8()?;
            if pos + count > out.len() {
                return Err(Error::BufferTooSmall {
                    need: pos + count,
                    have: out.len(),
                });
            }
            for k in 0..count {
                out[pos + k] = val;
            }
            pos += count;
        }
        // ctrl == -128 is no-op
    }
    r.finish()?;
    Ok(pos)
}

/// Shorten the pixels of a pointer, four bytes each. Most of them are like their
/// neighbour. A byte below 128 says that one more than that many different pixels
/// follow, any other one that the next pixel is there that many times, less 126.
pub fn pack_pixels(rgba: &[u8]) -> Vec<u8> {
    let (mut rest, mut out) = (rgba.as_chunks::<4>().0, Vec::new());
    while let Some(first) = rest.first() {
        let same = rest.iter().take(129).take_while(|p| *p == first).count();
        let taken = if same > 1 {
            out.push((same + 126) as u8);
            out.extend_from_slice(first);
            same
        } else {
            let most = rest.len().min(128);
            let until_pair = (1..most).find(|&i| rest.get(i + 1) == Some(&rest[i]));
            let different = until_pair.unwrap_or(most);
            out.push((different - 1) as u8);
            out.extend_from_slice(rest[..different].as_flattened());
            different
        };
        rest = &rest[taken..];
    }
    out
}

/// Undo [`pack_pixels`] for a picture of so many `pixels`.
pub fn unpack_pixels(data: &[u8], pixels: usize) -> Result<Vec<u8>> {
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while out.len() < pixels * 4 {
        let n = usize::from(r.u8()?);
        if n < 128 {
            out.extend_from_slice(r.bytes((n + 1) * 4)?);
        } else {
            let pixel = r.bytes(4)?;
            (0..n - 126).for_each(|_| out.extend_from_slice(pixel));
        }
    }
    if out.len() > pixels * 4 {
        return Err(Error::TooLarge(out.len()));
    }
    r.finish()?;
    Ok(out)
}
