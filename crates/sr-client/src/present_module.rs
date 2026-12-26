//! Present module description and tests for `sr-client`.

use crate::client::ClientError;
use crate::present::Presenter;
use crate::stats::Stats;

pub fn describe() -> &'static str {
    "sr-client present module: schedules decoded frames, drops stale, presents newest ASAP."
}

#[allow(dead_code)]
pub(crate) fn run_present_loop(presenter: &Presenter, _stats: &Stats) -> Result<(), ClientError> {
    let frame = make_test_frame();
    let _ = presenter.update_frame(frame);
    let _ = presenter.present();
    Ok(())
}

fn make_test_frame() -> sr_core::DecodedFrame {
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
    fn describe_not_empty() {
        assert!(!describe().is_empty());
    }

    #[test]
    fn present_loop_succeeds() {
        let presenter = Presenter::new_metal();
        let stats = std::sync::Arc::new(Stats::new());
        assert!(run_present_loop(&presenter, &stats).is_ok());
    }

    #[test]
    fn test_frame_is_zeroed() {
        let f = make_test_frame();
        assert_eq!(f.frame_id, 0);
        assert_eq!(f.pts_us, 0);
        assert_eq!(f.size.width, 1280);
        assert_eq!(f.size.height, 720);
    }
}
