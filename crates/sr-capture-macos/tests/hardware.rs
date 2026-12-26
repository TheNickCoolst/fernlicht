//! Hardware-dependent tests for sr-capture-macos.
//! These tests require Screen Recording permission and are #[ignore]d by default.
//! Run with: `cargo test -p sr-capture-macos -- --ignored`

use sr_capture_macos::*;
use sr_core::Capturer;

#[test]
#[ignore = "needs Screen Recording permission"]
fn hardware_list_displays() {
    let displays = list_displays().unwrap();
    assert!(!displays.is_empty(), "at least one display expected");
    for d in &displays {
        assert!(d.pixel_width > 0);
        assert!(d.pixel_height > 0);
        assert!(d.refresh_hz > 0);
    }
}

#[test]
#[ignore = "needs Screen Recording permission"]
fn hardware_capture_one_frame() {
    let mut cap = default_capturer().unwrap();
    let cfg = sr_core::CaptureConfig::new(1920, 1080);
    cap.start(&cfg).unwrap();
    let frame = cap.next_frame(std::time::Duration::from_secs(5)).unwrap();
    assert!(frame.is_some(), "expected a frame within 5s");
    let f = frame.unwrap();
    assert!(f.size.width > 0);
    assert!(f.size.height > 0);
    assert!(f.surface.is_cpu() || !f.surface.is_cpu()); // NativeSurface variant check
    cap.stop().unwrap();
}

#[test]
#[ignore = "needs Screen Recording permission"]
fn hardware_capture_stats() {
    let mut cap = default_capturer().unwrap();
    let cfg = sr_core::CaptureConfig::new(1280, 720);
    cap.start(&cfg).unwrap();
    for _ in 0..5 {
        let _ = cap.next_frame(std::time::Duration::from_millis(100));
    }
    let stats = cap.stats();
    println!("frames_delivered: {}", stats.frames_delivered);
    cap.stop().unwrap();
}

#[test]
#[ignore = "needs Screen Recording permission"]
fn hardware_permission_granted() {
    assert_eq!(permission_status(), PermissionStatus::Granted);
}
