//! Current platform helpers (stub).

use sr_core::Result;

#[allow(dead_code)]
pub fn platform_name() -> &'static str {
    "unknown"
}

#[allow(dead_code)]
pub fn request_permission() -> Result<()> {
    Ok(())
}
