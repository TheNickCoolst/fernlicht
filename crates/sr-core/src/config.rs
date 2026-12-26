//! Configuration structs (input to `start` / `configure`) and capability
//! structs (output of `caps`) for every trait in the contract.

use crate::types::{Codec, CursorMode, PixelFormat, Rect};

/// Default video frame rate.
pub const DEFAULT_FPS: u32 = 60;
/// Default video bitrate in kbit/s for 1080p60.
pub const DEFAULT_BITRATE_KBPS: u32 = 12_000;
/// Default keyframe interval: keyframes are sent on demand; this is only a
/// safety net for recovery.
pub const DEFAULT_KEYFRAME_INTERVAL_MS: u32 = 2_000;
/// Audio sample rate used everywhere (Hz).
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Audio channel count used everywhere (stereo).
pub const AUDIO_CHANNELS: u8 = 2;

/// Configuration for a [`Capturer`](crate::Capturer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    /// Platform display identifier; `None` = primary display.
    pub display_id: Option<u32>,
    /// Region of the display to capture, in display pixels; `None` = whole
    /// display.
    pub region: Option<Rect>,
    /// Output width in pixels (capturers may scale to this size).
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Target frames per second (upper bound; damage-driven capture sends
    /// fewer frames when nothing changes).
    pub fps: u32,
    /// How the cursor is delivered.
    pub cursor: CursorMode,
    /// Also capture system audio (the capturer is allowed to ignore this; the
    /// audio pipeline may be separate).
    pub audio: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        CaptureConfig {
            display_id: None,
            region: None,
            width: 1920,
            height: 1080,
            fps: DEFAULT_FPS,
            cursor: CursorMode::Separate,
            audio: false,
        }
    }
}

impl CaptureConfig {
    /// Maximum accepted pixel dimension for any config (guards against
    /// peer-driven allocations).
    pub const MAX_DIMENSION: u32 = 16384;

    /// Create a capture config with the given output size and defaults for
    /// everything else.
    pub fn new(width: u32, height: u32) -> Self {
        CaptureConfig {
            width,
            height,
            ..Default::default()
        }
    }

    /// Validate the capture config.
    ///
    /// `width` and `height` may be `0`, which means "use the display's native
    /// size" (capturers fill it in at `start()`). A non-zero size must be a
    /// concrete pixel size. `fps` must be non-zero. Capture may deliver odd
    /// sizes; an encoder that needs even dimensions for 4:2:0 is responsible
    /// for scaling or rejecting them in its own
    /// [`EncoderConfig::validate`](EncoderConfig::validate).
    /// Validate the capture config.
    #[inline]
    pub fn validate(&self) -> crate::Result<()> {
        if self.fps == 0 {
            return Err(crate::Error::invalid_argument(
                "capture fps must be non-zero",
            ));
        }
        if self.fps > 1000 {
            return Err(crate::Error::invalid_argument(
                "capture fps exceeds maximum",
            ));
        }
        if self.width != 0 && self.width > Self::MAX_DIMENSION {
            return Err(crate::Error::invalid_argument(
                "capture width exceeds maximum",
            ));
        }
        if self.height != 0 && self.height > Self::MAX_DIMENSION {
            return Err(crate::Error::invalid_argument(
                "capture height exceeds maximum",
            ));
        }
        Ok(())
    }

    /// Resolve a capture size where `0` means "use the display's native size".
    ///
    /// Returns `display` when `self.width`/`self.height` is zero, otherwise
    /// returns the configured size. Useful for capturers and tests to avoid
    /// reinventing the fallback.
    #[inline]
    pub fn resolved_size(&self, display: crate::Resolution) -> crate::Resolution {
        crate::Resolution::new(
            if self.width == 0 {
                display.width
            } else {
                self.width
            },
            if self.height == 0 {
                display.height
            } else {
                self.height
            },
        )
    }
}

/// Configuration for a [`VideoEncoder`](crate::VideoEncoder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderConfig {
    /// Codec to encode with.
    pub codec: Codec,
    /// Input/output width in pixels (even number).
    pub width: u32,
    /// Input/output height in pixels (even number).
    pub height: u32,
    /// Target frame rate (used for rate control; adaptive fps may lower it).
    pub fps: u32,
    /// Target average bitrate in kbit/s.
    pub bitrate_kbps: u32,
    /// Low-latency mode: no B-frames, no lookahead, one-in-one-out encode.
    pub low_latency: bool,
    /// Safety-net keyframe interval in milliseconds; real keyframes are
    /// requested on demand with `force_keyframe`.
    pub keyframe_interval_ms: u32,
    /// Pixel format of the input surfaces the encoder receives.
    pub pixel_format: PixelFormat,
    /// Request periodic intra-refresh instead of full keyframes where the
    /// codec/hardware supports it (reduces burst size).
    pub intra_refresh: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        EncoderConfig {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            fps: DEFAULT_FPS,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            low_latency: true,
            keyframe_interval_ms: DEFAULT_KEYFRAME_INTERVAL_MS,
            pixel_format: PixelFormat::Nv12,
            intra_refresh: false,
        }
    }
}

impl EncoderConfig {
    /// Create an encoder config for `codec` at `width`x`height`, `fps`,
    /// `bitrate_kbps`, with low-latency on.
    pub fn new(codec: Codec, width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Self {
        EncoderConfig {
            codec,
            width,
            height,
            fps,
            bitrate_kbps,
            ..Default::default()
        }
    }

    /// Validate dimensions, fps and bitrate.
    #[inline]
    pub fn validate(&self) -> crate::Result<()> {
        if self.width == 0
            || self.height == 0
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err(crate::Error::invalid_argument(
                "encoder width/height must be non-zero and even",
            ));
        }
        if self.fps == 0 {
            return Err(crate::Error::invalid_argument(
                "encoder fps must be non-zero",
            ));
        }
        if self.fps > 1000 {
            return Err(crate::Error::invalid_argument(
                "encoder fps exceeds maximum",
            ));
        }
        if self.bitrate_kbps > 1_000_000 {
            return Err(crate::Error::invalid_argument(
                "encoder bitrate exceeds maximum",
            ));
        }
        if self.bitrate_kbps == 0 {
            return Err(crate::Error::invalid_argument(
                "encoder bitrate must be non-zero",
            ));
        }
        if self.width > CaptureConfig::MAX_DIMENSION || self.height > CaptureConfig::MAX_DIMENSION {
            return Err(crate::Error::invalid_argument(
                "encoder dimensions exceed maximum",
            ));
        }
        Ok(())
    }
}

/// Configuration for a [`VideoDecoder`](crate::VideoDecoder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Codec of the incoming stream.
    pub codec: Codec,
    /// Stream width in pixels (hint; may be changed by the decoder on SPS).
    pub width: u32,
    /// Stream height in pixels (hint).
    pub height: u32,
    /// Stream frame rate in frames per second (hint).
    pub fps: u32,
    /// Pixel format requested for the decoded output when the decoder can
    /// choose (hardware decoders usually output their native format).
    pub pixel_format: PixelFormat,
}

impl Default for DecoderConfig {
    fn default() -> Self {
        DecoderConfig {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            fps: DEFAULT_FPS,
            pixel_format: PixelFormat::Bgra8,
        }
    }
}

impl DecoderConfig {
    /// Create a decoder config for `codec` at `width`x`height`, `fps`.
    pub fn new(codec: Codec, width: u32, height: u32, fps: u32) -> Self {
        DecoderConfig {
            codec,
            width,
            height,
            fps,
            ..Default::default()
        }
    }

    /// Validate dimensions and fps.
    #[inline]
    pub fn validate(&self) -> crate::Result<()> {
        if self.width != 0 && (self.width > CaptureConfig::MAX_DIMENSION) {
            return Err(crate::Error::invalid_argument(
                "decoder width exceeds maximum",
            ));
        }
        if self.height != 0 && (self.height > CaptureConfig::MAX_DIMENSION) {
            return Err(crate::Error::invalid_argument(
                "decoder height exceeds maximum",
            ));
        }
        if self.fps > 1000 {
            return Err(crate::Error::invalid_argument(
                "decoder fps exceeds maximum",
            ));
        }
        Ok(())
    }
}

/// Configuration for [`AudioCapturer`](crate::AudioCapturer) and
/// [`AudioPlayer`](crate::AudioPlayer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioConfig {
    /// Sample rate in Hz (48000).
    pub sample_rate: u32,
    /// Channel count (2).
    pub channels: u8,
    /// Duration of one audio chunk in milliseconds (5 or 10).
    pub frame_ms: u8,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: AUDIO_CHANNELS,
            frame_ms: 10,
        }
    }
}

impl AudioConfig {
    /// Validate the sample rate, channel count and chunk duration.
    ///
    /// SuperRemote streams 48 kHz stereo in 5 or 10 ms chunks. Other non-zero
    /// rates and channel counts are accepted for tests and future codecs, but
    /// `frame_ms` must be in `1..=100`.
    #[inline]
    pub fn validate(&self) -> crate::Result<()> {
        if self.sample_rate == 0 {
            return Err(crate::Error::invalid_argument(
                "audio sample_rate must be non-zero",
            ));
        }
        if self.channels == 0 {
            return Err(crate::Error::invalid_argument(
                "audio channels must be non-zero",
            ));
        }
        if self.frame_ms == 0 || self.frame_ms > 100 {
            return Err(crate::Error::invalid_argument(
                "audio frame_ms must be in 1..=100",
            ));
        }
        if self.sample_rate > 192_000 {
            return Err(crate::Error::invalid_argument(
                "audio sample_rate exceeds maximum",
            ));
        }
        if self.channels > 8 {
            return Err(crate::Error::invalid_argument(
                "audio channels exceed maximum",
            ));
        }
        Ok(())
    }

    /// Samples per channel in one chunk.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::AudioConfig;
    /// let a = AudioConfig { frame_ms: 5, ..Default::default() };
    /// assert_eq!(a.frames_per_chunk(), 240);
    /// ```
    #[inline]
    pub fn frames_per_chunk(&self) -> usize {
        (self.sample_rate as u64)
            .saturating_mul(self.frame_ms as u64)
            .saturating_div(1000) as usize
    }

    /// Chunk size in bytes (i16 interleaved PCM).
    #[inline]
    pub fn bytes_per_chunk(&self) -> usize {
        self.frames_per_chunk()
            .saturating_mul(self.channels as usize)
            .saturating_mul(2)
    }
}

/// Capabilities reported by a [`Capturer`](crate::Capturer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCaps {
    /// Human-readable backend name, e.g. `"screencapturekit"`.
    pub backend: &'static str,
    /// Maximum capture width in pixels (0 = unlimited).
    pub max_width: u32,
    /// Maximum capture height in pixels (0 = unlimited).
    pub max_height: u32,
    /// Pixel formats the capturer can produce.
    pub formats: Vec<PixelFormat>,
    /// True when frames are GPU surfaces (`NativeSurface` != `Cpu`), i.e. the
    /// zero-copy path is available.
    pub zero_copy: bool,
    /// True when the capturer reports changed regions in `damage`.
    pub damage: bool,
    /// True when the capturer can deliver the cursor separately.
    pub cursor: bool,
    /// True when the capturer can deliver system audio.
    pub audio: bool,
}

impl CaptureCaps {
    /// True when `format` is in [`CaptureCaps::formats`].
    #[inline]
    pub fn supports_format(&self, format: PixelFormat) -> bool {
        self.formats.contains(&format)
    }
}

/// Capabilities reported by a [`VideoEncoder`](crate::VideoEncoder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderCaps {
    /// Human-readable backend name, e.g. `"videotoolbox"`.
    pub backend: &'static str,
    /// Codecs the encoder supports.
    pub codecs: Vec<Codec>,
    /// Input pixel formats the encoder accepts (first = preferred).
    pub formats: Vec<PixelFormat>,
    /// True when encoding uses a hardware block.
    pub hardware: bool,
    /// True when bitrate can be changed while running.
    pub dynamic_bitrate: bool,
    /// True when fps can be changed while running.
    pub dynamic_fps: bool,
    /// True when keyframes can be forced on demand.
    pub forced_keyframes: bool,
    /// Maximum width in pixels (0 = unlimited).
    pub max_width: u32,
    /// Maximum height in pixels (0 = unlimited).
    pub max_height: u32,
    /// Maximum frames per second (0 = unlimited).
    pub max_fps: u32,
}

impl EncoderCaps {
    /// True when `codec` is in [`EncoderCaps::codecs`].
    #[inline]
    pub fn supports_codec(&self, codec: Codec) -> bool {
        self.codecs.contains(&codec)
    }

    /// True when `format` is in [`EncoderCaps::formats`].
    #[inline]
    pub fn supports_format(&self, format: PixelFormat) -> bool {
        self.formats.contains(&format)
    }
}

/// Capabilities reported by a [`VideoDecoder`](crate::VideoDecoder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderCaps {
    /// Human-readable backend name, e.g. `"videotoolbox"`.
    pub backend: &'static str,
    /// Codecs the decoder supports.
    pub codecs: Vec<Codec>,
    /// Pixel formats the decoder can output.
    pub formats: Vec<PixelFormat>,
    /// True when decoding uses a hardware block.
    pub hardware: bool,
    /// True when output surfaces are GPU handles (zero-copy present).
    pub zero_copy: bool,
    /// Maximum width in pixels (0 = unlimited).
    pub max_width: u32,
    /// Maximum height in pixels (0 = unlimited).
    pub max_height: u32,
}

impl DecoderCaps {
    /// True when `codec` is in [`DecoderCaps::codecs`].
    #[inline]
    pub fn supports_codec(&self, codec: Codec) -> bool {
        self.codecs.contains(&codec)
    }
}

/// Capabilities reported by an [`AudioCapturer`](crate::AudioCapturer) or
/// [`AudioPlayer`](crate::AudioPlayer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioCaps {
    /// Human-readable backend name, e.g. `"coreaudio"`.
    pub backend: &'static str,
    /// Sample rate in Hz the backend operates at.
    pub sample_rate: u32,
    /// Channel count the backend operates at.
    pub channels: u8,
    /// True when capture/playback uses a hardware path.
    pub hardware: bool,
}

impl AudioCaps {
    /// A default/unknown audio capability set.
    pub fn unknown() -> Self {
        AudioCaps {
            backend: "unknown",
            sample_rate: 0,
            channels: 0,
            hardware: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        CaptureConfig::default().validate().unwrap();
        EncoderConfig::default().validate().unwrap();
        assert_eq!(EncoderConfig::default().codec, Codec::H264);
        assert!(EncoderConfig::default().low_latency);
        assert_eq!(DecoderConfig::default().width, 1920);
    }

    #[test]
    fn invalid_configs_rejected() {
        // width/height 0 now means "use display native size" and is valid.
        let c = CaptureConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = CaptureConfig {
            width: 1920,
            height: 1080,
            fps: 0,
            ..Default::default()
        };
        assert!(c.validate().is_err());
        let e = EncoderConfig {
            height: 1081,
            ..Default::default()
        };
        assert!(e.validate().is_err());
        let e = EncoderConfig {
            height: 1080,
            bitrate_kbps: 0,
            ..Default::default()
        };
        assert!(e.validate().is_err());
        let e = EncoderConfig {
            height: 1080,
            bitrate_kbps: 1000,
            fps: 0,
            ..Default::default()
        };
        assert!(e.validate().is_err());
    }

    #[test]
    fn audio_chunk_sizes() {
        let a = AudioConfig {
            frame_ms: 5,
            ..Default::default()
        };
        a.validate().unwrap();
        assert_eq!(a.frames_per_chunk(), 240);
        assert_eq!(a.bytes_per_chunk(), 960);
        let b = AudioConfig::default();
        b.validate().unwrap();
        assert_eq!(b.frames_per_chunk(), 480);
        assert_eq!(b.bytes_per_chunk(), 1920);
        assert!(AudioConfig {
            sample_rate: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AudioConfig {
            channels: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AudioConfig {
            frame_ms: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AudioConfig {
            frame_ms: 101,
            ..Default::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn audio_caps_unknown() {
        let c = AudioCaps::unknown();
        assert_eq!(c.backend, "unknown");
        assert_eq!(c.sample_rate, 0);
    }

    #[test]
    fn capture_resolved_size() {
        let c = CaptureConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert_eq!(
            c.resolved_size(crate::Resolution::new(1920, 1080)),
            crate::Resolution::new(1920, 1080)
        );
        let c = CaptureConfig {
            width: 640,
            height: 480,
            ..Default::default()
        };
        assert_eq!(
            c.resolved_size(crate::Resolution::new(1920, 1080)),
            crate::Resolution::new(640, 480)
        );
    }

    #[test]
    fn decoder_config_new() {
        let d = DecoderConfig::new(Codec::Hevc, 640, 480, 30);
        assert_eq!(d.codec, Codec::Hevc);
        assert_eq!(d.width, 640);
        assert_eq!(d.height, 480);
        assert_eq!(d.fps, 30);
    }

    #[test]
    fn capture_caps_supports_format() {
        let caps = CaptureCaps {
            backend: "test",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8, PixelFormat::Nv12],
            zero_copy: true,
            damage: true,
            cursor: true,
            audio: false,
        };
        assert!(caps.supports_format(PixelFormat::Bgra8));
        assert!(!caps.supports_format(PixelFormat::P010));
    }

    #[test]
    fn decoder_caps_supports_codec() {
        let caps = DecoderCaps {
            backend: "test",
            codecs: vec![Codec::H264, Codec::Hevc],
            formats: vec![PixelFormat::Bgra8],
            hardware: true,
            zero_copy: true,
            max_width: 0,
            max_height: 0,
        };
        assert!(caps.supports_codec(Codec::Hevc));
        assert!(!caps.supports_codec(Codec::Av1));
    }

    #[test]
    fn audio_caps_default_unknown() {
        let c = AudioCaps::unknown();
        assert!(!c.hardware);
        assert_eq!(c.channels, 0);
    }

    #[test]
    fn caps_lookup() {
        let caps = EncoderCaps {
            backend: "test",
            codecs: vec![Codec::H264],
            formats: vec![PixelFormat::Nv12],
            hardware: true,
            dynamic_bitrate: true,
            dynamic_fps: false,
            forced_keyframes: true,
            max_width: 4096,
            max_height: 4096,
            max_fps: 120,
        };
        assert!(caps.supports_codec(Codec::H264));
        assert!(!caps.supports_codec(Codec::Av1));
        assert!(caps.supports_format(PixelFormat::Nv12));
    }

    #[test]
    fn adversarial_configs_rejected() {
        assert!(CaptureConfig {
            width: 100_000,
            height: 1080,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(EncoderConfig {
            width: 100_000,
            height: 1080,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AudioConfig {
            sample_rate: 1_000_000,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AudioConfig {
            channels: 64,
            ..Default::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn adversarial_decoder_and_extremes() {
        assert!(DecoderConfig {
            width: 100_000,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(CaptureConfig {
            fps: 10_000,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(EncoderConfig {
            fps: 10_000,
            bitrate_kbps: 10_000_000,
            ..Default::default()
        }
        .validate()
        .is_err());
        // audio frames_per_chunk saturates instead of overflowing
        let a = AudioConfig {
            sample_rate: u32::MAX,
            frame_ms: 100,
            channels: 8,
        };
        let _ = a.frames_per_chunk();
        let _ = a.bytes_per_chunk();
    }

    #[test]
    fn encoder_config_validate_rejects_bad() {
        let c = EncoderConfig {
            width: 0,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
        let c = EncoderConfig {
            height: 3,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err()); // odd height
        let c = EncoderConfig {
            fps: 0,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
        let c = EncoderConfig {
            bitrate_kbps: 0,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
        let c = EncoderConfig {
            width: u32::MAX,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err()); // exceeds max dim
    }

    #[test]
    fn audio_config_frames_and_bytes() {
        let a = AudioConfig {
            sample_rate: 48_000,
            frame_ms: 20,
            channels: 2,
        };
        assert_eq!(a.frames_per_chunk(), 960);
        assert_eq!(a.bytes_per_chunk(), 960 * 2 * 2);
        let z = AudioConfig {
            sample_rate: 0,
            frame_ms: 20,
            channels: 2,
        };
        assert_eq!(z.frames_per_chunk(), 0);
        assert_eq!(z.bytes_per_chunk(), 0);
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use crate::types::Resolution;

    #[test]
    fn capture_config_new() {
        let c = CaptureConfig::new(640, 480);
        assert_eq!(c.width, 640);
        assert_eq!(c.height, 480);
        assert_eq!(c.fps, DEFAULT_FPS);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn encoder_config_new() {
        let e = EncoderConfig::new(Codec::Hevc, 1280, 720, 30, 6000);
        assert_eq!(e.codec, Codec::Hevc);
        assert_eq!(e.width, 1280);
        assert_eq!(e.height, 720);
        assert_eq!(e.fps, 30);
        assert_eq!(e.bitrate_kbps, 6000);
        assert!(e.low_latency);
        assert!(e.validate().is_ok());
    }

    #[test]
    fn decoder_config_new_defaults() {
        let d = DecoderConfig::new(Codec::Av1, 320, 240, 15);
        assert_eq!(d.codec, Codec::Av1);
        assert_eq!(d.pixel_format, PixelFormat::Bgra8);
        assert!(d.validate().is_ok());
    }

    #[test]
    fn capture_config_default_valid() {
        CaptureConfig::default().validate().unwrap();
    }

    #[test]
    fn encoder_config_default_valid() {
        EncoderConfig::default().validate().unwrap();
    }

    #[test]
    fn decoder_config_default_valid() {
        DecoderConfig::default().validate().unwrap();
    }

    #[test]
    fn audio_config_default_valid() {
        AudioConfig::default().validate().unwrap();
    }

    #[test]
    fn capture_config_validate_zero_size_ok() {
        let c = CaptureConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
    }

    #[test]
    fn capture_config_validate_fps_zero() {
        let c = CaptureConfig {
            fps: 0,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn capture_config_validate_fps_max() {
        let c = CaptureConfig {
            fps: 1000,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = CaptureConfig {
            fps: 1001,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn capture_config_validate_width_max() {
        let c = CaptureConfig {
            width: CaptureConfig::MAX_DIMENSION,
            height: 1080,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = CaptureConfig {
            width: CaptureConfig::MAX_DIMENSION + 1,
            height: 1080,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn encoder_config_validate_odd_width() {
        let c = EncoderConfig {
            width: 1921,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn encoder_config_validate_zero_width() {
        let c = EncoderConfig {
            width: 0,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn encoder_config_validate_bitrate_zero() {
        let c = EncoderConfig {
            bitrate_kbps: 0,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn encoder_config_validate_bitrate_max() {
        let c = EncoderConfig {
            bitrate_kbps: 1_000_000,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_ok());
        let c = EncoderConfig {
            bitrate_kbps: 1_000_001,
            ..EncoderConfig::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn decoder_config_validate_zero_ok() {
        let c = DecoderConfig {
            width: 0,
            height: 0,
            fps: 0,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
    }

    #[test]
    fn decoder_config_validate_width_max() {
        let c = DecoderConfig {
            width: CaptureConfig::MAX_DIMENSION,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = DecoderConfig {
            width: CaptureConfig::MAX_DIMENSION + 1,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_validate_sample_rate_zero() {
        let c = AudioConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_validate_sample_rate_max() {
        let c = AudioConfig {
            sample_rate: 192_000,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = AudioConfig {
            sample_rate: 192_001,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_validate_channels_zero() {
        let c = AudioConfig {
            channels: 0,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_validate_channels_max() {
        let c = AudioConfig {
            channels: 8,
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        let c = AudioConfig {
            channels: 9,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_validate_frame_ms() {
        for ms in [1u8, 5, 10, 50, 100] {
            let c = AudioConfig {
                frame_ms: ms,
                ..Default::default()
            };
            assert!(c.validate().is_ok(), "ms={}", ms);
        }
        let c = AudioConfig {
            frame_ms: 0,
            ..Default::default()
        };
        assert!(c.validate().is_err());
        let c = AudioConfig {
            frame_ms: 101,
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn audio_config_frames_per_chunk_various() {
        let a = AudioConfig {
            sample_rate: 48_000,
            frame_ms: 10,
            channels: 2,
        };
        assert_eq!(a.frames_per_chunk(), 480);
        let b = AudioConfig {
            sample_rate: 48_000,
            frame_ms: 5,
            channels: 2,
        };
        assert_eq!(b.frames_per_chunk(), 240);
        let c = AudioConfig {
            sample_rate: 0,
            frame_ms: 10,
            channels: 2,
        };
        assert_eq!(c.frames_per_chunk(), 0);
    }

    #[test]
    fn audio_config_bytes_per_chunk_various() {
        let a = AudioConfig {
            sample_rate: 48_000,
            frame_ms: 10,
            channels: 2,
        };
        assert_eq!(a.bytes_per_chunk(), 480 * 2 * 2);
        let z = AudioConfig {
            sample_rate: 0,
            frame_ms: 10,
            channels: 2,
        };
        assert_eq!(z.bytes_per_chunk(), 0);
        let z2 = AudioConfig {
            sample_rate: 48_000,
            frame_ms: 10,
            channels: 0,
        };
        assert_eq!(z2.bytes_per_chunk(), 0);
    }

    #[test]
    fn capture_caps_supports_format_empty() {
        let caps = CaptureCaps {
            backend: "t",
            max_width: 0,
            max_height: 0,
            formats: vec![],
            zero_copy: false,
            damage: false,
            cursor: false,
            audio: false,
        };
        assert!(!caps.supports_format(PixelFormat::Bgra8));
    }

    #[test]
    fn audio_caps_unknown_full() {
        let c = AudioCaps::unknown();
        assert_eq!(c.backend, "unknown");
        assert_eq!(c.sample_rate, 0);
        assert_eq!(c.channels, 0);
        assert!(!c.hardware);
    }

    #[test]
    fn capture_config_resolved_size_zero() {
        let c = CaptureConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert_eq!(
            c.resolved_size(Resolution::new(800, 600)),
            Resolution::new(800, 600)
        );
    }

    #[test]
    fn capture_config_resolved_size_partial() {
        let c = CaptureConfig {
            width: 0,
            height: 480,
            ..Default::default()
        };
        assert_eq!(
            c.resolved_size(Resolution::new(800, 600)),
            Resolution::new(800, 480)
        );
    }

    #[test]
    fn constants_values() {
        assert_eq!(DEFAULT_FPS, 60);
        assert_eq!(DEFAULT_BITRATE_KBPS, 12_000);
        assert_eq!(DEFAULT_KEYFRAME_INTERVAL_MS, 2_000);
        assert_eq!(AUDIO_SAMPLE_RATE, 48_000);
        assert_eq!(AUDIO_CHANNELS, 2);
    }
}
