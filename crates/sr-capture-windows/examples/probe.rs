//! Capture probe: list displays and capture one frame (Windows only).

fn main() {
    #[cfg(target_os = "windows")]
    {
        use sr_capture_windows::{list_displays, WindowsCaptureConfig, WindowsCapturer};
        use sr_core::Capturer;
        use std::time::Duration;

        println!("displays:");
        match list_displays() {
            Ok(ds) => {
                for d in &ds {
                    println!(
                        "  {} {} ({}x{} at {},{}) primary={}",
                        d.id, d.name, d.width, d.height, d.x, d.y, d.is_primary
                    );
                }
            }
            Err(e) => {
                eprintln!("list_displays failed: {e}");
                return;
            }
        }

        let mut capturer = WindowsCapturer::with_config(WindowsCaptureConfig::default());
        let cfg = sr_core::CaptureConfig::default();
        if let Err(e) = capturer.start(&cfg) {
            eprintln!("start failed: {e}");
            return;
        }
        match capturer.next_frame(Duration::from_secs(2)) {
            Ok(Some(f)) => println!(
                "captured frame {}x{} pts={}us damage={:?}",
                f.size.width, f.size.height, f.pts_us, f.damage
            ),
            Ok(None) => println!("no frame (timeout)"),
            Err(e) => eprintln!("capture failed: {e}"),
        }
        let _ = capturer.stop();
        println!("stats: {:?}", capturer.stats());
        #[cfg(unix)]
        let pid = std::process::id();
        #[cfg(unix)]
        {
            if let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "rss=,%cpu=", "-p", &pid.to_string()])
                .output()
            {
                println!(
                    "self pid={} ps(rss_kib,cpu%): {}",
                    pid,
                    String::from_utf8_lossy(&out.stdout).trim()
                );
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        println!("sr-capture-windows probe requires Windows");
    }
}
