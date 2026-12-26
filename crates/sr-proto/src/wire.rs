//! Low-level little-endian read/write helpers over caller-owned buffers.

use crate::error::{Error, Result};

/// Reader over a borrowed byte slice.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Create a reader over `buf`.
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    /// Bytes not yet consumed.
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    /// Current position.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Total length of the underlying buffer.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// True when fully consumed.
    pub fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn need(&self, n: usize) -> Result<()> {
        // Use remaining() to avoid pos+n overflow on untrusted n.
        if n > self.remaining() {
            Err(Error::UnexpectedEof {
                need: n,
                have: self.remaining(),
            })
        } else {
            Ok(())
        }
    }

    /// Consume a single byte.
    pub fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    /// Consume an i8.
    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    /// Consume a u16 (little-endian).
    pub fn u16(&mut self) -> Result<u16> {
        self.need(2)?;
        let v = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    /// Consume an i16 (little-endian).
    pub fn i16(&mut self) -> Result<i16> {
        Ok(self.u16()? as i16)
    }

    /// Consume a u32 (little-endian).
    pub fn u32(&mut self) -> Result<u32> {
        self.need(4)?;
        let v = u32::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    /// Consume an i32 (little-endian).
    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    /// Consume a u64 (little-endian).
    pub fn u64(&mut self) -> Result<u64> {
        self.need(8)?;
        let mut b = [0u8; 8];
        b.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_le_bytes(b))
    }

    /// Consume an i64 (little-endian).
    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    /// Consume `n` raw bytes (borrowed from input).
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    /// Consume a UTF-8 string of exactly `n` bytes.
    pub fn str(&mut self, n: usize) -> Result<&'a str> {
        let b = self.bytes(n)?;
        std::str::from_utf8(b).map_err(|_| Error::InvalidUtf8)
    }

    /// Consume an unsigned LEB128 varint (up to 32 bits).
    pub fn varint_u32(&mut self) -> Result<u32> {
        let mut shift = 0u32;
        let mut result = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if i == 4 && (b & 0b1111_0000) != 0 {
                return Err(Error::TooLarge(0));
            }
            result |= ((b & 0x7F) as u32) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(Error::TooLarge(0))
    }

    /// Ensure nothing remains.
    pub fn finish(&self) -> Result<()> {
        if self.pos != self.buf.len() {
            Err(Error::TrailingBytes(self.remaining()))
        } else {
            Ok(())
        }
    }
}

/// Writer over a caller-owned mutable buffer.
pub struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Writer<'a> {
    /// Create a writer over `buf`.
    pub fn new(buf: &'a mut [u8]) -> Self {
        Writer { buf, pos: 0 }
    }

    /// Bytes written so far.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining capacity.
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn need(&self, n: usize) -> Result<()> {
        // Use saturating math to avoid pos+n overflow on untrusted n.
        if n > self.remaining() {
            Err(Error::BufferTooSmall {
                need: self.pos.saturating_add(n),
                have: self.buf.len(),
            })
        } else {
            Ok(())
        }
    }

    /// Write a single byte.
    pub fn u8(&mut self, v: u8) -> Result<()> {
        self.need(1)?;
        self.buf[self.pos] = v;
        self.pos += 1;
        Ok(())
    }

    /// Write an i8.
    pub fn i8(&mut self, v: i8) -> Result<()> {
        self.u8(v as u8)
    }

    /// Write a u16 (little-endian).
    pub fn u16(&mut self, v: u16) -> Result<()> {
        self.need(2)?;
        let b = v.to_le_bytes();
        self.buf[self.pos..self.pos + 2].copy_from_slice(&b);
        self.pos += 2;
        Ok(())
    }

    /// Write an i16 (little-endian).
    pub fn i16(&mut self, v: i16) -> Result<()> {
        self.u16(v as u16)
    }

    /// Write a u32 (little-endian).
    pub fn u32(&mut self, v: u32) -> Result<()> {
        self.need(4)?;
        let b = v.to_le_bytes();
        self.buf[self.pos..self.pos + 4].copy_from_slice(&b);
        self.pos += 4;
        Ok(())
    }

    /// Write an i32 (little-endian).
    pub fn i32(&mut self, v: i32) -> Result<()> {
        self.u32(v as u32)
    }

    /// Write a u64 (little-endian).
    pub fn u64(&mut self, v: u64) -> Result<()> {
        self.need(8)?;
        let b = v.to_le_bytes();
        self.buf[self.pos..self.pos + 8].copy_from_slice(&b);
        self.pos += 8;
        Ok(())
    }

    /// Write an i64 (little-endian).
    pub fn i64(&mut self, v: i64) -> Result<()> {
        self.u64(v as u64)
    }

    /// Write a raw byte slice.
    pub fn slice(&mut self, v: &[u8]) -> Result<()> {
        self.need(v.len())?;
        self.buf[self.pos..self.pos + v.len()].copy_from_slice(v);
        self.pos += v.len();
        Ok(())
    }

    /// Write a UTF-8 string (length not prefixed).
    pub fn str_raw(&mut self, v: &str) -> Result<()> {
        self.slice(v.as_bytes())
    }

    /// Write an unsigned LEB128 varint.
    pub fn varint_u32(&mut self, mut v: u32) -> Result<()> {
        loop {
            let mut byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            self.u8(byte)?;
            if v == 0 {
                break;
            }
        }
        Ok(())
    }

    /// Finalize and return bytes written.
    pub fn finish(self) -> usize {
        self.pos
    }
}

/// Varint encoded length in bytes for `v`.
pub fn varint_len(v: u32) -> usize {
    let mut n = 1usize;
    let mut x = v >> 7;
    while x != 0 {
        n += 1;
        x >>= 7;
    }
    n
}
