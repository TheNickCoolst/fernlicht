//! Cross-platform input: mouse/keyboard injection + HID enumeration.

pub mod at;
pub mod client;
pub mod current_platform;
// The winit helpers inside belong to a feature no crate enables.
#[allow(unexpected_cfgs)]
pub mod keymap;
pub mod linux;
pub mod macos;
pub mod vpad;
pub mod windows;

#[cfg(target_os = "macos")]
pub use macos::permission_status;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn default_injector() -> sr_core::Result<Box<dyn sr_core::InputInjector>> {
    Ok(Box::new(crate::macos::default_injector()))
}

#[cfg(target_os = "windows")]
pub fn default_injector() -> sr_core::Result<Box<dyn sr_core::InputInjector>> {
    Ok(Box::new(crate::windows::WindowsInjector::default()))
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn default_injector() -> sr_core::Result<Box<dyn sr_core::InputInjector>> {
    Err(sr_core::Error::unsupported(
        "no input injector for this platform",
    ))
}

/// Injector bound to one display (`CGDirectDisplayID`, 0 = main display).
#[cfg(target_os = "macos")]
pub fn injector_for(display: u32) -> Box<dyn sr_core::InputInjector> {
    Box::new(crate::macos::MacInjector::new(display))
}
