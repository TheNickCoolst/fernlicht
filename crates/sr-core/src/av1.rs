//! The little of an AV1 stream that a player has to read itself: where its
//! units (OBUs) are and what the sequence header says.

use crate::Resolution;

const SEQUENCE_HEADER: u8 = 1;

/// The sequence header of a stream: what a decoder has to know before the
/// first frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceHeader {
    /// Largest picture in the stream.
    pub size: Resolution,
    /// Bits per color component.
    pub bit_depth: u8,
    /// Primaries, transfer function and matrix by their numbers in ITU-T H.273.
    /// 2 means that the stream does not say.
    pub color: [u8; 3],
    /// Whether black is 0 and not 16.
    pub full_range: bool,
    /// Start of the `av1C` record, up to where the units begin.
    record: [u8; 4],
    /// The whole unit.
    unit: Vec<u8>,
}

impl SequenceHeader {
    /// Find and read the sequence header among the units of a keyframe.
    pub fn find(frame: &[u8]) -> Option<SequenceHeader> {
        let mut rest = frame;
        loop {
            let (kind, payload, len) = unit(rest)?;
            let (unit, tail) = rest.split_at(len);
            if kind == SEQUENCE_HEADER {
                return Self::parse(unit, payload);
            }
            rest = tail;
        }
    }

    /// The `av1C` record (AV1CodecConfigurationRecord) as MP4 files, Apple's
    /// and Android's decoders have it.
    pub fn config_record(&self) -> Vec<u8> {
        [&self.record[..], &self.unit].concat()
    }

    fn parse(unit: &[u8], payload: &[u8]) -> Option<SequenceHeader> {
        let b = &mut Bits {
            data: payload,
            pos: 0,
        };
        let profile = b.bits(3)?;
        b.skip(1); // still picture
        let reduced = b.bits(1)? == 1;
        let (mut level, mut tier) = (0, 0);
        if reduced {
            level = b.bits(5)?;
        } else {
            let mut delay_bits = None;
            // Timing information
            if b.bits(1)? == 1 {
                b.skip(64);
                if b.bits(1)? == 1 {
                    b.uvlc()?;
                }
                if b.bits(1)? == 1 {
                    delay_bits = Some(b.bits(5)? as usize + 1);
                    b.skip(32 + 5 + 5);
                }
            }
            let display_delay = b.bits(1)? == 1;
            for i in 0..=b.bits(5)? {
                b.skip(12);
                let this_level = b.bits(5)?;
                let this_tier = if this_level > 7 { b.bits(1)? } else { 0 };
                if i == 0 {
                    (level, tier) = (this_level, this_tier);
                }
                if let Some(n) = delay_bits {
                    if b.bits(1)? == 1 {
                        b.skip(2 * n + 1);
                    }
                }
                if display_delay && b.bits(1)? == 1 {
                    b.skip(4);
                }
            }
        }
        let (width_bits, height_bits) = (b.bits(4)? + 1, b.bits(4)? + 1);
        let size = Resolution::new(b.bits(width_bits)? + 1, b.bits(height_bits)? + 1);
        if !reduced && b.bits(1)? == 1 {
            b.skip(4 + 3); // frame ids
        }
        b.skip(3); // superblock size, intra tools
        if !reduced {
            b.skip(4); // inter tools
            let order_hint = b.bits(1)? == 1;
            if order_hint {
                b.skip(2);
            }
            // 1 leaves the choice to every frame, which counts as "maybe".
            let screen_content = b.bits(1)? == 1 || b.bits(1)? == 1;
            if screen_content && b.bits(1)? == 0 {
                b.skip(1);
            }
            if order_hint {
                b.skip(3);
            }
        }
        b.skip(3); // superres, cdef, restoration

        let high = b.bits(1)?;
        let twelve = if profile == 2 && high == 1 {
            b.bits(1)?
        } else {
            0
        };
        let mono = if profile == 1 { 0 } else { b.bits(1)? };
        let color = if b.bits(1)? == 1 {
            [b.bits(8)?, b.bits(8)?, b.bits(8)?]
        } else {
            [2; 3]
        };
        let (mut sub_x, mut sub_y, mut position) = (1, 1, 0);
        let mut full_range = true;
        // BT.709 primaries with sRGB and the identity matrix are RGB.
        if mono == 0 && color == [1, 13, 0] {
            (sub_x, sub_y) = (0, 0);
        } else {
            full_range = b.bits(1)? == 1;
            if mono == 0 {
                (sub_x, sub_y) = match (profile, twelve) {
                    (0, _) => (1, 1),
                    (1, _) => (0, 0),
                    (_, 0) => (1, 0),
                    _ if b.bits(1)? == 0 => (0, 0),
                    _ => (1, b.bits(1)?),
                };
                if (sub_x, sub_y) == (1, 1) {
                    position = b.bits(2)?;
                }
            }
        }
        let flags =
            tier << 7 | high << 6 | twelve << 5 | mono << 4 | sub_x << 3 | sub_y << 2 | position;
        Some(SequenceHeader {
            size,
            bit_depth: 8 + 2 * (high + twelve) as u8,
            color: color.map(|number| number as u8),
            full_range,
            record: [0x81, (profile << 5 | level) as u8, flags as u8, 0],
            unit: unit.to_vec(),
        })
    }
}

/// The unit at the start of `data`: its type, its content and its length.
fn unit(data: &[u8]) -> Option<(u8, &[u8], usize)> {
    let first = *data.first()?;
    let kind = first >> 3 & 0xF;
    let extension = usize::from(first >> 2 & 1);
    let mut at = 1 + extension;
    let mut size = data.len().checked_sub(at)?;
    if first >> 1 & 1 == 1 {
        size = 0;
        for shift in (0..56).step_by(7) {
            let byte = *data.get(at)?;
            at += 1;
            size |= usize::from(byte & 0x7F).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                break;
            }
        }
    }
    let end = at.checked_add(size)?;
    // Every unit has a header, so the loop above gets on.
    Some((kind, data.get(at..end)?, end))
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |value, _| {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = byte >> (7 - self.pos % 8) & 1;
            self.pos += 1;
            Some(value << 1 | u32::from(bit))
        })
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    /// Variable length code, of which only the length matters here.
    fn uvlc(&mut self) -> Option<()> {
        let mut zeros = 0;
        while self.bits(1)? == 0 {
            zeros += 1;
        }
        if zeros < 32 {
            self.skip(zeros);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `av1C` records out of files that ffmpeg made with SVT-AV1, and what is
    /// in them.
    const SAMPLES: [(&[u8], u32, u32, u8); 3] = [
        (
            &[
                0x81, 0x09, 0x0C, 0x00, 0x0A, 0x0F, 0x02, 0x00, 0x00, 0x4A, 0x55, 0x5D, 0xFE, 0x1B,
                0x80, 0x5F, 0x02, 0x18, 0x1A, 0x04, 0x08,
            ],
            1920,
            1080,
            8,
        ),
        (
            &[
                0x81, 0x08, 0x4C, 0x00, 0x0A, 0x0C, 0x02, 0x00, 0x00, 0x42, 0x95, 0x35, 0x56, 0xFF,
                0x00, 0xBE, 0x10, 0x10,
            ],
            1366,
            768,
            10,
        ),
        // With the matrix of BT.709 written out.
        (
            &[
                0x81, 0x11, 0x0C, 0x00, 0x0A, 0x0F, 0x02, 0x00, 0x00, 0x8A, 0x97, 0x7D, 0xFF, 0x0D,
                0xE0, 0x17, 0xC0, 0x81, 0x01, 0x00, 0x82,
            ],
            3840,
            2160,
            8,
        ),
    ];

    #[test]
    fn real_sequence_headers_are_read() {
        for (record, width, height, bit_depth) in SAMPLES {
            let unit = &record[4..];
            // As it comes in a stream: behind a temporal delimiter, before a frame.
            let stream = [&[0x12, 0][..], unit, &[0x32, 1, 0xFF]].concat();
            let header = SequenceHeader::find(&stream).expect("a header");
            assert_eq!(header.size, Resolution::new(width, height));
            assert_eq!(header.bit_depth, bit_depth);
            assert_eq!(header.config_record(), record);
        }
    }

    #[test]
    fn colors_are_read() {
        let of = |unit: &[u8]| {
            let header = SequenceHeader::find(unit).expect("a header");
            (header.color, header.full_range)
        };
        // The screen of a Mac: Display P3 with sRGB, and nothing about the matrix.
        assert_eq!(of(&SAMPLES[0].0[4..]), ([12, 13, 2], false));
        assert_eq!(of(&SAMPLES[1].0[4..]), ([2, 2, 2], false));
        assert_eq!(of(&SAMPLES[2].0[4..]), ([2, 2, 1], false));
        // As NVIDIA's encoder makes them out of a desktop: the primaries of
        // BT.709 with sRGB, but the matrix of BT.601.
        let desktop = [
            0x0A, 0x0F, 0x02, 0x00, 0x00, 0x2D, 0x6A, 0x67, 0xFD, 0x9E, 0x35, 0x7C, 0xC8, 0x08,
            0x68, 0x28, 0x20,
        ];
        assert_eq!(of(&desktop), ([1, 13, 5], false));
    }

    #[test]
    fn broken_streams_do_not_panic() {
        assert_eq!(SequenceHeader::find(&[]), None);
        assert_eq!(SequenceHeader::find(&[0x12, 0]), None);
        let (record, ..) = SAMPLES[0];
        for len in 0..record.len() - 4 {
            let _ = SequenceHeader::find(&record[4..4 + len]);
        }
        for first in 0..=255 {
            let _ =
                SequenceHeader::find(&[first, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1]);
            let _ = SequenceHeader::find(&[0x0A, 5, first, 0xFF, 0, 0xFF, 0]);
        }
    }
}
