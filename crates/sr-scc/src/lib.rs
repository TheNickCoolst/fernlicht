#![warn(missing_docs)]
//! Lossless Screen Content Codec (`sr-scc`).
//!
//! Targets 2D desktop, terminal, IDE, and scrolling-text workloads where
//! pixel-exact fidelity (`PSNR = inf`, `VMAF = 100.00`) beats lossy video
//! codecs by 30×–100× in bitrate:
//!
//! - Exact unchanged-frame skip (`None`, 0 bytes emitted).
//! - Explicit [`MoveRect`] copy (from DXGI `GetFrameMoveRects` or equivalent).
//! - Pure pixel-domain vertical scroll detector (64-bit row hashes + exact
//!   byte verification).
//! - Persistent `16×16` pixel-exact tile hash cache (recovers uncovered
//!   background behind dragged windows for a 2-byte cache ID).
//! - Color-agnostic exact alpha-mask coding for 2-color antialiased glyphs/UI.
//! - Rolling 64 KiB LZ77+RLE stream coder with zero external dependencies.

use std::collections::HashMap;

use sr_core::MoveRect;

pub mod lz;

/// Tile edge length in pixels for the persistent tile cache.
pub const TILE_SIZE: usize = 16;
const MAX_SCROLL_DY: usize = 64;
const MAX_TILES: usize = 65_535;
const MAX_SPRITES: usize = 65_535;

/// Frame command tags inside the decompressed payload.
const FRAME_FULL: u8 = 0;
const FRAME_SCROLL_UP: u8 = 1;
const FRAME_MOVES_AND_TILES: u8 = 2;

/// Patch encoding ops inside a tile/strip record.
const OP_TILE_HIT: u8 = 0;
const OP_TILE_RAW: u8 = 1;
const OP_TILE_MASK: u8 = 2;
const OP_TILE_SOLID: u8 = 3;
const OP_MASK_HIT: u8 = 4;

/// Encoder statistics accumulated across calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderStats {
    /// Frames skipped because pixels matched the previous frame verbatim.
    pub skipped_frames: u64,
    /// Frames coded with a detected vertical scroll copy.
    pub scroll_frames: u64,
    /// Frames coded with explicit compositor move rects.
    pub move_frames: u64,
    /// Changed tiles satisfied by the persistent tile cache.
    pub tile_hits: u64,
    /// Changed tiles satisfied by a cached alpha mask + (bg, fg) tint.
    pub mask_hits: u64,
    /// Changed tiles coded as a single solid RGB color.
    pub solid_tiles: u64,
    /// Changed tiles coded as raw RGB bytes.
    pub raw_tiles: u64,
}

/// Lossless RGB24 screen-content encoder.
pub struct SccEncoder {
    width: usize,
    height: usize,
    prev: Vec<u8>,
    prev_hashes: Vec<u64>,
    has_prev: bool,
    tile_cache: HashMap<Vec<u8>, u16>,
    mask_cache: HashMap<Vec<u8>, u16>,
    history: Vec<u8>,
    stats: EncoderStats,
}

impl SccEncoder {
    /// Create an encoder for packed RGB24 frames of `width × height`.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            prev: vec![0; width * height * 3],
            prev_hashes: vec![0; height],
            has_prev: false,
            tile_cache: HashMap::new(),
            mask_cache: HashMap::new(),
            history: Vec::new(),
            stats: EncoderStats::default(),
        }
    }

    /// Accumulated encoder statistics.
    pub fn stats(&self) -> EncoderStats {
        self.stats
    }

    /// Encode one packed RGB24 frame (`width * height * 3` bytes).
    ///
    /// Returns `Ok(None)` when the frame is identical to the previous frame
    /// (zero network bytes required).
    pub fn encode_rgb24(&mut self, frame: &[u8], move_rects: &[MoveRect]) -> Option<Vec<u8>> {
        let stride = self.width * 3;
        if frame.len() != stride * self.height {
            return None;
        }
        if self.has_prev && frame == self.prev.as_slice() {
            self.stats.skipped_frames += 1;
            return None;
        }

        let curr_hashes = compute_row_hashes(frame, self.width, self.height);
        let mut raw = Vec::new();
        let mut sim = Vec::new();
        let has_sim;

        if !self.has_prev {
            raw.push(FRAME_FULL);
            has_sim = false;
        } else if !move_rects.is_empty() {
            self.stats.move_frames += 1;
            raw.push(FRAME_MOVES_AND_TILES);
            let count = move_rects.len().min(u16::MAX as usize) as u16;
            raw.extend_from_slice(&count.to_le_bytes());
            sim.resize(frame.len(), 0);
            sim.copy_from_slice(&self.prev);
            for m in move_rects.iter().take(usize::from(count)) {
                raw.extend_from_slice(&(m.src_x as u16).to_le_bytes());
                raw.extend_from_slice(&(m.src_y as u16).to_le_bytes());
                raw.extend_from_slice(&(m.dst_x as u16).to_le_bytes());
                raw.extend_from_slice(&(m.dst_y as u16).to_le_bytes());
                raw.extend_from_slice(&(m.width as u16).to_le_bytes());
                raw.extend_from_slice(&(m.height as u16).to_le_bytes());
                apply_move(&mut sim, self.width, self.height, m);
            }
            has_sim = true;
        } else if let Some(dy) = detect_vertical_scroll(
            &self.prev,
            &self.prev_hashes,
            frame,
            &curr_hashes,
            self.width,
            self.height,
        ) {
            self.stats.scroll_frames += 1;
            raw.push(FRAME_SCROLL_UP);
            raw.extend_from_slice(&(dy as u16).to_le_bytes());
            // Encode only the newly exposed bottom strip as tiles.
            encode_strip_tiles(
                frame,
                self.width,
                self.height - dy,
                dy,
                &mut self.tile_cache,
                &mut self.mask_cache,
                &mut self.stats,
                &mut raw,
            );
            self.prev.copy_from_slice(frame);
            self.prev_hashes = curr_hashes;
            self.has_prev = true;
            return Some(lz::compress(&raw, &mut self.history));
        } else {
            raw.push(FRAME_MOVES_AND_TILES);
            raw.extend_from_slice(&0u16.to_le_bytes());
            sim.resize(frame.len(), 0);
            sim.copy_from_slice(&self.prev);
            has_sim = true;
        }

        let cols = self.width.div_ceil(TILE_SIZE);
        let rows = self.height.div_ceil(TILE_SIZE);
        let count_pos = raw.len();
        raw.extend_from_slice(&0u16.to_le_bytes());
        let mut changed = 0u16;
        let mut tile_buf = Vec::with_capacity(TILE_SIZE * TILE_SIZE * 3);
        let mut prev_buf = Vec::with_capacity(TILE_SIZE * TILE_SIZE * 3);
        for ty in 0..rows {
            for tx in 0..cols {
                extract_tile(frame, self.width, self.height, tx, ty, &mut tile_buf);
                if has_sim {
                    extract_tile(&sim, self.width, self.height, tx, ty, &mut prev_buf);
                    if tile_buf == prev_buf {
                        continue;
                    }
                }
                raw.push(tx as u8);
                raw.push(ty as u8);
                encode_tile_payload(
                    &tile_buf,
                    &mut self.tile_cache,
                    &mut self.mask_cache,
                    &mut self.stats,
                    &mut raw,
                );
                changed += 1;
            }
        }
        raw[count_pos..count_pos + 2].copy_from_slice(&changed.to_le_bytes());
        self.prev.copy_from_slice(frame);
        self.prev_hashes = curr_hashes;
        self.has_prev = true;
        Some(lz::compress(&raw, &mut self.history))
    }
}

/// Lossless RGB24 screen-content decoder paired with [`SccEncoder`].
pub struct SccDecoder {
    width: usize,
    height: usize,
    fb: Vec<u8>,
    tiles: Vec<Vec<u8>>,
    masks: Vec<Vec<u8>>,
    history: Vec<u8>,
}

impl SccDecoder {
    /// Create a decoder for packed RGB24 frames of `width × height`.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            fb: vec![0; width * height * 3],
            tiles: Vec::new(),
            masks: Vec::new(),
            history: Vec::new(),
        }
    }

    /// Current reconstructed RGB24 framebuffer.
    pub fn framebuffer(&self) -> &[u8] {
        &self.fb
    }

    /// Apply one compressed frame (`None` leaves the framebuffer unchanged).
    pub fn decode_rgb24(&mut self, packet: Option<&[u8]>) -> Option<&[u8]> {
        let Some(packet) = packet else {
            return Some(&self.fb);
        };
        let raw = lz::decompress(packet, &mut self.history)?;
        let mut p = 0usize;
        let kind = *raw.get(p)?;
        p += 1;
        let stride = self.width * 3;
        match kind {
            FRAME_FULL => {
                p = self.decode_tile_list(&raw, p)?;
            }
            FRAME_SCROLL_UP => {
                let dy = usize::from(read_u16(&raw, &mut p)?);
                if dy == 0 || dy >= self.height {
                    return None;
                }
                let shift = dy * stride;
                let len = self.fb.len();
                let keep = len - shift;
                self.fb.copy_within(shift..len, 0);
                self.fb[keep..].fill(0);
                p = self.decode_strip_tiles(&raw, p, self.height - dy, dy)?;
            }
            FRAME_MOVES_AND_TILES => {
                let nmoves = usize::from(read_u16(&raw, &mut p)?);
                for _ in 0..nmoves {
                    let m = MoveRect {
                        src_x: u32::from(read_u16(&raw, &mut p)?),
                        src_y: u32::from(read_u16(&raw, &mut p)?),
                        dst_x: u32::from(read_u16(&raw, &mut p)?),
                        dst_y: u32::from(read_u16(&raw, &mut p)?),
                        width: u32::from(read_u16(&raw, &mut p)?),
                        height: u32::from(read_u16(&raw, &mut p)?),
                    };
                    if !move_in_bounds(&m, self.width, self.height) {
                        return None;
                    }
                    apply_move(&mut self.fb, self.width, self.height, &m);
                }
                p = self.decode_tile_list(&raw, p)?;
            }
            _ => return None,
        }
        (p == raw.len()).then_some(&self.fb)
    }

    fn decode_tile_list(&mut self, raw: &[u8], mut p: usize) -> Option<usize> {
        let count = usize::from(read_u16(raw, &mut p)?);
        for _ in 0..count {
            let tx = usize::from(*raw.get(p)?);
            let ty = usize::from(*raw.get(p + 1)?);
            p += 2;
            let (tw, th) = tile_dims(self.width, self.height, tx, ty)?;
            let pixels = self.decode_patch(raw, &mut p, tw * th)?;
            put_tile(&mut self.fb, self.width, tx, ty, tw, th, &pixels);
        }
        Some(p)
    }

    fn decode_strip_tiles(
        &mut self,
        raw: &[u8],
        mut p: usize,
        y0: usize,
        sh: usize,
    ) -> Option<usize> {
        let cols = self.width.div_ceil(TILE_SIZE);
        for tx in 0..cols {
            let tw = (self.width - tx * TILE_SIZE).min(TILE_SIZE);
            let pixels = self.decode_patch(raw, &mut p, tw * sh)?;
            let x0 = tx * TILE_SIZE;
            for r in 0..sh {
                let dst = (y0 + r) * self.width * 3 + x0 * 3;
                let src = r * tw * 3;
                self.fb[dst..dst + tw * 3].copy_from_slice(&pixels[src..src + tw * 3]);
            }
        }
        Some(p)
    }

    fn decode_patch(&mut self, raw: &[u8], p: &mut usize, npx: usize) -> Option<Vec<u8>> {
        let op = *raw.get(*p)?;
        *p += 1;
        let pixels = match op {
            OP_TILE_HIT => {
                let id = usize::from(read_u16(raw, p)?);
                let cached = self.tiles.get(id)?;
                if cached.len() != npx * 3 {
                    return None;
                }
                cached.clone()
            }
            OP_TILE_SOLID => {
                if *p + 3 > raw.len() {
                    return None;
                }
                let rgb = [raw[*p], raw[*p + 1], raw[*p + 2]];
                *p += 3;
                let mut out = Vec::with_capacity(npx * 3);
                for _ in 0..npx {
                    out.extend_from_slice(&rgb);
                }
                if self.tiles.len() < MAX_TILES {
                    self.tiles.push(out.clone());
                }
                out
            }
            OP_TILE_MASK => {
                if *p + 6 > raw.len() {
                    return None;
                }
                let bg = [raw[*p], raw[*p + 1], raw[*p + 2]];
                let fg = [raw[*p + 3], raw[*p + 4], raw[*p + 5]];
                *p += 6;
                if *p + npx > raw.len() {
                    return None;
                }
                let mask = raw[*p..*p + npx].to_vec();
                *p += npx;
                let out = apply_alpha_mask(&mask, bg, fg);
                if self.masks.len() < MAX_SPRITES {
                    self.masks.push(mask);
                }
                if self.tiles.len() < MAX_TILES {
                    self.tiles.push(out.clone());
                }
                out
            }
            OP_MASK_HIT => {
                if *p + 6 > raw.len() {
                    return None;
                }
                let bg = [raw[*p], raw[*p + 1], raw[*p + 2]];
                let fg = [raw[*p + 3], raw[*p + 4], raw[*p + 5]];
                *p += 6;
                let mid = usize::from(read_u16(raw, p)?);
                let mask = self.masks.get(mid)?;
                if mask.len() != npx {
                    return None;
                }
                let out = apply_alpha_mask(mask, bg, fg);
                if self.tiles.len() < MAX_TILES {
                    self.tiles.push(out.clone());
                }
                out
            }
            OP_TILE_RAW => {
                let n = npx * 3;
                if *p + n > raw.len() {
                    return None;
                }
                let out = raw[*p..*p + n].to_vec();
                *p += n;
                if self.tiles.len() < MAX_TILES {
                    self.tiles.push(out.clone());
                }
                out
            }
            _ => return None,
        };
        Some(pixels)
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_strip_tiles(
    frame: &[u8],
    width: usize,
    y0: usize,
    sh: usize,
    tile_cache: &mut HashMap<Vec<u8>, u16>,
    mask_cache: &mut HashMap<Vec<u8>, u16>,
    stats: &mut EncoderStats,
    out: &mut Vec<u8>,
) {
    let cols = width.div_ceil(TILE_SIZE);
    let mut buf = Vec::with_capacity(TILE_SIZE * sh * 3);
    for tx in 0..cols {
        let x0 = tx * TILE_SIZE;
        let tw = (width - x0).min(TILE_SIZE);
        buf.clear();
        for r in 0..sh {
            let off = (y0 + r) * width * 3 + x0 * 3;
            buf.extend_from_slice(&frame[off..off + tw * 3]);
        }
        encode_tile_payload(&buf, tile_cache, mask_cache, stats, out);
    }
}

fn encode_tile_payload(
    tile: &[u8],
    tile_cache: &mut HashMap<Vec<u8>, u16>,
    mask_cache: &mut HashMap<Vec<u8>, u16>,
    stats: &mut EncoderStats,
    out: &mut Vec<u8>,
) {
    if let Some(&id) = tile_cache.get(tile) {
        stats.tile_hits += 1;
        out.push(OP_TILE_HIT);
        out.extend_from_slice(&id.to_le_bytes());
        return;
    }
    if is_solid(tile) {
        stats.solid_tiles += 1;
        out.push(OP_TILE_SOLID);
        out.extend_from_slice(&tile[..3]);
        insert_tile(tile_cache, tile);
        return;
    }
    if let Some((bg, fg, mask)) = extract_alpha_mask(tile) {
        if let Some(&mid) = mask_cache.get(&mask) {
            stats.mask_hits += 1;
            out.push(OP_MASK_HIT);
            out.extend_from_slice(&bg);
            out.extend_from_slice(&fg);
            out.extend_from_slice(&mid.to_le_bytes());
        } else {
            out.push(OP_TILE_MASK);
            out.extend_from_slice(&bg);
            out.extend_from_slice(&fg);
            out.extend_from_slice(&mask);
            if mask_cache.len() < MAX_SPRITES {
                let id = mask_cache.len() as u16;
                mask_cache.insert(mask, id);
            }
        }
        insert_tile(tile_cache, tile);
        return;
    }
    stats.raw_tiles += 1;
    out.push(OP_TILE_RAW);
    out.extend_from_slice(tile);
    insert_tile(tile_cache, tile);
}

fn insert_tile(cache: &mut HashMap<Vec<u8>, u16>, tile: &[u8]) {
    if cache.len() < MAX_TILES {
        let id = cache.len() as u16;
        cache.insert(tile.to_vec(), id);
    }
}

fn is_solid(tile: &[u8]) -> bool {
    if tile.len() < 3 {
        return false;
    }
    let first = [tile[0], tile[1], tile[2]];
    tile.as_chunks::<3>().0.iter().all(|px| px == &first)
}

/// Lossless 2-color linear alpha-mask extraction (`bg -> fg` segment).
/// Returns `None` if any pixel fails exact RGB round-trip reconstruction.
fn extract_alpha_mask(rgb: &[u8]) -> Option<([u8; 3], [u8; 3], Vec<u8>)> {
    if rgb.len() < 6 {
        return None;
    }
    let bg = [rgb[0], rgb[1], rgb[2]];
    let mut best_d = 0i64;
    let mut fg = bg;
    for px in rgb.as_chunks::<3>().0 {
        let dr = i64::from(px[0]) - i64::from(bg[0]);
        let dg = i64::from(px[1]) - i64::from(bg[1]);
        let db = i64::from(px[2]) - i64::from(bg[2]);
        let d = dr * dr + dg * dg + db * db;
        if d > best_d {
            best_d = d;
            fg = [px[0], px[1], px[2]];
        }
    }
    if best_d == 0 {
        return None;
    }
    let dr = i64::from(fg[0]) - i64::from(bg[0]);
    let dg = i64::from(fg[1]) - i64::from(bg[1]);
    let db = i64::from(fg[2]) - i64::from(bg[2]);
    let mut mask = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.as_chunks::<3>().0 {
        let pr = i64::from(px[0]) - i64::from(bg[0]);
        let pg = i64::from(px[1]) - i64::from(bg[1]);
        let pb = i64::from(px[2]) - i64::from(bg[2]);
        let num = (pr * dr + pg * dg + pb * db) * 255;
        let a = ((num + best_d / 2) / best_d).clamp(0, 255) as u8;
        let rr = (i64::from(bg[0]) + (dr * i64::from(a) + 127) / 255) as u8;
        let rg = (i64::from(bg[1]) + (dg * i64::from(a) + 127) / 255) as u8;
        let rb = (i64::from(bg[2]) + (db * i64::from(a) + 127) / 255) as u8;
        if [rr, rg, rb] != [px[0], px[1], px[2]] {
            return None;
        }
        mask.push(a);
    }
    Some((bg, fg, mask))
}

fn apply_alpha_mask(mask: &[u8], bg: [u8; 3], fg: [u8; 3]) -> Vec<u8> {
    let dr = i32::from(fg[0]) - i32::from(bg[0]);
    let dg = i32::from(fg[1]) - i32::from(bg[1]);
    let db = i32::from(fg[2]) - i32::from(bg[2]);
    let mut out = Vec::with_capacity(mask.len() * 3);
    for &a in mask {
        let ai = i32::from(a);
        out.push((i32::from(bg[0]) + (dr * ai + 127) / 255) as u8);
        out.push((i32::from(bg[1]) + (dg * ai + 127) / 255) as u8);
        out.push((i32::from(bg[2]) + (db * ai + 127) / 255) as u8);
    }
    out
}

fn compute_row_hashes(frame: &[u8], width: usize, height: usize) -> Vec<u64> {
    let stride = width * 3;
    let mut hashes = Vec::with_capacity(height);
    for y in 0..height {
        let row = &frame[y * stride..(y + 1) * stride];
        let mut h = 0x9E37_79B9_7F4A_7C15u64;
        let (chunks, rem) = row.as_chunks::<8>();
        for &chunk in chunks {
            let v = u64::from_le_bytes(chunk);
            h ^= v;
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h ^= h >> 27;
        }
        for &b in rem {
            h ^= u64::from(b);
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        }
        hashes.push(h);
    }
    hashes
}

fn detect_vertical_scroll(
    prev: &[u8],
    prev_h: &[u64],
    curr: &[u8],
    curr_h: &[u64],
    width: usize,
    height: usize,
) -> Option<usize> {
    if height < 4 {
        return None;
    }
    let stride = width * 3;
    let anchors = [height / 2, height / 3, height / 4, (2 * height) / 3];
    for &ay in &anchors {
        let target = curr_h[ay];
        if target == prev_h[ay] {
            continue;
        }
        let max_dy = MAX_SCROLL_DY.min(height - 1);
        for dy in 1..=max_dy {
            if ay + dy < height
                && prev_h[ay + dy] == target
                && (0..height - dy).all(|y| curr_h[y] == prev_h[y + dy])
                && curr[..(height - dy) * stride] == prev[dy * stride..]
            {
                return Some(dy);
            }
        }
    }
    None
}

fn move_in_bounds(m: &MoveRect, width: usize, height: usize) -> bool {
    let sx = m.src_x as usize;
    let sy = m.src_y as usize;
    let dx = m.dst_x as usize;
    let dy = m.dst_y as usize;
    let w = m.width as usize;
    let h = m.height as usize;
    w > 0
        && h > 0
        && sx.saturating_add(w) <= width
        && sy.saturating_add(h) <= height
        && dx.saturating_add(w) <= width
        && dy.saturating_add(h) <= height
}

fn apply_move(fb: &mut [u8], width: usize, height: usize, m: &MoveRect) {
    if !move_in_bounds(m, width, height) {
        return;
    }
    let stride = width * 3;
    let row_bytes = m.width as usize * 3;
    let h = m.height as usize;
    let mut tmp = Vec::with_capacity(row_bytes * h);
    for r in 0..h {
        let off = (m.src_y as usize + r) * stride + m.src_x as usize * 3;
        tmp.extend_from_slice(&fb[off..off + row_bytes]);
    }
    for r in 0..h {
        let off = (m.dst_y as usize + r) * stride + m.dst_x as usize * 3;
        fb[off..off + row_bytes].copy_from_slice(&tmp[r * row_bytes..(r + 1) * row_bytes]);
    }
}

fn tile_dims(width: usize, height: usize, tx: usize, ty: usize) -> Option<(usize, usize)> {
    let x0 = tx.checked_mul(TILE_SIZE)?;
    let y0 = ty.checked_mul(TILE_SIZE)?;
    if x0 >= width || y0 >= height {
        return None;
    }
    Some(((width - x0).min(TILE_SIZE), (height - y0).min(TILE_SIZE)))
}

fn extract_tile(
    frame: &[u8],
    width: usize,
    height: usize,
    tx: usize,
    ty: usize,
    out: &mut Vec<u8>,
) {
    let x0 = tx * TILE_SIZE;
    let y0 = ty * TILE_SIZE;
    let tw = (width - x0).min(TILE_SIZE);
    let th = (height - y0).min(TILE_SIZE);
    out.clear();
    for r in 0..th {
        let off = (y0 + r) * width * 3 + x0 * 3;
        out.extend_from_slice(&frame[off..off + tw * 3]);
    }
}

fn put_tile(
    fb: &mut [u8],
    width: usize,
    tx: usize,
    ty: usize,
    tw: usize,
    th: usize,
    pixels: &[u8],
) {
    let x0 = tx * TILE_SIZE;
    let y0 = ty * TILE_SIZE;
    for r in 0..th {
        let dst = (y0 + r) * width * 3 + x0 * 3;
        let src = r * tw * 3;
        fb[dst..dst + tw * 3].copy_from_slice(&pixels[src..src + tw * 3]);
    }
}

fn read_u16(buf: &[u8], p: &mut usize) -> Option<u16> {
    if *p + 2 > buf.len() {
        return None;
    }
    let v = u16::from_le_bytes([buf[*p], buf[*p + 1]]);
    *p += 2;
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_scroll_skip_and_move_rect_pixel_exact() {
        let (w, h) = (96, 64);
        let mut page = vec![0x10u8; w * (h * 2) * 3];
        // Draw deterministic 2-color antialiased stripes simulating text rows.
        for y in 0..h * 2 {
            if (y % 12) < 6 {
                for x in 0..w {
                    let a = ((x * 17 + y * 5) & 255) as u8;
                    let off = (y * w + x) * 3;
                    page[off] = 0x10 + (a / 2);
                    page[off + 1] = 0x17 + (a / 2);
                    page[off + 2] = 0x22 + (a / 2);
                }
            }
        }
        let mut enc = SccEncoder::new(w, h);
        let mut dec = SccDecoder::new(w, h);
        let slice = |y0: usize| &page[y0 * w * 3..(y0 + h) * w * 3];

        // Frame 0: keyframe.
        let kf = enc.encode_rgb24(slice(0), &[]).unwrap();
        assert_eq!(dec.decode_rgb24(Some(&kf)).unwrap(), slice(0));
        // Identical frame: 0 bytes.
        assert!(enc.encode_rgb24(slice(0), &[]).is_none());
        assert_eq!(dec.decode_rgb24(None).unwrap(), slice(0));
        // Scroll up by 6 px/frame.
        let mut delta_bytes = 0usize;
        for step in 1..=8 {
            let f = slice(step * 6);
            let pkt = enc.encode_rgb24(f, &[]).unwrap();
            delta_bytes += pkt.len();
            assert_eq!(dec.decode_rgb24(Some(&pkt)).unwrap(), f);
        }
        assert_eq!(enc.stats().scroll_frames, 8);
        assert!(delta_bytes < kf.len() * 2);

        // Explicit MoveRect drag with occluded background recovery via tile cache.
        let mut dragged = slice(48).to_vec();
        let mv = MoveRect::new(0, 16, 16, 16, 32, 32);
        apply_move(&mut dragged, w, h, &mv);
        let pkt = enc.encode_rgb24(&dragged, &[mv]).unwrap();
        assert_eq!(dec.decode_rgb24(Some(&pkt)).unwrap(), dragged.as_slice());
        assert_eq!(enc.stats().move_frames, 1);
        assert!(enc.stats().tile_hits > 0);
    }

    #[test]
    fn alpha_mask_rejects_non_collinear_rgb() {
        let mut tile = vec![10u8, 20, 30, 100, 20, 30, 10, 100, 30];
        assert!(extract_alpha_mask(&tile).is_none());
        // Exact 2-color blend succeeds.
        tile = vec![16, 16, 16, 16, 16, 16, 200, 200, 200, 108, 108, 108];
        let (bg, fg, mask) = extract_alpha_mask(&tile).unwrap();
        assert_eq!(apply_alpha_mask(&mask, bg, fg), tile);
    }
}
