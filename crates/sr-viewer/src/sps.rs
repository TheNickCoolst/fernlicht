//! Picture size and parameter sets of a stream, for decoders that want to know them
//! before the first frame.

use sr_core::av1::SequenceHeader;
use sr_core::{Codec, Resolution};

/// What the first keyframe says about the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    /// Visible picture size.
    pub size: Resolution,
    /// All parameter sets, each with a start code. For AV1 the `av1C` record.
    pub headers: Vec<u8>,
}

/// NAL units of an Annex-B frame, without start codes.
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
        // Parameter sets come first and are small.
        if starts.len() > 16 {
            break;
        }
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|s| s - 3)
        .chain([data.len()])
        .collect();
    starts.into_iter().zip(ends).map(|(start, end)| {
        let nal = &data[start..end];
        let len = nal.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        &nal[..len]
    })
}

/// Read the stream's properties from a keyframe.
pub fn stream_info(codec: Codec, frame: &[u8]) -> Option<StreamInfo> {
    if codec == Codec::Av1 {
        let header = SequenceHeader::find(frame)?;
        return Some(StreamInfo {
            size: header.size,
            headers: header.config_record(),
        });
    }
    let mut size = None;
    let mut headers = Vec::new();
    for nal in nal_units(frame) {
        let &[first, ..] = nal else { continue };
        let (is_header, is_sps) = match codec {
            Codec::H264 => (matches!(first & 0x1F, 7 | 8), first & 0x1F == 7),
            Codec::Hevc => (
                matches!(first >> 1 & 0x3F, 32..=34),
                first >> 1 & 0x3F == 33,
            ),
            _ => return None,
        };
        if is_header {
            headers.extend_from_slice(&[0, 0, 0, 1]);
            headers.extend_from_slice(nal);
        }
        if is_sps {
            let bits = &mut Bits::new(nal);
            size = match codec {
                Codec::H264 => h264_size(bits),
                _ => hevc_size(bits),
            };
        }
    }
    Some(StreamInfo {
        size: size?,
        headers,
    })
}

/// Reads bits, most significant first, without the emulation bytes.
struct Bits {
    data: Vec<u8>,
    pos: usize,
}

impl Bits {
    fn new(nal: &[u8]) -> Bits {
        let mut data = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal {
            // This byte only keeps start codes from appearing in the data.
            if b == 3 && zeros >= 2 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Bits { data, pos: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = byte >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    /// Exp-Golomb code.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        let half = (v / 2 + v % 2) as i32;
        Some(if v % 2 == 1 { half } else { -half })
    }
}

fn cropped(width: u32, height: u32, crop: [u32; 4], unit: (u32, u32)) -> Option<Resolution> {
    let [left, right, top, bottom] = crop;
    let width = width.checked_sub(left.checked_add(right)?.checked_mul(unit.0)?)?;
    let height = height.checked_sub(top.checked_add(bottom)?.checked_mul(unit.1)?)?;
    (width > 0 && height > 0 && width <= 16384 && height <= 16384)
        .then_some(Resolution { width, height })
}

fn h264_size(b: &mut Bits) -> Option<Resolution> {
    b.skip(8);
    let profile = b.bits(8)?;
    b.skip(16);
    b.ue()?; // id
    let mut chroma = 1;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = b.ue()?;
        if chroma == 3 {
            b.skip(1);
        }
        b.ue()?; // luma depth
        b.ue()?; // chroma depth
        b.skip(1);
        if b.bit()? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.bit()? == 0 {
                    continue;
                }
                let (mut last, mut next) = (8i32, 8i32);
                for _ in 0..if i < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + b.se()?) & 0xFF;
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    b.ue()?; // frame number bits
    match b.ue()? {
        0 => {
            b.ue()?;
        }
        1 => {
            b.skip(1);
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()?.min(255) {
                b.se()?;
            }
        }
        _ => {}
    }
    b.ue()?; // reference frames
    b.skip(1);
    let width = b.ue()?.checked_add(1)?.checked_mul(16)?;
    let rows = b.ue()?.checked_add(1)?.checked_mul(16)?;
    let frames_only = b.bit()?;
    if frames_only == 0 {
        b.skip(1);
    }
    b.skip(1);
    let fields = 2 - frames_only;
    let mut crop = [0; 4];
    if b.bit()? == 1 {
        for c in &mut crop {
            *c = b.ue()?;
        }
    }
    let unit = match chroma {
        1 => (2, 2 * fields),
        2 => (2, fields),
        _ => (1, fields),
    };
    cropped(width, rows.checked_mul(fields)?, crop, unit)
}

fn hevc_size(b: &mut Bits) -> Option<Resolution> {
    b.skip(16 + 4);
    let layers = b.bits(3)?;
    b.skip(1);
    b.skip(88 + 8); // general profile, tier and level
    let mut present = Vec::new();
    for _ in 0..layers {
        present.push((b.bit()?, b.bit()?));
    }
    if layers > 0 {
        b.skip(2 * (8 - layers as usize));
    }
    for (profile, level) in present {
        b.skip(88 * profile as usize + 8 * level as usize);
    }
    b.ue()?; // id
    let chroma = b.ue()?;
    if chroma == 3 {
        b.skip(1);
    }
    let width = b.ue()?;
    let height = b.ue()?;
    let mut crop = [0; 4];
    if b.bit()? == 1 {
        for c in &mut crop {
            *c = b.ue()?;
        }
    }
    let unit = match chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    cropped(width, height, crop, unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn sizes_of_real_streams_are_read() {
        // Written by libx264, libx265 and VideoToolbox.
        let samples = [
            (Codec::H264, "67640028acd940780227e5c044000003000400000300f03c60c658", 1920, 1080),
            (Codec::H264, "6742c01fd9004605be22b0110000030001000003003c0f183248", 1106, 718),
            (Codec::H264, "27640028ac5680780227e540", 1920, 1080),
            (Codec::H264, "67f4001e919b281405ff138088000003000800000301e078b16cb0", 640, 360),
            (Codec::Hevc, "420101016000000300900000030000030096a001402005a165959a4932bc05a020000003002000000303c1", 2560, 1440),
            (Codec::Hevc, "420101016000000300b00000030000030078a002b080301cde205ee45914bff2e7f13fac05a810101004", 1366, 768),
        ];
        for (codec, sps, width, height) in samples {
            let sps = hex(sps);
            let (pps, slice): (&[u8], &[u8]) = match codec {
                Codec::H264 => (&[0x68, 1, 2], &[0x65, 9, 9, 9]),
                _ => (&[0x44, 1, 2], &[0x26, 1, 9, 9]),
            };
            let frame = [
                &[0, 0, 0, 1],
                &sps[..],
                &[0, 0, 1],
                pps,
                &[0, 0, 0, 1],
                slice,
            ]
            .concat();
            let info = stream_info(codec, &frame).unwrap();
            assert_eq!(info.size, Resolution { width, height });
            let headers = [&[0, 0, 0, 1], &sps[..], &[0, 0, 0, 1], pps].concat();
            assert_eq!(info.headers, headers);
        }
    }

    #[test]
    fn the_header_of_av1_is_read() {
        let header = hex("0a0f0200004a555dfe1b805f02181a0408");
        let frame = [&header[..], &[0x32, 3, 1, 2, 3]].concat();
        let info = stream_info(Codec::Av1, &frame).unwrap();
        assert_eq!(
            info.size,
            Resolution {
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(info.headers, [&[0x81, 9, 0xC, 0], &header[..]].concat());
        assert_eq!(stream_info(Codec::Av1, &frame[..9]), None);
        assert_eq!(stream_info(Codec::Av1, &[0x32, 3, 1, 2, 3]), None);
    }

    #[test]
    fn broken_headers_do_not_panic() {
        assert_eq!(stream_info(Codec::H264, &[]), None);
        assert_eq!(stream_info(Codec::H264, &[0, 0, 1]), None);
        let sps = hex("67640028acd940780227e5c044000003000400000300f03c60c658");
        for cut in 1..sps.len() {
            for flip in 0..8 {
                let mut bad = [&[0, 0, 1], &sps[..cut]].concat();
                *bad.last_mut().unwrap() ^= 1 << flip;
                let _ = stream_info(Codec::H264, &bad);
                bad[3] = 0x42;
                let _ = stream_info(Codec::Hevc, &bad);
            }
        }
        let _ = stream_info(Codec::H264, &[0, 0, 1, 0x67, 100, 0, 0]);
    }
}
