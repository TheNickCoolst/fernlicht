//! Platform factory selection, gated by `cfg(target_os)`.
//!
//! * Capture: `sr-capture-macos` / `sr-capture-windows` / `sr-capture-linux`.
//! * Encode: `sr-codec-apple` / `sr-codec-windows` / `sr-codec-linux`.
//! * Input injection: `sr-input` (all platforms; stub elsewhere).
//!
//! `--test-pattern` never touches these factories: [`video_source`] returns
//! the built-in pattern capturer and test encoder instead.

use sr_core::{AudioCapturer, Capturer, Error, InputInjector, Result, VideoEncoder};

use crate::config::Config;
use crate::ffmpeg::{DataRate, Ffmpeg, Setup};
use crate::pattern::{PatternCapturer, PatternEncoder};

/// Platform-default screen capturer, unstarted.
pub fn default_capturer() -> Result<Box<dyn Capturer>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(sr_capture_macos::default_capturer()?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(sr_capture_windows::default_capturer()?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(sr_capture_linux::default_capturer()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(Error::unsupported("no screen capturer for this platform"))
    }
}

/// Platform-default hardware video encoder, unconfigured.
pub fn default_encoder() -> Result<Box<dyn VideoEncoder>> {
    #[cfg(target_os = "macos")]
    {
        if sr_codec_apple::is_supported() {
            Ok(sr_codec_apple::default_encoder())
        } else {
            Err(Error::unsupported("VideoToolbox is not available"))
        }
    }
    #[cfg(target_os = "windows")]
    {
        if sr_codec_windows::is_supported() {
            Ok(sr_codec_windows::default_encoder())
        } else {
            Err(Error::unsupported(
                "no Windows hardware encoder is available",
            ))
        }
    }
    #[cfg(target_os = "linux")]
    {
        if sr_codec_linux::is_supported() {
            Ok(sr_codec_linux::default_encoder())
        } else {
            Err(Error::unsupported("VA-API is not available"))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(Error::unsupported("no video encoder for this platform"))
    }
}

/// Injector for one session, honoring `--view-only` and `--display`.
pub fn injector(config: &Config) -> Result<Box<dyn InputInjector>> {
    if config.view_only {
        return Ok(Box::new(IgnoreInput));
    }
    #[cfg(target_os = "macos")]
    {
        if !sr_input::macos::permission_granted() {
            // Shows the system prompt; video streams either way.
            if let Err(e) = sr_input::macos::request_permission() {
                log::warn!("client input will be ignored by macOS: {e}");
            }
        }
        Ok(sr_input::injector_for(config.display))
    }
    #[cfg(not(target_os = "macos"))]
    default_injector()
}

/// The ffmpeg that provides this session's video, if one does: always on
/// Windows, elsewhere only with `--ffmpeg-args`.
pub fn ffmpeg_video(config: &Config) -> Result<Option<Ffmpeg>> {
    if config.test_pattern {
        return Ok(None);
    }
    if let Some(args) = &config.ffmpeg_args {
        let program = crate::ffmpeg::find_program(config.ffmpeg.as_deref());
        return Ok(Some(Ffmpeg::from_args(program, args)));
    }
    let setup = match config.ffmpeg_setup.clone() {
        Some(setup) => setup,
        None => match ffmpeg_setup(config)? {
            Some(setup) => setup,
            None => return Ok(None),
        },
    };
    let size = capture_size(config);
    // Keep an explicit client bound even if display enumeration failed.
    let scaled = config.size.is_some() && display_size(config) != Some(size);
    let rate = DataRate {
        kbps: config.bitrate_kbps,
        spend: config.bitrate_chosen,
        level: config.level.unwrap_or_default(),
    };
    Ok(Some(setup.ffmpeg(
        config.codec,
        config.display,
        config.fps,
        rate,
        scaled.then_some(size),
        !config.pointer_apart,
    )))
}

/// Find out how to capture and encode with ffmpeg where that is the video
/// source. Takes a few seconds.
pub fn ffmpeg_setup(config: &Config) -> Result<Option<Setup>> {
    if !cfg!(windows) || config.test_pattern || config.ffmpeg_args.is_some() {
        return Ok(None);
    }
    let (card, vendor) = graphics_card();
    log::info!("graphics card: {card}");
    crate::ffmpeg::choose(config.ffmpeg.as_deref(), vendor, config.display).map(Some)
}

/// The graphics card that is captured from, and its maker.
fn graphics_card() -> (String, crate::ffmpeg::Vendor) {
    #[cfg(windows)]
    if let Some((name, id)) = crate::windows::graphics_card() {
        return (name, crate::ffmpeg::Vendor::from_device_id(&id));
    }
    ("unknown".to_string(), crate::ffmpeg::Vendor::Other)
}

/// Whether there is an ffmpeg on this machine that is of use here.
pub fn ffmpeg_present() -> bool {
    crate::ffmpeg::ours().is_some() || crate::ffmpeg::installed().is_some()
}

struct IgnoreInput;

impl InputInjector for IgnoreInput {
    fn inject(&mut self, _event: &sr_core::InputEvent) -> Result<()> {
        Ok(())
    }
}

/// Platform-default input injector (fails when the OS denies permission).
pub fn default_injector() -> Result<Box<dyn InputInjector>> {
    sr_input::default_injector()
}

/// Platform-default system audio capturer (stub on non-macOS).
pub fn default_audio_capturer() -> Result<Box<dyn AudioCapturer>> {
    Ok(Box::new(sr_audio::default_audio_capturer()))
}

/// Pixel size of the configured display (`config.display` as an index into
/// the platform display list). `None` when the platform cannot enumerate
/// displays or the index is out of range; callers then fall back to the
/// configured pattern size.
pub fn display_size(config: &Config) -> Option<(u32, u32)> {
    #[cfg(target_os = "macos")]
    {
        let displays = sr_capture_macos::list_displays().ok()?;
        let d = displays.get(config.display as usize)?;
        Some((d.pixel_width, d.pixel_height))
    }
    #[cfg(target_os = "windows")]
    {
        let displays = sr_capture_windows::list_displays().ok()?;
        let d = displays.get(config.display as usize)?;
        Some((d.width, d.height))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = config;
        None
    }
}

/// Let the configured display show `fps` pictures a second while somebody is
/// connected, if it can. Only Windows is asked to.
pub fn raise_refresh_rate(config: &Config, fps: u32) {
    #[cfg(windows)]
    if let Ok(displays) = sr_capture_windows::list_displays() {
        if let Some(display) = displays.get(config.display as usize) {
            crate::windows::raise_refresh_rate(&display.name, fps);
        }
    }
    #[cfg(not(windows))]
    let _ = (config, fps);
}

/// Pictures per second the configured display shows, if known. More than that
/// cannot be captured.
pub fn refresh_rate(config: &Config) -> Option<u32> {
    #[cfg(target_os = "macos")]
    let hz = sr_capture_macos::list_displays()
        .ok()?
        .get(config.display as usize)?
        .refresh_hz;
    #[cfg(target_os = "windows")]
    let hz = {
        let displays = sr_capture_windows::list_displays().ok()?;
        crate::windows::refresh_rate(&displays.get(config.display as usize)?.name)?
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let hz = {
        let _ = config;
        0
    };
    (hz > 1).then_some(hz)
}

/// Stream size for a session: the display size, or the configured `size`
/// treated as a bounding box that keeps the display's aspect ratio (black bars
/// carry no information and cost an extra buffer and copy per frame).
/// Falls back to the pattern size. Always even and >= 16.
pub fn capture_size(config: &Config) -> (u32, u32) {
    #[cfg(target_os = "macos")]
    if config.native {
        if let Some((w, h)) = sr_capture_macos::native_pixel_size(config.display as usize) {
            // Height cut to 16 rows: see the capture shim.
            return (w & !1, h & !15);
        }
    }
    let display = display_size(config);
    let (w, h) = match (config.size, display) {
        (Some(bounds), Some(display)) => fit_aspect(display, bounds),
        (Some(size), None) => size,
        (None, display) => display.unwrap_or((config.pattern_width, config.pattern_height)),
    };
    (w.max(16) & !1, h.max(16) & !1)
}

/// Largest size with the aspect ratio of `source` that fits inside `bounds`.
fn fit_aspect(source: (u32, u32), bounds: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (u64::from(source.0), u64::from(source.1));
    let (bw, bh) = (u64::from(bounds.0), u64::from(bounds.1));
    if sw == 0 || sh == 0 {
        return bounds;
    }
    if bw * sh <= bh * sw {
        (bounds.0, ((bw * sh + sw / 2) / sw) as u32)
    } else {
        (((bh * sw + sh / 2) / sh) as u32, bounds.1)
    }
}

/// A capturer + encoder pair for one session.
pub struct VideoSource {
    /// Frame source (pattern or platform capturer).
    pub capturer: Box<dyn Capturer>,
    /// Video encoder (test encoder or platform hardware encoder).
    pub encoder: Box<dyn VideoEncoder>,
    /// Stream width in pixels.
    pub width: u32,
    /// Stream height in pixels.
    pub height: u32,
    /// True when the built-in pattern source is used.
    pub test_pattern: bool,
}

/// Choose the pattern source (`config.test_pattern`) or the platform
/// capturer + hardware encoder for the configured display.
pub fn video_source(config: &Config) -> Result<VideoSource> {
    let fps = config.pattern_fps.min(config.fps).max(1);
    if config.test_pattern {
        let (width, height) = (config.pattern_width, config.pattern_height);
        return Ok(VideoSource {
            capturer: Box::new(PatternCapturer::new(
                width,
                height,
                fps,
                config.pattern_static,
            )),
            encoder: Box::new(PatternEncoder::new()),
            width,
            height,
            test_pattern: true,
        });
    }
    let (width, height) = capture_size(config);
    Ok(VideoSource {
        capturer: default_capturer()?,
        encoder: default_encoder()?,
        width,
        height,
        test_pattern: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_source_is_selected_in_test_mode() {
        let cfg = Config {
            test_pattern: true,
            pattern_width: 320,
            pattern_height: 240,
            ..Config::default()
        };
        let src = video_source(&cfg).unwrap();
        assert!(src.test_pattern);
        assert_eq!((src.width, src.height), (320, 240));
        assert_eq!(src.capturer.caps().backend, "pattern");
        assert_eq!(src.encoder.caps().backend, "pattern");
    }

    #[test]
    fn fit_aspect_keeps_shape_inside_bounds() {
        // Wider box than source: height limits. Taller box: width limits.
        assert_eq!(fit_aspect((3600, 2338), (3840, 2160)), (3326, 2160));
        assert_eq!(fit_aspect((1920, 1080), (1000, 1000)), (1000, 563));
        assert_eq!(fit_aspect((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(fit_aspect((0, 0), (640, 480)), (640, 480));
    }

    #[test]
    fn capture_size_is_even_and_at_least_16() {
        let cfg = Config {
            display: u32::MAX, // out of range -> fall back to pattern size
            pattern_width: 1366,
            pattern_height: 768,
            ..Config::default()
        };
        let (w, h) = capture_size(&cfg);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w >= 16 && h >= 16);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_factories_construct() {
        assert!(default_capturer().is_ok());
        assert!(default_encoder().is_ok());
        // Injector construction needs no permission; injection itself may.
        let _ = default_injector();
    }
}
