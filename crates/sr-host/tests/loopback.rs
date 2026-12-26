//! Integration tests for the loopback session (binary library surface).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sr_host::config::Config;
use sr_host::session::run_loopback;

fn fast_config() -> Config {
    Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 120,
        fps: 120,
        ..Config::default()
    }
}

#[test]
fn loopback_stops_when_flag_is_set() {
    let cfg = fast_config();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let t = std::thread::spawn(move || run_loopback(&cfg, &stop2));
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    let res = t.join().expect("thread must not panic");
    assert!(res.is_ok(), "loopback returned error: {:?}", res.err());
}

#[test]
fn loopback_static_pattern_runs() {
    let mut cfg = fast_config();
    cfg.pattern_static = true;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let t = std::thread::spawn(move || run_loopback(&cfg, &stop2));
    std::thread::sleep(Duration::from_millis(150));
    stop.store(true, Ordering::SeqCst);
    assert!(t.join().unwrap().is_ok());
}

#[test]
fn loopback_with_stats_prints_window() {
    let mut cfg = fast_config();
    cfg.stats = true;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let t = std::thread::spawn(move || run_loopback(&cfg, &stop2));
    std::thread::sleep(Duration::from_millis(2200));
    stop.store(true, Ordering::SeqCst);
    assert!(t.join().unwrap().is_ok());
}
