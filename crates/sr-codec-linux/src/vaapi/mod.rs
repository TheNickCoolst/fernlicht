//! VA-API glue for Linux: display opening, DMA-BUF import/export, encoder,
//! decoder. Compiled only on `target_os = "linux"`.

/// VA display and DMA-BUF import/export helpers.
pub mod display;
/// Runtime loader for libva.
pub mod loader;

/// Re-export of [`display::VaDisplay`].
pub use display::VaDisplay;
/// Re-export of [`loader::VaApi`].
pub use loader::VaApi;
