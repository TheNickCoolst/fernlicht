//! Winit loop wrapper for `sr-client`.

use std::sync::Arc;

pub(crate) struct WinitLoop {
    close: bool,
}

impl WinitLoop {
    pub fn new(
        _mode: WindowMode,
        _present: Arc<crate::present::Presenter>,
        _stats: Arc<crate::stats::Stats>,
    ) -> Self {
        Self { close: false }
    }

    pub fn poll_events(&mut self) -> Result<(), crate::client::ClientError> {
        Ok(())
    }

    pub fn should_close(&self) -> bool {
        self.close
    }
}

#[derive(Debug, Clone, Copy)]
pub enum WindowMode {
    Windowed,
    Fullscreen,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_not_closed() {
        let present = crate::present::Presenter::new_metal();
        let stats = std::sync::Arc::new(crate::stats::Stats::new());
        let mut loop_ = WinitLoop::new(WindowMode::Windowed, std::sync::Arc::new(present), stats);
        assert!(!loop_.should_close());
        assert!(loop_.poll_events().is_ok());
    }

    #[test]
    fn window_mode_variants() {
        let _w = WindowMode::Windowed;
        let _f = WindowMode::Fullscreen;
    }
}
