use std::time::Duration;

use sr_core::{CaptureCaps, CaptureConfig, CapturedFrame, Capturer, Error, Result};

use crate::backend::{Backend, BackendKind};
use crate::kms::KmsBackend;
use crate::wayland::WaylandBackend;
use crate::x11::X11Backend;

/// Linux capturer selecting a backend at construction time.
///
/// # Examples
///
/// ```ignore
/// use sr_capture_linux::LinuxCapturer;
/// let c = sr_capture_linux::default_capturer();
/// let _ = c.backend_kind();
/// ```
pub struct LinuxCapturer {
    backend: Box<dyn Backend>,
    started: bool,
}

impl LinuxCapturer {
    /// Create a capturer from an already-constructed backend.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_linux::{LinuxCapturer, BackendKind};
    /// // (backend construction omitted)
    /// ```
    pub fn new(backend: Box<dyn Backend>) -> Self {
        LinuxCapturer {
            backend,
            started: false,
        }
    }

    /// Return the kind of the active backend.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let c = sr_capture_linux::default_capturer();
    /// let _ = c.backend_kind();
    /// ```
    pub fn backend_kind(&self) -> BackendKind {
        self.backend.kind()
    }
}

impl Capturer for LinuxCapturer {
    fn caps(&self) -> CaptureCaps {
        self.backend.caps()
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.started {
            return Err(Error::invalid_state("already started"));
        }
        config.validate()?;
        self.backend.start(config)?;
        self.started = true;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.started {
            return Err(Error::invalid_state("not started"));
        }
        self.backend.next_frame(timeout)
    }

    fn stop(&mut self) -> Result<()> {
        if self.started {
            self.backend.stop()?;
            self.started = false;
        }
        Ok(())
    }
}

impl Drop for LinuxCapturer {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Pick the default backend based on environment variables.
///
/// # Examples
///
/// ```ignore
/// let b = sr_capture_linux::capturer::default_backend();
/// let _ = b.kind();
/// ```
pub fn default_backend() -> Box<dyn Backend> {
    if std::env::var_os("DISPLAY").is_some() {
        Box::new(X11Backend::new())
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Box::new(WaylandBackend::new())
    } else {
        Box::new(KmsBackend::new())
    }
}

/// Create the default capturer for this machine.
///
/// # Examples
///
/// ```ignore
/// let c = sr_capture_linux::default_capturer();
/// let _ = c.caps();
/// ```
pub fn default_capturer() -> LinuxCapturer {
    LinuxCapturer::new(default_backend())
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod e2e_conformance {
    use super::*;
    use crate::backend::Backend;
    use bytes::Bytes;
    use sr_core::{
        CaptureCaps, CaptureConfig, CapturedFrame, Codec, CpuFrame, EncodedFrame, EncoderCaps,
        EncoderConfig, NativeSurface, PixelFormat, Rect, Resolution, Result, VideoEncoder,
    };
    use std::time::Duration;

    struct MockBackend {
        produced: bool,
        width: u32,
        height: u32,
    }

    impl MockBackend {
        fn new() -> Self {
            MockBackend {
                produced: false,
                width: 0,
                height: 0,
            }
        }
    }

    impl Backend for MockBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::X11
        }
        fn name(&self) -> &'static str {
            "mock"
        }
        fn caps(&self) -> CaptureCaps {
            CaptureCaps {
                backend: "mock",
                max_width: 0,
                max_height: 0,
                formats: vec![PixelFormat::Bgra8],
                zero_copy: false,
                damage: true,
                cursor: false,
                audio: false,
            }
        }
        fn start(&mut self, config: &CaptureConfig) -> Result<()> {
            config.validate()?;
            self.width = if config.width == 0 { 64 } else { config.width };
            self.height = if config.height == 0 {
                48
            } else {
                config.height
            };
            self.produced = false;
            Ok(())
        }
        fn next_frame(&mut self, _timeout: Duration) -> Result<Option<CapturedFrame>> {
            if self.produced {
                return Ok(None);
            }
            self.produced = true;
            let mut frame = CapturedFrame::new(
                1,
                Resolution::new(self.width, self.height),
                PixelFormat::Bgra8,
                NativeSurface::Cpu(CpuFrame::zeroed(
                    PixelFormat::Bgra8,
                    self.width,
                    self.height,
                )),
            );
            frame.damage.push(Rect::new(0, 0, self.width, self.height));
            Ok(Some(frame))
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    struct LocalEncoder {
        configured: bool,
        frame_id: u32,
    }

    impl LocalEncoder {
        fn new() -> Self {
            LocalEncoder {
                configured: false,
                frame_id: 0,
            }
        }
    }

    impl VideoEncoder for LocalEncoder {
        fn caps(&self) -> EncoderCaps {
            EncoderCaps {
                backend: "local",
                codecs: vec![Codec::H264],
                formats: vec![PixelFormat::Bgra8],
                hardware: false,
                dynamic_bitrate: true,
                dynamic_fps: true,
                forced_keyframes: true,
                max_width: 0,
                max_height: 0,
                max_fps: 240,
            }
        }
        fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
            config.validate()?;
            self.configured = true;
            self.frame_id = 0;
            Ok(())
        }
        fn encode(
            &mut self,
            frame: &CapturedFrame,
            force_keyframe: bool,
        ) -> Result<Option<EncodedFrame>> {
            if !self.configured {
                return Err(Error::invalid_state("encoder not configured"));
            }
            let cpu = frame
                .surface
                .as_cpu()
                .ok_or_else(|| Error::unsupported("needs CPU surface"))?;
            if cpu.planes.is_empty() || cpu.width == 0 || cpu.height == 0 {
                return Err(Error::invalid_argument("bad frame"));
            }
            let id = self.frame_id;
            self.frame_id += 1;
            Ok(Some(EncodedFrame::new(
                id,
                frame.pts_us,
                Codec::H264,
                force_keyframe || id == 0,
                Bytes::from_static(b"encoded"),
            )))
        }
        fn set_bitrate(&mut self, _kbps: u32) -> Result<()> {
            Ok(())
        }
        fn set_fps(&mut self, _fps: u32) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn linux_capturer_trait_conformance() {
        let mut capturer = LinuxCapturer::new(Box::new(MockBackend::new()));
        let cfg = CaptureConfig {
            width: 64,
            height: 48,
            fps: 30,
            ..CaptureConfig::default()
        };
        // Not started.
        assert!(capturer.next_frame(Duration::from_millis(1)).is_err());
        capturer.start(&cfg).unwrap();
        let frame = capturer
            .next_frame(Duration::from_millis(10))
            .unwrap()
            .expect("first frame");
        assert_eq!(frame.size, Resolution::new(64, 48));
        assert_eq!(frame.format, PixelFormat::Bgra8);
        assert!(!frame.damage.is_empty());

        let mut encoder = LocalEncoder::new();
        encoder
            .configure(&EncoderConfig::new(sr_core::Codec::H264, 64, 48, 30, 1000))
            .unwrap();
        let encoded = encoder.encode(&frame, true).unwrap().expect("encoded");
        assert!(encoded.keyframe);
        assert!(!encoded.data.is_empty());

        assert!(capturer
            .next_frame(Duration::from_millis(10))
            .unwrap()
            .is_none());
        capturer.stop().unwrap();
        assert!(capturer.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn capturer_state_errors() {
        let mut capturer = LinuxCapturer::new(Box::new(MockBackend::new()));
        assert!(capturer.next_frame(Duration::from_millis(1)).is_err());
        assert!(capturer.stop().is_ok());
        let cfg = CaptureConfig {
            fps: 0,
            ..CaptureConfig::default()
        };
        assert!(capturer.start(&cfg).is_err());
        let cfg = CaptureConfig::default();
        capturer.start(&cfg).unwrap();
        assert!(capturer.start(&cfg).is_err());
        capturer.stop().unwrap();
        assert!(capturer.next_frame(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn capturer_zero_size_uses_default() {
        let mut capturer = LinuxCapturer::new(Box::new(MockBackend::new()));
        let cfg = CaptureConfig {
            width: 0,
            height: 0,
            fps: 10,
            ..CaptureConfig::default()
        };
        capturer.start(&cfg).unwrap();
        let frame = capturer
            .next_frame(Duration::from_millis(10))
            .unwrap()
            .unwrap();
        assert_eq!(frame.size, Resolution::new(64, 48));
        capturer.stop().unwrap();
    }

    #[test]
    fn capturer_propagates_backend_errors() {
        struct ErrBackend {
            err: Option<Error>,
            started: bool,
        }
        impl Backend for ErrBackend {
            fn kind(&self) -> BackendKind {
                BackendKind::X11
            }
            fn name(&self) -> &'static str {
                "err"
            }
            fn caps(&self) -> CaptureCaps {
                CaptureCaps {
                    backend: "err",
                    max_width: 0,
                    max_height: 0,
                    formats: vec![PixelFormat::Bgra8],
                    zero_copy: false,
                    damage: false,
                    cursor: false,
                    audio: false,
                }
            }
            fn start(&mut self, config: &CaptureConfig) -> Result<()> {
                config.validate()?;
                self.started = true;
                Ok(())
            }
            fn next_frame(&mut self, _timeout: Duration) -> Result<Option<CapturedFrame>> {
                if !self.started {
                    return Err(Error::invalid_state("not started"));
                }
                if let Some(e) = self.err.take() {
                    return Err(e);
                }
                Ok(None)
            }
            fn stop(&mut self) -> Result<()> {
                self.started = false;
                Ok(())
            }
        }

        // Device loss -> Closed.
        let mut capturer = LinuxCapturer::new(Box::new(ErrBackend {
            err: Some(Error::closed("device lost")),
            started: false,
        }));
        capturer.start(&CaptureConfig::default()).unwrap();
        let r = capturer.next_frame(Duration::from_millis(1));
        assert!(matches!(r, Err(Error::Closed(_))));
        // Still started and can recover/stop.
        assert!(capturer.next_frame(Duration::from_millis(1)).is_ok());
        capturer.stop().unwrap();

        // Timeout.
        let mut capturer = LinuxCapturer::new(Box::new(ErrBackend {
            err: Some(Error::Timeout),
            started: false,
        }));
        capturer.start(&CaptureConfig::default()).unwrap();
        let r = capturer.next_frame(Duration::from_millis(1));
        assert!(matches!(r, Err(Error::Timeout)));
        capturer.stop().unwrap();

        // Disconnect.
        let mut capturer = LinuxCapturer::new(Box::new(ErrBackend {
            err: Some(Error::closed("connection reset")),
            started: false,
        }));
        capturer.start(&CaptureConfig::default()).unwrap();
        let r = capturer.next_frame(Duration::from_millis(1));
        assert!(matches!(r, Err(Error::Closed(_))));
        capturer.stop().unwrap();

        // Resource exhaustion.
        let mut capturer = LinuxCapturer::new(Box::new(ErrBackend {
            err: Some(Error::platform("out of memory allocating frame buffer")),
            started: false,
        }));
        capturer.start(&CaptureConfig::default()).unwrap();
        let r = capturer.next_frame(Duration::from_millis(1));
        assert!(matches!(r, Err(Error::Platform(_))));
        capturer.stop().unwrap();
    }

    #[test]
    fn capturer_backend_start_failure_does_not_mark_started() {
        struct BadStart;
        impl Backend for BadStart {
            fn kind(&self) -> BackendKind {
                BackendKind::X11
            }
            fn name(&self) -> &'static str {
                "badstart"
            }
            fn caps(&self) -> CaptureCaps {
                CaptureCaps {
                    backend: "badstart",
                    max_width: 0,
                    max_height: 0,
                    formats: vec![PixelFormat::Bgra8],
                    zero_copy: false,
                    damage: false,
                    cursor: false,
                    audio: false,
                }
            }
            fn start(&mut self, _config: &CaptureConfig) -> Result<()> {
                Err(Error::permission_denied("screen recording denied"))
            }
            fn next_frame(&mut self, _timeout: Duration) -> Result<Option<CapturedFrame>> {
                Err(Error::invalid_state("not started"))
            }
            fn stop(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let mut capturer = LinuxCapturer::new(Box::new(BadStart));
        let r = capturer.start(&CaptureConfig::default());
        assert!(matches!(r, Err(Error::PermissionDenied(_))));
        // Not started: next_frame errors.
        assert!(capturer.next_frame(Duration::from_millis(1)).is_err());
        // stop is idempotent.
        assert!(capturer.stop().is_ok());
    }

    #[test]
    fn capturer_drop_after_error_is_safe() {
        let mut capturer = LinuxCapturer::new(Box::new(MockBackend::new()));
        let cfg = CaptureConfig::default();
        capturer.start(&cfg).unwrap();
        let _ = capturer.next_frame(Duration::from_millis(10));
        drop(capturer);
    }

    #[test]
    fn linux_capturer_with_sr_testkit_fake_encoder() {
        let mut capturer = LinuxCapturer::new(Box::new(MockBackend::new()));
        let cfg = CaptureConfig {
            width: 32,
            height: 24,
            fps: 30,
            ..CaptureConfig::default()
        };
        capturer.start(&cfg).unwrap();
        let frame = capturer
            .next_frame(Duration::from_millis(10))
            .unwrap()
            .unwrap();

        use sr_testkit::fakes::FakeEncoder;
        let mut encoder = FakeEncoder::default();
        encoder
            .configure(&EncoderConfig::new(sr_core::Codec::H264, 32, 24, 30, 1000))
            .unwrap();
        let encoded = encoder.encode(&frame, true).unwrap().unwrap();
        assert!(encoded.keyframe);
        assert!(!encoded.data.is_empty());

        capturer.stop().unwrap();
    }
}
