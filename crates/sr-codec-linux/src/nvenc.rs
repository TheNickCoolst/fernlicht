//! Optional NVENC backend discovery via `libnvidia-encode.so.1`.
//!
//! Only compiled on Linux. The library is loaded with `libloading`; if it is
//! not present the function returns `false` and the caller falls back to VA-API.

use libloading::Library;

const NAMES: &[&str] = &[
    "libnvidia-encode.so.1",
    "/usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1",
    "/usr/lib64/libnvidia-encode.so.1",
];

/// `true` when `libnvidia-encode.so.1` can be loaded.
pub fn is_available() -> bool {
    for name in NAMES {
        // SAFETY: loading a shared library runs its initializers; the NVIDIA
        // encode library's initializers are safe to invoke.
        if unsafe { Library::new(name) }.is_ok() {
            return true;
        }
    }
    false
}
