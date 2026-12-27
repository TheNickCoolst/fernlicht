//! Small zero-dependency LZ77+RLE byte packer for [`crate`] streams.
//!
//! Frame encoding keeps a tiny rolling hash table (64 KiB window) across frames
//! so repeated commands, palette indices, and glyph masks compress cleanly with
//! zero external dependencies and deterministic, bounded memory.

/// Encode `input` into a self-delimiting LZ77 stream using `history` (updated
/// in place on both encoder and decoder for cross-frame compression).
///
/// Format:
/// - `0x00..=0x7F`: literal run of `b + 1` bytes (1..=128)
/// - `0x80..=0xBF`: match of length `(b & 0x3F) + 4` (4..=67), followed by
///   `dist: u16` (1..=65535 back from end of `history` + emitted output).
/// - `0xC0..=0xFF`: RLE repeat of single byte `next` for `(b & 0x3F) + 4` bytes.
pub fn compress(input: &[u8], history: &mut Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 16);
    let base = history.len();
    history.extend_from_slice(input);

    // 4-byte hash table pointing to most recent offset in `history`.
    const TABLE_BITS: usize = 14;
    const TABLE_SIZE: usize = 1 << TABLE_BITS;
    let mut table = vec![usize::MAX; TABLE_SIZE];
    // Warm up hash table from the tail of prior history (up to 64 KiB back).
    let warm_start = base.saturating_sub(65_535);
    if base >= warm_start + 4 {
        for p in warm_start..base - 3 {
            let h = hash4(&history[p..p + 4], TABLE_BITS);
            table[h] = p;
        }
    }

    let mut lit_start = base;
    let end = history.len();
    let mut pos = base;

    while pos < end {
        // Check RLE repeat first (crushes blank rows and uniform masks).
        let byte = history[pos];
        let mut rle = 1usize;
        while pos + rle < end && rle < 67 && history[pos + rle] == byte {
            rle += 1;
        }
        if rle >= 4 {
            flush_literals(&history[lit_start..pos], &mut out);
            out.push(0xC0 | ((rle - 4) as u8));
            out.push(byte);
            for p in pos..(pos + rle).min(end.saturating_sub(3)) {
                table[hash4(&history[p..p + 4], TABLE_BITS)] = p;
            }
            pos += rle;
            lit_start = pos;
            continue;
        }

        // Check LZ77 match in rolling 64 KiB window.
        if pos + 4 <= end {
            let h = hash4(&history[pos..pos + 4], TABLE_BITS);
            let cand = table[h];
            table[h] = pos;
            if cand != usize::MAX && pos > cand && pos - cand <= 65_535 {
                let mut mlen = 0usize;
                while mlen < 67 && pos + mlen < end && history[cand + mlen] == history[pos + mlen] {
                    mlen += 1;
                }
                if mlen >= 4 {
                    flush_literals(&history[lit_start..pos], &mut out);
                    let dist = (pos - cand) as u16;
                    out.push(0x80 | ((mlen - 4) as u8));
                    out.extend_from_slice(&dist.to_le_bytes());
                    let limit = (pos + mlen).min(end.saturating_sub(3));
                    for p in pos + 1..limit {
                        table[hash4(&history[p..p + 4], TABLE_BITS)] = p;
                    }
                    pos += mlen;
                    lit_start = pos;
                    continue;
                }
            }
        }
        pos += 1;
    }

    flush_literals(&history[lit_start..end], &mut out);
    trim_history(history);
    out
}

/// Decode a frame produced by [`compress`], updating the shared rolling `history`.
pub fn decompress(input: &[u8], history: &mut Vec<u8>) -> Option<Vec<u8>> {
    let start = history.len();
    let mut i = 0usize;
    while i < input.len() {
        let tag = input[i];
        i += 1;
        if tag < 0x80 {
            let n = usize::from(tag) + 1;
            if i + n > input.len() {
                return None;
            }
            history.extend_from_slice(&input[i..i + n]);
            i += n;
        } else if tag < 0xC0 {
            if i + 2 > input.len() {
                return None;
            }
            let mlen = usize::from(tag & 0x3F) + 4;
            let dist = usize::from(u16::from_le_bytes([input[i], input[i + 1]]));
            i += 2;
            if dist == 0 || dist > history.len() {
                return None;
            }
            for _ in 0..mlen {
                let b = history[history.len() - dist];
                history.push(b);
            }
        } else {
            if i >= input.len() {
                return None;
            }
            let rle = usize::from(tag & 0x3F) + 4;
            let b = input[i];
            i += 1;
            history.resize(history.len() + rle, b);
        }
    }
    let out = history[start..].to_vec();
    trim_history(history);
    Some(out)
}

#[inline]
fn hash4(s: &[u8], bits: usize) -> usize {
    let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    (v.wrapping_mul(0x9E37_79B1) >> (32 - bits)) as usize
}

fn flush_literals(lits: &[u8], out: &mut Vec<u8>) {
    for chunk in lits.chunks(128) {
        out.push((chunk.len() - 1) as u8);
        out.extend_from_slice(chunk);
    }
}

fn trim_history(history: &mut Vec<u8>) {
    const MAX_KEEP: usize = 65_535;
    if history.len() > MAX_KEEP * 2 {
        let drop = history.len() - MAX_KEEP;
        history.drain(..drop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_across_multiple_frames() {
        let mut eh = Vec::new();
        let mut dh = Vec::new();
        let samples = [
            vec![0u8; 500],
            b"hello world hello world hello world hello world!".to_vec(),
            b"hello world hello world 1234567890 hello world!".to_vec(),
            (0..=255u8).collect(),
        ];
        for s in &samples {
            let c = compress(s, &mut eh);
            let d = decompress(&c, &mut dh).expect("valid stream");
            assert_eq!(&d, s);
        }
        assert!(compress(&vec![42u8; 1024], &mut eh).len() < 40);
        assert!(decompress(&[0x80, 0xFF, 0xFF], &mut Vec::new()).is_none());
    }
}
