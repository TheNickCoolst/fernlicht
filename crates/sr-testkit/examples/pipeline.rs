use std::time::Instant;

use sr_core::CaptureConfig;
use sr_testkit::e2e::run_pipeline;
use sr_testkit::netsim::ImpairmentConfig;

fn main() {
    let cfg = CaptureConfig {
        width: 320,
        height: 240,
        fps: 60,
        ..Default::default()
    };
    let frames = 120u32;
    let start = Instant::now();
    let report = run_pipeline(cfg, ImpairmentConfig::default(), 42, frames).unwrap();
    let elapsed = start.elapsed();
    let fps = report.captured as f64 / elapsed.as_secs_f64();
    println!("captured: {}", report.captured);
    println!("decoded: {}", report.decoded);
    println!("dropped: {}", report.dropped);
    println!("elapsed: {:.3}s", elapsed.as_secs_f64());
    println!("throughput: {:.1} frames/s", fps);
    println!("latency: {}", report.latency.summary());
}
