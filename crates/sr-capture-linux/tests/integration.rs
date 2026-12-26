use sr_capture_linux::{cursor, damage, Rect, Resolution};

#[test]
fn damage_helpers_roundtrip() {
    let bounds = Rect::new(0, 0, 10, 10);
    let rects = [Rect::new(2, 2, 3, 3), Rect::new(5, 5, 2, 2)];
    let mut out = Vec::new();
    damage::sanitize_into(&rects, &bounds, &mut out);
    damage::coalesce_inplace(&mut out);
    assert!(!out.is_empty());
    assert!(damage::is_full_frame(&[], Resolution::new(10, 10)));
}

#[test]
fn cursor_normalize_basic() {
    assert_eq!(cursor::normalize(0, 0, 100, 100), (0, 0));
    assert_eq!(cursor::normalize(100, 100, 100, 100), (65535, 65535));
}

#[cfg(target_os = "linux")]
#[test]
fn select_display_and_fps() {
    let displays = vec![sr_capture_linux::DisplayInfo {
        id: 1,
        name: "a".into(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        primary: true,
    }];
    assert_eq!(sr_capture_linux::select_display(&displays, 1), Some(0));
    assert_eq!(sr_capture_linux::preferred_fps(&displays), 60);
}

#[cfg(target_os = "linux")]
#[test]
fn pipewire_availability_does_not_panic() {
    let _ = sr_capture_linux::pipewire::is_available();
    let _ = sr_capture_linux::pipewire::probe();
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_select_node_helper() {
    use sr_capture_linux::wayland::select_node;
    assert_eq!(select_node(&[1, 2, 3], 2), Some(2));
    assert_eq!(select_node(&[1, 2, 3], 0), Some(1));
    assert_eq!(select_node(&[], 1), None);
}

#[cfg(target_os = "linux")]
#[test]
fn pipewire_descriptor_validation() {
    use smallvec::smallvec;
    let good = sr_capture_linux::pipewire::PipeWireFrameDescriptor {
        fds: smallvec![1],
        offsets: smallvec![0],
        strides: smallvec![4],
        modifier: 0,
        width: 2,
        height: 2,
    };
    assert!(good.validate());
}
