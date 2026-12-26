use sr_core::{Error, InputEvent, InputInjector, Result};

/// Stub injector for unsupported targets.
pub struct Injector;

impl Injector {
    /// Create a stub injector.
    pub fn new() -> Self {
        Injector
    }
}

impl InputInjector for Injector {
    fn inject(&mut self, _event: &InputEvent) -> Result<()> {
        Err(Error::Unsupported("sr-input: platform not supported".into()))
    }
}

/// Factory returning unsupported.
pub fn default_injector() -> Result<Injector> {
    Err(Error::Unsupported("sr-input: platform not supported".into()))
}

/// Permission status.
pub fn permission_status() -> super::PermissionStatus {
    super::PermissionStatus::Unknown
}

/// Request permission.
pub fn request_permission() -> bool {
    false
}