//! Frame types that flow through the pipelines:
//! [`CapturedFrame`] → encoder → [`EncodedFrame`] → decoder → [`DecodedFrame`],
//! plus [`AudioFrame`].

use bytes::Bytes;
use smallvec::SmallVec;

use crate::surface::NativeSurface;
use crate::types::{Codec, CursorUpdate, MoveRect, PixelFormat, Rect, Resolution};

/// A frame produced by a [`Capturer`](crate::Capturer).
///
/// `damage` lists the screen regions that changed since the previous frame.
/// It is empty when the whole frame is new (first frame after start) or when
/// the capturer does not compute damage; an empty list never means "nothing
/// changed" — a frame is only produced when something changed or on timeout.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    /// Presentation timestamp in microseconds from a monotonic clock. The clock
    /// origin is capturer-defined; only monotonicity and microsecond units are
    /// required, so values from different capturers are not comparable.
    pub pts_us: u64,
    /// Frame size in pixels.
    pub size: Resolution,
    /// Pixel format of `surface`.
    pub format: PixelFormat,
    /// Changed regions since the previous frame. Empty means "unknown / whole
    /// frame" (the capturer did not compute damage). An explicit rectangle
    /// covering the whole frame is also valid and makes `damaged_area()`
    /// return `Some(full_area)` instead of `None`.
    pub damage: SmallVec<[Rect; 4]>,
    /// Regions copied verbatim from the previous frame (e.g. DXGI
    /// `GetFrameMoveRects` for scrolling or window drags). Empty when the
    /// capturer does not report move rects.
    pub move_rects: SmallVec<[MoveRect; 4]>,
    /// The frame pixels.
    pub surface: NativeSurface,
    /// Cursor state at capture time, when the host sends the cursor separately.
    pub cursor: Option<CursorUpdate>,
}

impl CapturedFrame {
    /// Create a captured frame with no damage regions and no cursor.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{CapturedFrame, CpuFrame, NativeSurface, PixelFormat, Resolution};
    /// let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4));
    /// let f = CapturedFrame::new(1, Resolution::new(4, 4), PixelFormat::Bgra8, surface);
    /// assert!(f.damage.is_empty());
    /// ```
    #[inline]
    pub fn new(pts_us: u64, size: Resolution, format: PixelFormat, surface: NativeSurface) -> Self {
        CapturedFrame {
            pts_us,
            size,
            format,
            damage: SmallVec::new(),
            move_rects: SmallVec::new(),
            surface,
            cursor: None,
        }
    }

    /// Total damaged area in pixels; `None` when damage is unknown/whole frame.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{CapturedFrame, CpuFrame, NativeSurface, PixelFormat, Rect, Resolution};
    /// let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
    /// let mut f = CapturedFrame::new(1, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
    /// assert_eq!(f.damaged_area(), None);
    /// f.damage.push(Rect::new(0, 0, 2, 2));
    /// assert_eq!(f.damaged_area(), Some(4));
    /// ```
    #[inline]
    pub fn damaged_area(&self) -> Option<u64> {
        if self.damage.is_empty() {
            None
        } else if self.damage.len() == 1 {
            Some(self.damage[0].area())
        } else {
            Some(
                self.damage
                    .iter()
                    .map(|r| r.area())
                    .fold(0u64, u64::saturating_add),
            )
        }
    }
}

/// An encoded video frame produced by a [`VideoEncoder`](crate::VideoEncoder).
///
/// The payload format is codec specific; for H.264/HEVC the encoders emit
/// Annex-B with parameter sets included on every keyframe. `data` is a
/// reference-counted `Bytes`, so handing it to the packetizer is O(1). The
/// encoder reuses its output buffers; do not mutate `data`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EncodedFrame {
    /// Monotonic frame counter (starts at 0 per encoder). Only frames that
    /// produce output increment it; a call returning `None` does not consume
    /// an id.
    pub frame_id: u32,
    /// Presentation timestamp copied from the input frame, in microseconds.
    pub pts_us: u64,
    /// Codec of the payload.
    pub codec: Codec,
    /// True for a keyframe (IDR / IRAP), which decoders can start from.
    pub keyframe: bool,
    /// Encoded bytes (Annex-B for H.264/HEVC).
    pub data: Bytes,
}

impl EncodedFrame {
    /// Create an encoded frame.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{Codec, EncodedFrame};
    /// use bytes::Bytes;
    /// let e = EncodedFrame::new(0, 0, Codec::H264, true, Bytes::from_static(&[0, 0, 0, 1]));
    /// assert!(e.is_keyframe());
    /// ```
    #[inline]
    pub fn new(frame_id: u32, pts_us: u64, codec: Codec, keyframe: bool, data: Bytes) -> Self {
        EncodedFrame {
            frame_id,
            pts_us,
            codec,
            keyframe,
            data,
        }
    }

    /// True for a keyframe (same as the `keyframe` field).
    #[inline]
    pub fn is_keyframe(&self) -> bool {
        self.keyframe
    }

    /// Payload length in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// True when the payload is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// A decoded video frame produced by a [`VideoDecoder`](crate::VideoDecoder).
///
/// `surface` is a ready-to-present GPU handle (IOSurface / D3D11 texture /
/// DMA-BUF) for zero-copy display, or `Cpu` on the fallback path. The
/// presenter borrows it and clones the handle if it needs to keep it.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// Frame id when known (0 when unknown), e.g. copied from the transport.
    pub frame_id: u32,
    /// Presentation timestamp in microseconds from the host clock.
    pub pts_us: u64,
    /// Frame size in pixels.
    pub size: Resolution,
    /// Pixel format of `surface`.
    pub format: PixelFormat,
    /// Decoded pixels, ready to show.
    pub surface: NativeSurface,
}

impl DecodedFrame {
    /// Create a decoded frame.
    #[inline]
    pub fn new(
        frame_id: u32,
        pts_us: u64,
        size: Resolution,
        format: PixelFormat,
        surface: NativeSurface,
    ) -> Self {
        DecodedFrame {
            frame_id,
            pts_us,
            size,
            format,
            surface,
        }
    }
}

/// One chunk of PCM audio. SuperRemote uses 48 kHz stereo signed 16-bit
/// little-endian interleaved PCM (`data.len() == frames * channels * 2`).
/// 5 ms = 240 frames, 10 ms = 480 frames.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioFrame {
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Sample rate in Hz (48000).
    pub sample_rate: u32,
    /// Channel count (2 = stereo).
    pub channels: u8,
    /// Interleaved i16 little-endian samples.
    pub data: Bytes,
}

impl AudioFrame {
    /// Create an audio frame.
    #[inline]
    pub fn new(pts_us: u64, sample_rate: u32, channels: u8, data: Bytes) -> Self {
        AudioFrame {
            pts_us,
            sample_rate,
            channels,
            data,
        }
    }

    /// Number of sample frames (samples per channel) in this chunk.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::AudioFrame;
    /// use bytes::Bytes;
    /// let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 240 * 4]));
    /// assert_eq!(a.frames(), 240);
    /// ```
    #[inline]
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.data.len() / (self.channels as usize * 2)
        }
    }

    /// Duration of this chunk in microseconds.
    #[inline]
    pub fn duration_us(&self) -> u64 {
        if self.sample_rate == 0 {
            0
        } else {
            self.frames() as u64 * 1_000_000 / self.sample_rate as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::CpuFrame;

    #[test]
    fn captured_frame_damage() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
        let mut f = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
        assert_eq!(f.damaged_area(), None);
        f.damage.push(Rect::new(0, 0, 4, 4));
        f.damage.push(Rect::new(0, 0, 8, 2));
        assert_eq!(f.damaged_area(), Some(16 + 16));
    }

    #[test]
    fn encoded_frame_accessors() {
        let e = EncodedFrame::new(7, 42, Codec::H264, true, Bytes::from_static(&[0, 0, 0, 1]));
        assert!(e.is_keyframe());
        assert_eq!(e.len(), 4);
        assert!(!e.is_empty());
    }

    #[test]
    fn encoded_frame_is_empty() {
        let e = EncodedFrame::new(0, 0, Codec::H264, false, Bytes::new());
        assert!(e.is_empty());
        assert_eq!(e.len(), 0);
        assert!(!e.is_keyframe());
    }

    #[test]
    fn decoded_frame_new() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let d = DecodedFrame::new(7, 42, Resolution::new(2, 2), PixelFormat::Bgra8, surf);
        assert_eq!(d.frame_id, 7);
        assert_eq!(d.pts_us, 42);
        assert_eq!(d.size, Resolution::new(2, 2));
        assert_eq!(d.format, PixelFormat::Bgra8);
    }

    #[test]
    fn captured_frame_with_cursor() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let mut f = CapturedFrame::new(1, Resolution::new(2, 2), PixelFormat::Bgra8, surf);
        f.cursor = Some(CursorUpdate::position(1, 2, false));
        assert!(f.cursor.is_some());
        assert!(!f.cursor.as_ref().unwrap().visible);
    }

    #[test]
    fn audio_frame_zero_sample_rate() {
        let a = AudioFrame::new(0, 0, 2, Bytes::from(vec![0u8; 8]));
        assert_eq!(a.frames(), 2); // data.len / (channels*2)
        assert_eq!(a.duration_us(), 0);
    }

    #[test]
    fn audio_frame_counts() {
        // 5 ms at 48 kHz stereo = 240 frames = 960 bytes.
        let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 240 * 4]));
        assert_eq!(a.frames(), 240);
        assert_eq!(a.duration_us(), 5_000);
        let empty = AudioFrame::new(0, 0, 0, Bytes::new());
        assert_eq!(empty.frames(), 0);
        assert_eq!(empty.duration_us(), 0);
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use crate::surface::CpuFrame;
    use crate::types::CursorShape;

    #[test]
    fn captured_frame_damage_single_rect() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
        let mut f = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
        assert_eq!(f.damaged_area(), None);
        f.damage.push(Rect::new(0, 0, 4, 4));
        assert_eq!(f.damaged_area(), Some(16));
    }

    #[test]
    fn captured_frame_damage_multiple_rects() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
        let mut f = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
        f.damage.push(Rect::new(0, 0, 2, 8));
        f.damage.push(Rect::new(0, 0, 8, 2));
        // 16 + 16 = 32, but overlap? rects overlap at (0,0)-(2,2), but damaged_area uses saturating add so
        // this is 32 not the union area.
        assert_eq!(f.damaged_area(), Some(32));
    }

    #[test]
    fn captured_frame_damage_whole_frame() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
        let mut f = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
        f.damage.push(Rect::new(0, 0, 8, 8));
        assert_eq!(f.damaged_area(), Some(64));
    }

    #[test]
    fn captured_frame_damage_empty_returns_none() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8));
        let f = CapturedFrame::new(1000, Resolution::new(8, 8), PixelFormat::Bgra8, surface);
        assert_eq!(f.damaged_area(), None);
    }

    #[test]
    fn captured_frame_damage_u32_max() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 1, 1));
        let mut f = CapturedFrame::new(1000, Resolution::new(1, 1), PixelFormat::Bgra8, surface);
        f.damage.push(Rect::new(0, 0, u32::MAX, u32::MAX));
        // u32::MAX squared still fits in u64.
        assert_eq!(f.damaged_area(), Some((u32::MAX as u64).pow(2)));
    }

    #[test]
    fn captured_frame_with_cursor_position() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let mut f = CapturedFrame::new(1, Resolution::new(2, 2), PixelFormat::Bgra8, surface);
        f.cursor = Some(CursorUpdate::position(1, 2, false));
        assert!(f.cursor.is_some());
        assert!(!f.cursor.as_ref().unwrap().visible);
        assert_eq!(f.cursor.as_ref().unwrap().x, 1);
        assert_eq!(f.cursor.as_ref().unwrap().y, 2);
    }

    #[test]
    fn captured_frame_with_cursor_visible() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let mut f = CapturedFrame::new(1, Resolution::new(2, 2), PixelFormat::Bgra8, surface);
        f.cursor = Some(CursorUpdate::position(0, 0, true));
        assert!(f.cursor.is_some());
        assert!(f.cursor.as_ref().unwrap().visible);
    }

    #[test]
    fn captured_frame_with_cursor_shape() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let mut f = CapturedFrame::new(1, Resolution::new(2, 2), PixelFormat::Bgra8, surface);
        let shape = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 1,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        f.cursor = Some(CursorUpdate {
            shape: Some(shape),
            ..Default::default()
        });
        assert!(f.cursor.is_some());
        assert!(f.cursor.as_ref().unwrap().shape.is_some());
    }

    #[test]
    fn captured_frame_with_cursor_shape_invalid() {
        let surface = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let mut f = CapturedFrame::new(1, Resolution::new(2, 2), PixelFormat::Bgra8, surface);
        let bad_shape = CursorShape {
            width: 4,
            height: 4,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::from(vec![0u8; 32]),
        };
        assert!(!bad_shape.is_valid());
        let ok_shape = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 1,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        assert!(ok_shape.is_valid());
        f.cursor = Some(CursorUpdate {
            shape: Some(ok_shape),
            ..Default::default()
        });
        assert!(f.cursor.is_some());
    }

    #[test]
    fn encoded_frame_zero_frame_id() {
        let e = EncodedFrame::new(0, 0, Codec::H264, false, Bytes::new());
        assert_eq!(e.frame_id, 0);
        assert!(!e.is_keyframe());
        assert!(e.is_empty());
    }

    #[test]
    fn encoded_frame_non_keyframe_no_data() {
        let e = EncodedFrame::new(0, 42, Codec::H264, false, Bytes::from_static(&[0, 0, 0, 1]));
        assert!(!e.is_keyframe());
        assert_eq!(e.len(), 4);
    }

    #[test]
    fn encoded_frame_keyframe_with_empty_data() {
        let e = EncodedFrame::new(0, 0, Codec::H264, true, Bytes::new());
        assert!(e.is_keyframe());
        assert!(e.is_empty());
    }

    #[test]
    fn encoded_frame_len() {
        let e = EncodedFrame::new(5, 100, Codec::Av1, true, Bytes::from_static(&[0u8; 128]));
        assert_eq!(e.len(), 128);
    }

    #[test]
    fn decoded_frame_size() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 1920, 1080));
        let d = DecodedFrame::new(7, 42, Resolution::new(1920, 1080), PixelFormat::Bgra8, surf);
        assert_eq!(d.size, Resolution::new(1920, 1080));
        assert_eq!(d.format, PixelFormat::Bgra8);
    }

    #[test]
    fn decoded_frame_zero_size() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 0, 0));
        let d = DecodedFrame::new(0, 0, Resolution::new(0, 0), PixelFormat::Bgra8, surf);
        assert_eq!(d.size, Resolution::new(0, 0));
    }

    #[test]
    fn audio_frame_5ms_counts() {
        let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 240 * 4]));
        assert_eq!(a.frames(), 240);
        assert_eq!(a.duration_us(), 5_000);
    }

    #[test]
    fn audio_frame_10ms_counts() {
        let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 480 * 4]));
        assert_eq!(a.frames(), 480);
        assert_eq!(a.duration_us(), 10_000);
    }

    #[test]
    fn audio_frame_zero_sample_rate_counts() {
        let a = AudioFrame::new(0, 0, 2, Bytes::from(vec![0u8; 8]));
        assert_eq!(a.frames(), 2); // data.len / (channels * 2) = 8 / 4 = 2
        assert_eq!(a.duration_us(), 0);
    }

    #[test]
    fn audio_frame_zero_channels() {
        let a = AudioFrame::new(0, 48_000, 0, Bytes::from(vec![0u8; 0]));
        assert_eq!(a.frames(), 0);
    }

    #[test]
    fn audio_frame_sample_rate_44100() {
        let a = AudioFrame::new(0, 44_100, 1, Bytes::from(vec![0u8; 11025 * 2]));
        assert_eq!(a.frames(), 11025);
        assert_eq!(a.duration_us(), 1_000_000 * 11025 / 44_100);
    }

    #[test]
    fn audio_frame_samples_overflow() {
        // data len 1, channels 2 => frames = 1 / 4 = 0
        let a = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 1]));
        assert_eq!(a.frames(), 0);
    }

    #[test]
    fn audio_frame_duration_zero_sample_rate() {
        let a = AudioFrame::new(0, 0, 0, Bytes::new());
        assert_eq!(a.frames(), 0);
        assert_eq!(a.duration_us(), 0);
    }
}

// end extra_tests
