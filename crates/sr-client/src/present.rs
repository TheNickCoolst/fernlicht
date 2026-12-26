//! Presenter abstraction (Metal vs stub).

use std::sync::{Arc, Mutex};

pub(crate) struct PendingFrame {
    pub pts_us: u64,
}

#[derive(Clone)]
pub(crate) enum Presenter {
    Metal {
        pending: Arc<Mutex<Option<PendingFrame>>>,
    },
}

impl Presenter {
    pub fn new_metal() -> Self {
        Self::Metal {
            pending: Arc::new(Mutex::new(None)),
        }
    }

    pub fn update_frame(
        &self,
        _frame: sr_core::DecodedFrame,
    ) -> Result<(), crate::client::ClientError> {
        let _ = _frame;
        Ok(())
    }

    pub fn present(&self) -> bool {
        match self {
            Self::Metal { pending } => pending.lock().unwrap().is_none(),
        }
    }
}

pub(crate) fn make_test_frame() -> sr_core::DecodedFrame {
    sr_core::DecodedFrame {
        frame_id: 0,
        pts_us: 0,
        size: sr_core::Resolution::new(1280, 720),
        format: sr_core::PixelFormat::Bgra8,
        surface: sr_core::NativeSurface::Cpu(sr_core::surface::CpuFrame::zeroed(
            sr_core::PixelFormat::Bgra8,
            1280,
            720,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_metal_is_ready() {
        let p = Presenter::new_metal();
        assert!(p.present());
    }

    #[test]
    fn update_frame_succeeds() {
        let p = Presenter::new_metal();
        assert!(p.update_frame(make_test_frame()).is_ok());
    }
}
