//! Small value types: codecs, pixel formats, rectangles, resolutions and
//! cursor updates.

/// Video codec identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Codec {
    /// H.264 / AVC. The safest default: supported by every hardware block.
    #[default]
    H264,
    /// H.265 / HEVC. Lower bitrate at equal quality; Main and Main10 profiles.
    Hevc,
    /// AV1. Best compression; hardware support is still rare.
    Av1,
}

impl Codec {
    /// Short lowercase name, stable for logs and config files.
    #[inline]
    pub fn as_str(&self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        }
    }

    /// Parse the names produced by [`Codec::as_str`]. Also accepts `h265`,
    /// `hevc`, `avc`, `h264` and `av1` in any letter case.
    ///
    /// Case-insensitive comparison is done without allocating (no temporary
    /// `String`), so this is safe to call on the hot path.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Codec;
    /// assert_eq!(Codec::parse("H265"), Some(Codec::Hevc));
    /// assert_eq!(Codec::parse("nope"), None);
    /// ```
    #[inline]
    pub fn parse(s: &str) -> Option<Codec> {
        if s.eq_ignore_ascii_case("h264")
            || s.eq_ignore_ascii_case("avc")
            || s.eq_ignore_ascii_case("h.264")
        {
            Some(Codec::H264)
        } else if s.eq_ignore_ascii_case("hevc")
            || s.eq_ignore_ascii_case("h265")
            || s.eq_ignore_ascii_case("h.265")
        {
            Some(Codec::Hevc)
        } else if s.eq_ignore_ascii_case("av1") {
            Some(Codec::Av1)
        } else {
            None
        }
    }

    /// The codec with this number, as in `codec as u8`.
    pub fn from_number(number: u8) -> Option<Codec> {
        [Codec::H264, Codec::Hevc, Codec::Av1]
            .into_iter()
            .find(|&c| c as u8 == number)
    }

    /// The next best one, for a device on which this one does not work.
    ///
    /// ```
    /// use sr_core::Codec;
    /// assert_eq!(Codec::Av1.simpler(), Some(Codec::Hevc));
    /// assert_eq!(Codec::Hevc.simpler(), Some(Codec::H264));
    /// assert_eq!(Codec::H264.simpler(), None);
    /// ```
    pub fn simpler(self) -> Option<Codec> {
        (self as u8).checked_sub(1).and_then(Codec::from_number)
    }

    /// Tell from a keyframe how it is encoded, if it is one of these. H.264
    /// and HEVC have start codes (Annex B) and begin with a parameter set or a
    /// delimiter, AV1 with a sequence header or a delimiter.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Codec;
    /// assert_eq!(Codec::of_keyframe(&[0, 0, 0, 1, 0x67, 0x64]), Some(Codec::H264));
    /// assert_eq!(Codec::of_keyframe(&[0, 0, 0, 1, 0x40, 0x01]), Some(Codec::Hevc));
    /// assert_eq!(Codec::of_keyframe(&[0x0A, 0x0B, 0]), Some(Codec::Av1));
    /// assert_eq!(Codec::of_keyframe(b"something else"), None);
    /// ```
    pub fn of_keyframe(data: &[u8]) -> Option<Codec> {
        match data {
            // VPS, SPS, PPS and delimiter: 32 to 35, on the lowest layer.
            [0, 0, 1, 0x40 | 0x42 | 0x44 | 0x46, 1, ..]
            | [0, 0, 0, 1, 0x40 | 0x42 | 0x44 | 0x46, 1, ..] => Some(Codec::Hevc),
            [0, 0, 1, ..] | [0, 0, 0, 1, ..] => Some(Codec::H264),
            // Type 1 or 2, whatever the flags for extension and size say.
            [first, ..] if matches!(first & 0xF9, 0x08 | 0x10) => Some(Codec::Av1),
            _ => None,
        }
    }
}

impl std::fmt::Display for Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How much data the video may take. Each level takes less than the one before it,
/// and shows less while something moves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// More detail in what moves.
    Quality,
    /// Detail and data in balance.
    #[default]
    Balanced,
    /// What moves is softer.
    Saving,
    /// For the road: half the pictures, and coarser ones.
    Ultra,
    /// As little as it takes to still see what is going on.
    Extreme,
}

impl Level {
    /// All of them, the best one first.
    pub const ALL: [Level; 5] = [
        Level::Quality,
        Level::Balanced,
        Level::Saving,
        Level::Ultra,
        Level::Extreme,
    ];

    /// Short lowercase name, stable for logs and config files.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Quality => "quality",
            Level::Balanced => "balanced",
            Level::Saving => "saving",
            Level::Ultra => "ultra",
            Level::Extreme => "extreme",
        }
    }

    /// The name that people read.
    pub fn title(self) -> &'static str {
        match self {
            Level::Quality => "Qualität",
            Level::Balanced => "Ausgewogen",
            Level::Saving => "Sparsam",
            Level::Ultra => "Ultrasparsam",
            Level::Extreme => "Extrem sparsam",
        }
    }

    /// The level that [`Level::as_str`] calls so.
    ///
    /// ```
    /// use sr_core::Level;
    /// assert_eq!(Level::parse("ultra"), Some(Level::Ultra));
    /// assert_eq!(Level::parse("nope"), None);
    /// ```
    pub fn parse(name: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.as_str() == name)
    }

    /// The level with this number, as in `level as u8`.
    pub fn from_number(number: u8) -> Option<Level> {
        Level::ALL.get(usize::from(number)).copied()
    }

    /// The next better one.
    ///
    /// ```
    /// use sr_core::Level;
    /// assert_eq!(Level::Extreme.better(), Some(Level::Ultra));
    /// assert_eq!(Level::Quality.better(), None);
    /// ```
    pub fn better(self) -> Option<Level> {
        (self as u8).checked_sub(1).and_then(Level::from_number)
    }
}

impl std::fmt::Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Pixel format of a frame surface or CPU buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PixelFormat {
    /// 8-bit 4:4:4 RGB, BGRA byte order (one plane, 4 bytes per pixel).
    #[default]
    Bgra8,
    /// 8-bit 4:2:0 semi-planar: plane 0 = Y (8 bit), plane 1 = interleaved UV (8 bit).
    Nv12,
    /// 10-bit 4:2:0 semi-planar: plane 0 = Y (16-bit LE, 10 bits used),
    /// plane 1 = interleaved UV (16-bit LE, 10 bits used).
    P010,
}

impl PixelFormat {
    /// Short lowercase name, stable for logs and config files.
    #[inline]
    pub fn as_str(&self) -> &'static str {
        match self {
            PixelFormat::Bgra8 => "bgra8",
            PixelFormat::Nv12 => "nv12",
            PixelFormat::P010 => "p010",
        }
    }

    /// Bytes per pixel for packed formats (BGRA). For planar formats this
    /// returns the number of bytes per chroma pair (2 for NV12, 4 for P010).
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::PixelFormat;
    /// assert_eq!(PixelFormat::Bgra8.bytes_per_pixel(), 4);
    /// assert_eq!(PixelFormat::Nv12.bytes_per_pixel(), 2);
    /// ```
    #[inline]
    pub fn bytes_per_pixel(&self) -> u32 {
        match self {
            PixelFormat::Bgra8 => 4,
            PixelFormat::Nv12 => 2,
            PixelFormat::P010 => 4,
        }
    }
}

/// Integer rectangle in pixels. `x`/`y` are the top-left corner; `width` and
/// `height` are in pixels. Rectangles may be partially outside the frame;
/// operations saturate instead of wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    /// Left edge in pixels.
    pub x: u32,
    /// Top edge in pixels.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Rect {
    /// Create a rectangle.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// Create a rectangle from two corners (inclusive/exclusive order is
    /// normalized).
    #[inline]
    pub fn from_points(x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        let (x, w) = if x1 >= x0 {
            (x0, x1 - x0)
        } else {
            (x1, x0 - x1)
        };
        let (y, h) = if y1 >= y0 {
            (y0, y1 - y0)
        } else {
            (y1, y0 - y1)
        };
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    /// True when the rectangle covers no pixels.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Number of pixels covered (saturating).
    #[inline]
    pub fn area(&self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }

    /// Exclusive right edge (saturating).
    #[inline]
    pub fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Exclusive bottom edge (saturating).
    #[inline]
    pub fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Intersection of two rectangles; empty when they do not overlap.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Rect;
    /// let a = Rect::new(0, 0, 10, 10);
    /// let b = Rect::new(5, 5, 10, 10);
    /// assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
    /// ```
    #[inline]
    pub fn intersect(&self, other: &Rect) -> Rect {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Rect::default()
        } else {
            Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            }
        }
    }

    /// Smallest rectangle that contains both.
    #[inline]
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }

    /// True when the two rectangles share at least one pixel.
    #[inline]
    pub fn intersects(&self, other: &Rect) -> bool {
        // Avoid building an intermediate Rect on the hot path.
        if self.width == 0 || self.height == 0 || other.width == 0 || other.height == 0 {
            return false;
        }
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Clip the rectangle to `bounds` (same as [`Rect::intersect`]); returns an
    /// empty rectangle when the two do not overlap.
    #[inline]
    pub fn clamp_to(&self, bounds: &Rect) -> Rect {
        self.intersect(bounds)
    }
}

/// A region copied verbatim from the previous frame (for example DXGI
/// `GetFrameMoveRects` during scrolling or window drags).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MoveRect {
    /// Source left edge in pixels.
    pub src_x: u32,
    /// Source top edge in pixels.
    pub src_y: u32,
    /// Destination left edge in pixels.
    pub dst_x: u32,
    /// Destination top edge in pixels.
    pub dst_y: u32,
    /// Copy width in pixels.
    pub width: u32,
    /// Copy height in pixels.
    pub height: u32,
}

impl MoveRect {
    /// Create a move rectangle.
    pub const fn new(
        src_x: u32,
        src_y: u32,
        dst_x: u32,
        dst_y: u32,
        width: u32,
        height: u32,
    ) -> Self {
        MoveRect {
            src_x,
            src_y,
            dst_x,
            dst_y,
            width,
            height,
        }
    }

    /// True when either dimension is zero or source equals destination.
    #[inline]
    pub const fn is_noop(&self) -> bool {
        self.width == 0
            || self.height == 0
            || (self.src_x == self.dst_x && self.src_y == self.dst_y)
    }

    /// Destination rectangle in pixels.
    #[inline]
    pub const fn dst_rect(&self) -> Rect {
        Rect::new(self.dst_x, self.dst_y, self.width, self.height)
    }
}

/// Frame size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Resolution {
    /// Create a resolution.
    pub const fn new(width: u32, height: u32) -> Self {
        Resolution { width, height }
    }

    /// Number of pixels.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Resolution;
    /// assert_eq!(Resolution::new(1920, 1080).pixels(), 1920 * 1080);
    /// ```
    #[inline]
    pub fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// True when either dimension is zero.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Round both dimensions down to even numbers (required by 4:2:0 codecs).
    #[inline]
    pub const fn even(&self) -> Self {
        Resolution {
            width: self.width & !1,
            height: self.height & !1,
        }
    }

    /// Scale both dimensions by `permille / 1000`, rounding down, then even.
    /// Used by adaptive resolution to pick a smaller stream size.
    #[inline]
    pub fn scale(&self, permille: u16) -> Self {
        let max = crate::CaptureConfig::MAX_DIMENSION;
        let w = ((self.width as u64 * permille as u64 / 1000).min(max as u64)) as u32;
        let h = ((self.height as u64 * permille as u64 / 1000).min(max as u64)) as u32;
        Resolution {
            width: (w & !1).min(max),
            height: (h & !1).min(max),
        }
    }

    /// Clamp both dimensions to at least `min_width` x `min_height`.
    #[inline]
    pub fn clamp_min(&self, min_width: u32, min_height: u32) -> Self {
        Resolution {
            width: self.width.max(min_width),
            height: self.height.max(min_height),
        }
    }
}

impl std::fmt::Display for Resolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Permission status for OS-gated capabilities (screen recording, input
/// injection, accessibility, microphone, ...). Shared across capture and input
/// crates so callers can react uniformly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PermissionStatus {
    /// The capability is available / granted.
    #[default]
    Granted,
    /// The capability is denied (user did not grant, or OS blocked it).
    Denied,
    /// The status could not be determined (platform does not expose it).
    Unknown,
}

/// How the cursor is delivered to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CursorMode {
    /// Cursor sprite and position travel as separate updates (default,
    /// recommended): video stays clean and a moving cursor costs no video
    /// encode.
    #[default]
    Separate,
    /// Do not send the cursor at all.
    Hidden,
    /// Cursor is composited into the captured pixels by the capturer.
    Embedded,
}

/// An RGBA cursor sprite, tightly packed top-to-bottom, 4 bytes per pixel
/// (`R, G, B, A`), with the hotspot in sprite pixels. Immutable and cheap to
/// clone (`bytes::Bytes` is reference counted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    /// Sprite width in pixels.
    pub width: u16,
    /// Sprite height in pixels.
    pub height: u16,
    /// Hotspot X in sprite pixels.
    pub hotspot_x: u16,
    /// Hotspot Y in sprite pixels.
    pub hotspot_y: u16,
    /// Tightly packed RGBA8888 pixels, `width * height * 4` bytes.
    pub rgba: bytes::Bytes,
}

impl CursorShape {
    /// Maximum cursor sprite dimension in pixels (guards against
    /// peer-driven allocations).
    pub const MAX_DIMENSION: u16 = 1024;

    /// Check that `rgba.len() == width * height * 4`, that the dimensions
    /// are within [`CursorShape::MAX_DIMENSION`], and that the hotspot lies
    /// inside the sprite.
    #[inline]
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return self.rgba.is_empty() && self.hotspot_x == 0 && self.hotspot_y == 0;
        }
        if self.width > Self::MAX_DIMENSION || self.height > Self::MAX_DIMENSION {
            return false;
        }
        if self.hotspot_x >= self.width || self.hotspot_y >= self.height {
            return false;
        }
        let expected = self.width as u64 * self.height as u64 * 4;
        self.rgba.len() as u64 == expected
    }
}

/// A cursor state change sent with a captured frame (or on its own).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CursorUpdate {
    /// Cursor hotspot X in normalized screen coordinates (`0..=65535`).
    pub x: u16,
    /// Cursor hotspot Y in normalized screen coordinates (`0..=65535`).
    pub y: u16,
    /// `false` when the cursor left the captured region or is hidden.
    pub visible: bool,
    /// New sprite, sent only when the shape changed.
    pub shape: Option<CursorShape>,
}

impl CursorUpdate {
    /// Position-only update (shape unchanged).
    pub fn position(x: u16, y: u16, visible: bool) -> Self {
        CursorUpdate {
            x,
            y,
            visible,
            shape: None,
        }
    }
}

/// Color primaries (the chromaticity of the red/green/blue primaries).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorPrimaries {
    /// ITU-R BT.709 / sRGB primaries (default for SDR content).
    #[default]
    Bt709,
    /// ITU-R BT.2020 primaries (wide color gamut, HDR).
    Bt2020,
    /// DCI-P3 primaries.
    DciP3,
    /// Display P3 primaries.
    DisplayP3,
}

/// Transfer function (opto-electronic transfer) of a video signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransferFunction {
    /// Conventional gamma 2.2 / BT.709 (SDR).
    #[default]
    Sdr,
    /// PQ (Perceptual Quantizer), used by HDR10 / HDR10+.
    Pq,
    /// HLG (Hybrid Log-Gamma), used by broadcast HDR.
    Hlg,
    /// Linear light (no transfer).
    Linear,
}

/// Matrix coefficients used to convert RGB <-> YCbCr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MatrixCoefficients {
    /// BT.709 / BT.601 (default for HD SDR).
    #[default]
    Bt709,
    /// BT.2020 non-constant luminance.
    Bt2020Ncl,
    /// BT.2020 constant luminance.
    Bt2020Cl,
    /// Identity (no conversion; RGB passthrough).
    Identity,
}

/// Whether luma/chroma use the full or limited (studio) range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorRange {
    /// Limited range (16-235 luma, 16-240 chroma) — default for video.
    #[default]
    Limited,
    /// Full range (0-255) — used by screen capture / PC content.
    Full,
}

/// Color information carried by a stream or frame.
///
/// Defaults to BT.709 SDR limited range, matching the existing SDR default.
/// Set `transfer` to [`TransferFunction::Pq`] or [`TransferFunction::Hlg`] and
/// `primaries` to [`ColorPrimaries::Bt2020`] for HDR10 / HLG streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ColorInfo {
    /// Color primaries.
    pub primaries: ColorPrimaries,
    /// Transfer function.
    pub transfer: TransferFunction,
    /// Matrix coefficients.
    pub matrix: MatrixCoefficients,
    /// Color range.
    pub range: ColorRange,
}

impl ColorInfo {
    /// Standard SDR color info (BT.709, gamma, limited range).
    pub const SDR: Self = ColorInfo {
        primaries: ColorPrimaries::Bt709,
        transfer: TransferFunction::Sdr,
        matrix: MatrixCoefficients::Bt709,
        range: ColorRange::Limited,
    };

    /// HDR10 color info (BT.2020, PQ, limited range).
    pub const HDR10: Self = ColorInfo {
        primaries: ColorPrimaries::Bt2020,
        transfer: TransferFunction::Pq,
        matrix: MatrixCoefficients::Bt2020Ncl,
        range: ColorRange::Limited,
    };

    /// HLG HDR color info (BT.2020, HLG, limited range).
    pub const HLG: Self = ColorInfo {
        primaries: ColorPrimaries::Bt2020,
        transfer: TransferFunction::Hlg,
        matrix: MatrixCoefficients::Bt2020Ncl,
        range: ColorRange::Limited,
    };

    /// True when the transfer function is an HDR one (PQ or HLG).
    #[inline]
    pub const fn is_hdr(&self) -> bool {
        matches!(self.transfer, TransferFunction::Pq | TransferFunction::Hlg)
    }

    /// True when the range is full (PC/screen content).
    #[inline]
    pub const fn is_full_range(&self) -> bool {
        matches!(self.range, ColorRange::Full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_roundtrip() {
        for c in [Codec::H264, Codec::Hevc, Codec::Av1] {
            assert_eq!(Codec::parse(c.as_str()), Some(c));
        }
        assert_eq!(Codec::parse("H265"), Some(Codec::Hevc));
        assert_eq!(Codec::parse("VP9"), None);
        assert_eq!(Codec::H264.to_string(), "h264");
        for c in [Codec::H264, Codec::Hevc, Codec::Av1] {
            assert_eq!(Codec::from_number(c as u8), Some(c));
        }
        assert_eq!(Codec::from_number(3), None);
    }

    #[test]
    fn each_level_takes_less_than_the_one_before() {
        for (number, level) in Level::ALL.into_iter().enumerate() {
            assert_eq!(level as usize, number);
            assert_eq!(Level::from_number(number as u8), Some(level));
            assert_eq!(Level::parse(level.as_str()), Some(level));
        }
        assert_eq!(Level::from_number(5), None);
        assert_eq!(Level::Saving.better(), Some(Level::Balanced));
        // The one that takes less wins.
        assert_eq!(Level::Quality.max(Level::Ultra), Level::Ultra);
    }

    #[test]
    fn a_keyframe_shows_its_codec() {
        let of = |nal: &[u8]| Codec::of_keyframe(&[&[0, 0, 0, 1], nal].concat());
        // SPS of several profiles, delimiter, IDR picture.
        for nal in [
            [0x67, 0x64],
            [0x27, 0x42],
            [0x47, 1],
            [0x09, 0xF0],
            [0x65, 0x88],
        ] {
            assert_eq!(of(&nal), Some(Codec::H264), "{nal:x?}");
        }
        for nal in [[0x40, 1], [0x42, 1], [0x46, 1]] {
            assert_eq!(of(&nal), Some(Codec::Hevc), "{nal:x?}");
        }
        assert_eq!(Codec::of_keyframe(&[0, 0, 1, 0x40, 1]), Some(Codec::Hevc));
        // Sequence header, temporal delimiter.
        assert_eq!(Codec::of_keyframe(&[0x0A, 0x0F, 2]), Some(Codec::Av1));
        assert_eq!(Codec::of_keyframe(&[0x12, 0, 0x0A]), Some(Codec::Av1));
        for unknown in [&[][..], &[0], &[0, 0, 0], &[0x32, 1], &[0xFF; 8]] {
            assert_eq!(Codec::of_keyframe(unknown), None);
        }
    }

    #[test]
    fn rect_basics() {
        let r = Rect::new(10, 20, 30, 40);
        assert_eq!(r.right(), 40);
        assert_eq!(r.bottom(), 60);
        assert_eq!(r.area(), 1200);
        assert!(!r.is_empty());
        assert!(Rect::new(0, 0, 0, 5).is_empty());
    }

    #[test]
    fn rect_intersect_and_union() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert!(a.intersects(&b));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        let c = Rect::new(20, 20, 5, 5);
        assert!(!a.intersects(&c));
        assert!(a.intersect(&c).is_empty());
        assert_eq!(a.union(&c), Rect::new(0, 0, 25, 25));
    }

    #[test]
    fn rect_saturates_and_handles_empty_union() {
        let big = Rect::new(u32::MAX - 1, u32::MAX - 1, 10, 10);
        assert_eq!(big.right(), u32::MAX);
        let e = Rect::default();
        assert_eq!(e.union(&Rect::new(1, 2, 3, 4)), Rect::new(1, 2, 3, 4));
        assert_eq!(Rect::from_points(9, 9, 4, 2), Rect::new(4, 2, 5, 7));
    }

    #[test]
    fn resolution_and_cursor_shape() {
        let res = Resolution::new(1920, 1080);
        assert_eq!(res.to_string(), "1920x1080");
        assert_eq!(res.pixels(), 1920 * 1080);
        let shape = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        assert!(shape.is_valid());
        let short = CursorShape {
            rgba: bytes::Bytes::from(vec![0u8; 15]),
            ..shape
        };
        assert!(!short.is_valid());
        let empty = CursorShape {
            width: u16::MAX,
            height: u16::MAX,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::new(),
        };
        assert!(!empty.is_valid());
    }

    #[test]
    fn rect_extremes_do_not_panic() {
        let big = Rect::new(u32::MAX, u32::MAX, u32::MAX, u32::MAX);
        assert_eq!(big.right(), u32::MAX);
        assert_eq!(big.bottom(), u32::MAX);
        assert!(big.intersect(&Rect::new(0, 0, 1, 1)).is_empty());
        assert!(!big.intersects(&Rect::new(0, 0, 1, 1)));
        assert_eq!(big.area(), (u32::MAX as u64).pow(2));
        let u = big.union(&Rect::new(0, 0, 1, 1));
        assert_eq!(u.x, 0);
        assert_eq!(u.y, 0);
    }

    #[test]
    fn rect_clamp_and_zero_area() {
        let bounds = Rect::new(0, 0, 100, 50);
        assert_eq!(
            Rect::new(90, 40, 20, 20).clamp_to(&bounds),
            Rect::new(90, 40, 10, 10)
        );
        assert_eq!(Rect::new(200, 200, 5, 5).clamp_to(&bounds), Rect::default());
        assert_eq!(Rect::new(5, 5, 0, 0).area(), 0);
        let point = Rect::from_points(3, 3, 3, 3);
        assert!(point.is_empty());
        assert_eq!((point.x, point.y, point.width, point.height), (3, 3, 0, 0));
        assert!(!Rect::new(0, 0, 0, 10).intersects(&bounds));
    }

    #[test]
    fn pixel_format_names_and_bpp() {
        assert_eq!(PixelFormat::Bgra8.as_str(), "bgra8");
        assert_eq!(PixelFormat::Nv12.as_str(), "nv12");
        assert_eq!(PixelFormat::P010.as_str(), "p010");
        assert_eq!(PixelFormat::Bgra8.bytes_per_pixel(), 4);
        assert_eq!(PixelFormat::Nv12.bytes_per_pixel(), 2);
        assert_eq!(PixelFormat::P010.bytes_per_pixel(), 4);
    }

    #[test]
    fn cursor_update_position() {
        let u = CursorUpdate::position(10, 20, true);
        assert_eq!(u.x, 10);
        assert_eq!(u.y, 20);
        assert!(u.visible);
        assert!(u.shape.is_none());
    }

    #[test]
    fn rect_from_native_surface_roundtrip() {
        // Rect::union with both empty returns other (empty).
        assert_eq!(Rect::default().union(&Rect::default()), Rect::default());
    }

    #[test]
    fn adversarial_codec_parse() {
        let big = "a".repeat(100_000);
        assert!(Codec::parse(&big).is_none());
        for s in ["", "H264\0", "H2 64"] {
            let _ = Codec::parse(s);
        }
    }

    #[test]
    fn adversarial_cursor_shape_rejects_oversized() {
        let huge = CursorShape {
            width: u16::MAX,
            height: u16::MAX,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::new(),
        };
        assert!(!huge.is_valid());
        // hotspot out of bounds rejected
        let bad_hotspot = CursorShape {
            width: 4,
            height: 4,
            hotspot_x: 4,
            hotspot_y: 0,
            rgba: bytes::Bytes::from(vec![0u8; 64]),
        };
        assert!(!bad_hotspot.is_valid());
        // valid small shape still accepted
        let ok = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 1,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        assert!(ok.is_valid());
    }

    #[test]
    fn color_info_defaults_and_hdr() {
        let c = ColorInfo::default();
        assert_eq!(c, ColorInfo::SDR);
        assert!(!c.is_hdr());
        assert!(!c.is_full_range());
        assert!(ColorInfo::HDR10.is_hdr());
        assert!(ColorInfo::HLG.is_hdr());
        assert_eq!(ColorInfo::SDR.primaries, ColorPrimaries::Bt709);
        assert_eq!(ColorInfo::HDR10.primaries, ColorPrimaries::Bt2020);
    }

    #[test]
    fn color_info_const_and_equality() {
        let a = ColorInfo::HDR10;
        let b = ColorInfo {
            primaries: ColorPrimaries::Bt2020,
            transfer: TransferFunction::Pq,
            matrix: MatrixCoefficients::Bt2020Ncl,
            range: ColorRange::Limited,
        };
        assert_eq!(a, b);
        let full = ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::SDR
        };
        assert!(full.is_full_range());
        assert!(!full.is_hdr());
    }

    #[test]
    fn adversarial_resolution_scale_no_overflow() {
        let r = Resolution::new(u32::MAX, u32::MAX);
        let s = r.scale(u16::MAX);
        assert!(s.width <= crate::CaptureConfig::MAX_DIMENSION);
        assert!(s.height <= crate::CaptureConfig::MAX_DIMENSION);
        // even dimensions preserved
        assert!(s.width.is_multiple_of(2) || s.width == 0);
    }

    #[test]
    fn resolution_adaptive_helpers() {
        let r = Resolution::new(1920, 1080);
        assert_eq!(r.even(), r);
        assert_eq!(
            Resolution::new(1921, 1081).even(),
            Resolution::new(1920, 1080)
        );
        assert_eq!(r.scale(500), Resolution::new(960, 540));
        assert_eq!(r.scale(1000), r);
        assert_eq!(
            Resolution::new(10, 10).clamp_min(64, 64),
            Resolution::new(64, 64)
        );
    }

    #[test]
    fn permission_status_variants() {
        assert_eq!(PermissionStatus::default(), PermissionStatus::Granted);
        assert_ne!(PermissionStatus::Granted, PermissionStatus::Denied);
        assert_ne!(PermissionStatus::Denied, PermissionStatus::Unknown);
        // Copy + Clone
        let a = PermissionStatus::Unknown;
        let b = a;
        assert_eq!(a, b);
        // Debug non-empty
        assert!(!format!("{:?}", PermissionStatus::Granted).is_empty());
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn codec_as_str_all() {
        assert_eq!(Codec::H264.as_str(), "h264");
        assert_eq!(Codec::Hevc.as_str(), "hevc");
        assert_eq!(Codec::Av1.as_str(), "av1");
    }

    #[test]
    fn codec_display_all() {
        assert_eq!(format!("{}", Codec::H264), "h264");
        assert_eq!(format!("{}", Codec::Hevc), "hevc");
        assert_eq!(format!("{}", Codec::Av1), "av1");
    }

    #[test]
    fn codec_parse_aliases_and_case() {
        assert_eq!(Codec::parse("AVC"), Some(Codec::H264));
        assert_eq!(Codec::parse("h.264"), Some(Codec::H264));
        assert_eq!(Codec::parse("H.265"), Some(Codec::Hevc));
        assert_eq!(Codec::parse("h265"), Some(Codec::Hevc));
        assert_eq!(Codec::parse("HeVc"), Some(Codec::Hevc));
        assert_eq!(Codec::parse("av1"), Some(Codec::Av1));
        assert_eq!(Codec::parse("AV1"), Some(Codec::Av1));
        assert_eq!(Codec::parse(""), None);
        assert_eq!(Codec::parse("vp9"), None);
        assert_eq!(Codec::parse("h266"), None);
    }

    #[test]
    fn codec_default_is_h264() {
        assert_eq!(Codec::default(), Codec::H264);
    }

    #[test]
    fn pixel_format_as_str_all() {
        assert_eq!(PixelFormat::Bgra8.as_str(), "bgra8");
        assert_eq!(PixelFormat::Nv12.as_str(), "nv12");
        assert_eq!(PixelFormat::P010.as_str(), "p010");
    }

    #[test]
    fn pixel_format_default_is_bgra8() {
        assert_eq!(PixelFormat::default(), PixelFormat::Bgra8);
    }

    #[test]
    fn pixel_format_bytes_per_pixel_all() {
        assert_eq!(PixelFormat::Bgra8.bytes_per_pixel(), 4);
        assert_eq!(PixelFormat::Nv12.bytes_per_pixel(), 2);
        assert_eq!(PixelFormat::P010.bytes_per_pixel(), 4);
    }

    #[test]
    fn rect_default_is_empty() {
        let r = Rect::default();
        assert!(r.is_empty());
        assert_eq!(r.area(), 0);
        assert_eq!(r.right(), 0);
        assert_eq!(r.bottom(), 0);
    }

    #[test]
    fn rect_const_new() {
        const R: Rect = Rect::new(1, 2, 3, 4);
        assert_eq!(R.x, 1);
        assert_eq!(R.width, 3);
    }

    #[test]
    fn rect_is_empty_variants() {
        assert!(Rect::new(0, 0, 0, 5).is_empty());
        assert!(Rect::new(0, 0, 5, 0).is_empty());
        assert!(Rect::new(0, 0, 0, 0).is_empty());
        assert!(!Rect::new(1, 1, 1, 1).is_empty());
    }

    #[test]
    fn rect_intersects_edge_touching() {
        // Adjacent (touching at edge) rectangles do NOT share a pixel.
        let a = Rect::new(0, 0, 5, 5);
        let b = Rect::new(5, 0, 5, 5);
        assert!(!a.intersects(&b));
        let c = Rect::new(0, 5, 5, 5);
        assert!(!a.intersects(&c));
    }

    #[test]
    fn rect_intersect_empty_results() {
        let a = Rect::new(0, 0, 5, 5);
        let e = Rect::default();
        assert!(a.intersect(&e).is_empty());
        assert!(e.intersect(&a).is_empty());
        assert!(e.intersect(&e).is_empty());
    }

    #[test]
    fn rect_union_empty_both() {
        assert_eq!(Rect::default().union(&Rect::default()), Rect::default());
    }

    #[test]
    fn rect_union_one_empty() {
        let a = Rect::new(1, 2, 3, 4);
        let e = Rect::default();
        assert_eq!(a.union(&e), a);
        assert_eq!(e.union(&a), a);
    }

    #[test]
    fn rect_from_points_equal() {
        let p = Rect::from_points(5, 5, 5, 5);
        assert!(p.is_empty());
        assert_eq!(p.x, 5);
        assert_eq!(p.y, 5);
    }

    #[test]
    fn rect_from_points_reversed_both() {
        assert_eq!(Rect::from_points(9, 9, 1, 1), Rect::new(1, 1, 8, 8));
    }

    #[test]
    fn rect_clamp_to_no_overlap() {
        let bounds = Rect::new(0, 0, 10, 10);
        assert_eq!(Rect::new(20, 20, 5, 5).clamp_to(&bounds), Rect::default());
    }

    #[test]
    fn rect_clamp_to_full_inside() {
        let bounds = Rect::new(0, 0, 100, 100);
        let r = Rect::new(10, 10, 5, 5);
        assert_eq!(r.clamp_to(&bounds), r);
    }

    #[test]
    fn resolution_default_zero() {
        let r = Resolution::default();
        assert_eq!(r.width, 0);
        assert_eq!(r.height, 0);
        assert!(r.is_empty());
        assert_eq!(r.pixels(), 0);
    }

    #[test]
    fn resolution_const_new() {
        const R: Resolution = Resolution::new(640, 480);
        assert_eq!(R.width, 640);
    }

    #[test]
    fn resolution_is_empty_variants() {
        assert!(Resolution::new(0, 100).is_empty());
        assert!(Resolution::new(100, 0).is_empty());
        assert!(Resolution::new(0, 0).is_empty());
        assert!(!Resolution::new(1, 1).is_empty());
    }

    #[test]
    fn resolution_display() {
        assert_eq!(Resolution::new(1920, 1080).to_string(), "1920x1080");
        assert_eq!(Resolution::new(0, 0).to_string(), "0x0");
    }

    #[test]
    fn resolution_even_zero() {
        assert_eq!(Resolution::new(0, 0).even(), Resolution::new(0, 0));
        assert_eq!(Resolution::new(1, 1).even(), Resolution::new(0, 0));
    }

    #[test]
    fn resolution_scale_zero_permille() {
        let r = Resolution::new(1920, 1080);
        assert_eq!(r.scale(0), Resolution::new(0, 0));
    }

    #[test]
    fn resolution_scale_one() {
        let r = Resolution::new(1920, 1080);
        // permille=1 => 0.1% rounds down to 1x1 then even -> 0x0
        let s = r.scale(1);
        assert!(s.width <= 2);
        assert!(s.height <= 2);
    }

    #[test]
    fn resolution_clamp_min_no_change() {
        let r = Resolution::new(1920, 1080);
        assert_eq!(r.clamp_min(64, 64), r);
    }

    #[test]
    fn cursor_shape_zero_dim_empty_rgba_valid() {
        let c = CursorShape {
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::new(),
        };
        assert!(c.is_valid());
    }

    #[test]
    fn cursor_shape_zero_dim_nonempty_invalid() {
        let c = CursorShape {
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::from(vec![0u8; 4]),
        };
        assert!(!c.is_valid());
    }

    #[test]
    fn cursor_shape_hotspot_boundary() {
        // hotspot at (width-1, height-1) is valid
        let c = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 1,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        assert!(c.is_valid());
        // hotspot at width (out of bounds) invalid
        let c2 = CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 2,
            hotspot_y: 0,
            rgba: bytes::Bytes::from(vec![0u8; 16]),
        };
        assert!(!c2.is_valid());
    }

    #[test]
    fn cursor_shape_max_dim() {
        let c = CursorShape {
            width: CursorShape::MAX_DIMENSION,
            height: CursorShape::MAX_DIMENSION,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: bytes::Bytes::new(),
        };
        // rgba length mismatch (expected huge) -> invalid
        assert!(!c.is_valid());
    }

    #[test]
    fn cursor_update_position_fields() {
        let u = CursorUpdate::position(0, 65535, false);
        assert_eq!(u.x, 0);
        assert_eq!(u.y, 65535);
        assert!(!u.visible);
        assert!(u.shape.is_none());
    }

    #[test]
    fn color_info_all_transfer_hdr() {
        assert!(!ColorInfo {
            transfer: TransferFunction::Sdr,
            ..ColorInfo::SDR
        }
        .is_hdr());
        assert!(ColorInfo {
            transfer: TransferFunction::Pq,
            ..ColorInfo::SDR
        }
        .is_hdr());
        assert!(ColorInfo {
            transfer: TransferFunction::Hlg,
            ..ColorInfo::SDR
        }
        .is_hdr());
        assert!(!ColorInfo {
            transfer: TransferFunction::Linear,
            ..ColorInfo::SDR
        }
        .is_hdr());
    }

    #[test]
    fn color_info_full_range_all() {
        assert!(!ColorInfo {
            range: ColorRange::Limited,
            ..ColorInfo::SDR
        }
        .is_full_range());
        assert!(ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::SDR
        }
        .is_full_range());
    }

    #[test]
    fn color_info_constants() {
        assert_eq!(ColorInfo::SDR, ColorInfo::default());
        assert!(ColorInfo::HDR10.is_hdr());
        assert!(ColorInfo::HLG.is_hdr());
        assert_eq!(ColorInfo::HDR10.range, ColorRange::Limited);
    }

    #[test]
    fn color_primaries_variants_distinct() {
        assert_ne!(ColorPrimaries::Bt709, ColorPrimaries::Bt2020);
        assert_ne!(ColorPrimaries::DciP3, ColorPrimaries::DisplayP3);
    }

    #[test]
    fn transfer_function_default_sdr() {
        assert_eq!(TransferFunction::default(), TransferFunction::Sdr);
    }

    #[test]
    fn matrix_coefficients_default_bt709() {
        assert_eq!(MatrixCoefficients::default(), MatrixCoefficients::Bt709);
    }

    #[test]
    fn color_range_default_limited() {
        assert_eq!(ColorRange::default(), ColorRange::Limited);
    }

    #[test]
    fn color_info_hash_eq() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(ColorInfo::SDR);
        set.insert(ColorInfo::HDR10);
        assert_eq!(set.len(), 2);
        assert!(set.contains(&ColorInfo::SDR));
    }

    #[test]
    fn permission_status_all_variants() {
        let variants = [
            PermissionStatus::Granted,
            PermissionStatus::Denied,
            PermissionStatus::Unknown,
        ];
        for v in variants {
            let _ = format!("{:?}", v);
        }
        // Default is Granted
        assert_eq!(PermissionStatus::default(), PermissionStatus::Granted);
    }

    #[test]
    fn codec_hash_eq() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(Codec::H264);
        set.insert(Codec::H264);
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn rect_hash_eq() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(Rect::new(1, 2, 3, 4));
        set.insert(Rect::new(1, 2, 3, 4));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn resolution_hash_eq() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(Resolution::new(1920, 1080));
        set.insert(Resolution::new(1920, 1080));
        assert_eq!(set.len(), 1);
    }
}
