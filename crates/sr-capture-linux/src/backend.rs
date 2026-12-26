//! Capture backends. Only the X11 backend is functional today; Wayland and
//! KMS/DRM are stubs that report `Unsupported`.

use std::time::Duration;

use sr_core::{CaptureCaps, CaptureConfig, CapturedFrame, Result};

/// Coarse backend kind.
///
/// # Examples
///
/// ```ignore
/// use sr_capture_linux::BackendKind;
/// let k = BackendKind::X11;
/// assert_eq!(k, BackendKind::X11);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// X11 via `x11rb` + XDamage.
    X11,
    /// Wayland via xdg-desktop-portal + PipeWire (stub).
    Wayland,
    /// KMS/DRM (stub).
    Kms,
}

/// Internal trait implemented by every backend.
pub trait Backend: Send {
    fn kind(&self) -> BackendKind;
    fn name(&self) -> &'static str;
    fn caps(&self) -> CaptureCaps;
    fn start(&mut self, config: &CaptureConfig) -> Result<()>;
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>>;
    fn stop(&mut self) -> Result<()>;
}
