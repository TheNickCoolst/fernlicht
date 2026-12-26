//! Zero-allocation fragmenter and bounded reassembler.

use crate::video::VideoFragment;

/// A completed reassembled frame (borrows the reassembler's slot buffer).
#[derive(Debug)]
/// CompletedFrame
pub struct CompletedFrame<'a> {
    /// Stream id.
    pub stream_id: u8,
    /// Frame id.
    pub frame_id: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Original frame length in bytes.
    pub orig_len: u32,
    /// True if keyframe.
    pub keyframe: bool,
    /// Reassembled frame bytes (may include zero padding to orig_len).
    pub data: &'a [u8],
}

/// Outcome of pushing a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// PushOutcome
pub enum PushOutcome {
    /// Fragment ignored (too old, duplicate, or unknown).
    Ignored,
    /// Fragment stored; frame still incomplete.
    Stored,
    /// Frame completed (callback invoked).
    Complete,
    /// A frame was evicted to make room.
    Evicted(u32),
}

/// Bounded reassembler of video frames.
pub struct Reassembler {
    max_frame_bytes: usize,
    max_total_bytes: usize,
    slots: Vec<Slot>,
    total_bytes: usize,
    free_bufs: Vec<Vec<u8>>,
    free_bitmap: Vec<Vec<u64>>,
    stats_completed: u64,
    stats_evicted: u64,
    stats_dup: u64,
}

struct Slot {
    active: bool,
    stream_id: u8,
    frame_id: u32,
    pts_us: u64,
    orig_len: u32,
    frag_count: u16,
    received: u16,
    keyframe: bool,
    last_touch: u64,
    buf: Vec<u8>,
    bitmap: Vec<u64>,
}

impl Slot {
    fn new() -> Self {
        Slot {
            active: false,
            stream_id: 0,
            frame_id: 0,
            pts_us: 0,
            orig_len: 0,
            frag_count: 0,
            received: 0,
            keyframe: false,
            last_touch: 0,
            buf: Vec::new(),
            bitmap: Vec::new(),
        }
    }
}

impl Reassembler {
    /// Create a reassembler with the given bounds.
    pub fn new(max_inflight: usize, max_frame_bytes: usize, max_total_bytes: usize) -> Self {
        let mut slots = Vec::with_capacity(max_inflight);
        for _ in 0..max_inflight {
            slots.push(Slot::new());
        }
        Reassembler {
            max_frame_bytes,
            max_total_bytes,
            slots,
            total_bytes: 0,
            free_bufs: Vec::new(),
            free_bitmap: Vec::new(),
            stats_completed: 0,
            stats_evicted: 0,
            stats_dup: 0,
        }
    }

    /// Number of active frames.
    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.active).count()
    }

    /// Total bytes retained by slot buffers (capacity).
    pub fn retained_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Stats.
    pub fn stats_completed(&self) -> u64 {
        self.stats_completed
    }

    /// stats_evicted
    pub fn stats_evicted(&self) -> u64 {
        self.stats_evicted
    }

    /// stats_dup
    pub fn stats_dup(&self) -> u64 {
        self.stats_dup
    }

    fn oldest_active_index(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, s) in self.slots.iter().enumerate() {
            if s.active {
                match best {
                    Some(bi) if self.slots[bi].last_touch <= s.last_touch => {}
                    _ => best = Some(i),
                }
            }
        }
        best
    }

    fn get_slot_for(&mut self, frame_id: u32) -> Option<usize> {
        for (i, s) in self.slots.iter().enumerate() {
            if s.active && s.frame_id == frame_id {
                return Some(i);
            }
        }
        None
    }

    /// Push a fragment. Invokes `on_complete` with the frame data when complete.
    pub fn push(
        &mut self,
        frag: &VideoFragment,
        now_us: u64,
        keyframe: bool,
        on_complete: &mut dyn FnMut(CompletedFrame),
    ) -> PushOutcome {
        if frag.orig_len as usize > self.max_frame_bytes {
            return PushOutcome::Ignored;
        }
        // Security: validate fragment metadata from untrusted input.
        if frag.frag_count == 0 || frag.frag_count > 1024 {
            return PushOutcome::Ignored;
        }
        if frag.frag_index >= frag.frag_count {
            return PushOutcome::Ignored;
        }
        // find or create slot
        let slot_idx = if let Some(i) = self.get_slot_for(frag.frame_id) {
            i
        } else {
            // find free slot
            let free = self.slots.iter().position(|s| !s.active);
            match free {
                Some(i) => i,
                None => {
                    // evict oldest
                    if let Some(i) = self.oldest_active_index() {
                        self.evict_slot(i);
                        self.stats_evicted += 1;
                        i
                    } else {
                        return PushOutcome::Ignored;
                    }
                }
            }
        };

        // If slot is being freshly activated, init
        let was_active =
            self.slots[slot_idx].active && self.slots[slot_idx].frame_id == frag.frame_id;
        if !was_active {
            // capacity check for total bytes
            let need = frag.orig_len as usize;
            while self.total_bytes + need > self.max_total_bytes && self.active_count() > 0 {
                if let Some(i) = self.oldest_active_index() {
                    if i == slot_idx {
                        break;
                    }
                    self.evict_slot(i);
                    self.stats_evicted += 1;
                } else {
                    break;
                }
            }
            // reuse or allocate buffer
            let buf = if let Some(mut b) = self.free_bufs.pop() {
                b.clear();
                if b.capacity() < need {
                    // grow (rare)
                    b.reserve(need - b.capacity());
                }
                b.resize(need, 0);
                b
            } else {
                vec![0u8; need]
            };
            let bitmap_words = (frag.frag_count as usize).div_ceil(64);
            let bitmap = if let Some(mut b) = self.free_bitmap.pop() {
                b.clear();
                b.resize(bitmap_words, 0);
                b
            } else {
                vec![0u64; bitmap_words]
            };
            let slot = &mut self.slots[slot_idx];
            // account bytes
            self.total_bytes += buf.capacity();
            if slot.active {
                // evict previous
                self.total_bytes = self.total_bytes.saturating_sub(slot.buf.capacity());
                self.free_bufs.push(std::mem::take(&mut slot.buf));
                self.free_bitmap.push(std::mem::take(&mut slot.bitmap));
            }
            slot.active = true;
            slot.stream_id = frag.stream_id;
            slot.frame_id = frag.frame_id;
            slot.pts_us = frag.pts_us;
            slot.orig_len = frag.orig_len;
            slot.frag_count = frag.frag_count;
            slot.received = 0;
            slot.keyframe = keyframe;
            slot.last_touch = now_us;
            slot.buf = buf;
            slot.bitmap = bitmap;
        }

        let slot = &mut self.slots[slot_idx];
        slot.last_touch = now_us;

        // duplicate check
        let word = frag.frag_index as usize / 64;
        let bit = frag.frag_index as usize % 64;
        if word < slot.bitmap.len() && (slot.bitmap[word] & (1u64 << bit)) != 0 {
            self.stats_dup += 1;
            return PushOutcome::Ignored;
        }

        // store
        let offset = frag.frag_offset as usize;
        let Some(end) = offset.checked_add(frag.data.len()) else {
            return PushOutcome::Ignored;
        };
        if end > slot.buf.len() || end as u64 > slot.orig_len as u64 {
            return PushOutcome::Ignored;
        }
        slot.buf[offset..end].copy_from_slice(frag.data);
        if word < slot.bitmap.len() {
            slot.bitmap[word] |= 1u64 << bit;
        }
        slot.received += 1;

        if slot.received as usize >= slot.frag_count as usize {
            // complete
            let slot = &mut self.slots[slot_idx];
            let data = &slot.buf[..slot.orig_len as usize];
            let cf = CompletedFrame {
                stream_id: slot.stream_id,
                frame_id: slot.frame_id,
                pts_us: slot.pts_us,
                orig_len: slot.orig_len,
                keyframe: slot.keyframe,
                data,
            };
            // invoke callback (data borrows slot.buf)
            on_complete(cf);
            // free slot but retain buffers
            let slot = &mut self.slots[slot_idx];
            self.total_bytes = self.total_bytes.saturating_sub(slot.buf.capacity());
            self.free_bufs.push(std::mem::take(&mut slot.buf));
            self.free_bitmap.push(std::mem::take(&mut slot.bitmap));
            slot.active = false;
            self.stats_completed += 1;
            return PushOutcome::Complete;
        }
        PushOutcome::Stored
    }

    fn evict_slot(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        if slot.active {
            self.total_bytes = self.total_bytes.saturating_sub(slot.buf.capacity());
            self.free_bufs.push(std::mem::take(&mut slot.buf));
            self.free_bitmap.push(std::mem::take(&mut slot.bitmap));
            slot.active = false;
            self.stats_evicted += 1;
        }
    }

    /// Fill `out` with missing fragment indices for `frame_id`. Returns true if frame is active.
    pub fn missing_indices(&self, frame_id: u32, out: &mut Vec<u16>) -> bool {
        out.clear();
        for slot in &self.slots {
            if slot.active && slot.frame_id == frame_id {
                for i in 0..slot.frag_count {
                    let w = i as usize / 64;
                    let b = i as usize % 64;
                    if w < slot.bitmap.len() && (slot.bitmap[w] & (1u64 << b)) == 0 {
                        out.push(i);
                    }
                }
                return true;
            }
        }
        false
    }

    /// Drop a frame's slot if present.
    pub fn drop_frame(&mut self, frame_id: u32) {
        for i in 0..self.slots.len() {
            if self.slots[i].active && self.slots[i].frame_id == frame_id {
                self.evict_slot(i);
                return;
            }
        }
    }
}

/// Fragmenter: splits a frame into fragments into caller-provided buffers.
pub struct Fragmenter {
    buf: Vec<u8>,
}

impl Fragmenter {
    /// Create a new fragmenter with a pre-sized internal buffer.
    pub fn new(max_datagram: usize) -> Self {
        Fragmenter {
            buf: Vec::with_capacity(max_datagram),
        }
    }

    /// Fragment `data` into `frag_count` fragments, invoking `on_packet` for each
    /// encoded fragment (common header + fragment header + payload).
    ///
    /// `encode_header` is a closure that writes the common header into a buffer
    /// and returns bytes written; the fragmenter appends the fragment header + payload.
    /// To keep it simple, the caller provides a mutable common header template.
    #[allow(clippy::too_many_arguments)]
    /// fragment
    pub fn fragment(
        &mut self,
        common_header_bytes: &[u8],
        stream_id: u8,
        frame_id: u32,
        pts_us: u64,
        orig_len: u32,
        data: &[u8],
        max_payload: usize,
        fec_group_id: u16,
        fec_data_count: u8,
        fec_parity_count: u8,
        mut on_packet: impl FnMut(&[u8]),
    ) {
        if max_payload == 0 {
            return;
        }
        let frag_count = if data.is_empty() {
            1usize
        } else {
            data.len().div_ceil(max_payload)
        };
        if frag_count > u16::MAX as usize {
            // Cannot represent more than 65535 fragments in the wire format.
            return;
        }
        let mut offset = 0usize;
        for i in 0..frag_count {
            let chunk_len = if i + 1 < frag_count {
                max_payload
            } else {
                data.len() - offset
            };
            let payload = if data.is_empty() {
                &[] as &[u8]
            } else {
                &data[offset..offset + chunk_len]
            };
            // build datagram into self.buf
            self.buf.clear();
            self.buf.extend_from_slice(common_header_bytes);
            // encode fragment header + payload directly into self.buf
            let before = self.buf.len();
            let need = VideoFragment::encoded_len(payload.len());
            self.buf.resize(before + need, 0);
            let vf = VideoFragment {
                stream_id,
                frame_id,
                pts_us,
                orig_len,
                frag_index: i as u16,
                frag_count: frag_count as u16,
                frag_offset: offset as u32,
                fec_group_id,
                fec_shard_index: i as u8,
                fec_data_count,
                fec_parity_count,
                data: payload,
            };
            // Buffer is sized exactly; encode cannot fail on size grounds.
            let _ = vf.encode(&mut self.buf[before..]);
            on_packet(&self.buf);
            offset += chunk_len;
        }
    }
}
