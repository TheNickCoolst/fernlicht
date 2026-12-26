//! Loopback pipeline scaffolding: capture → encode → netsim → decode → metrics.

use std::sync::Arc;
use std::time::Duration;

use sr_core::{
    CaptureConfig, Capturer, Codec, DecoderConfig, EncoderConfig, PixelFormat, Result,
    VideoDecoder, VideoEncoder,
};

use crate::fakes::{FakeCapturer, FakeDecoder, FakeEncoder, ManualClock};
use crate::metrics::LatencyHistogram;
use crate::netsim::{ImpairmentConfig, Netsim};

/// Summary of a pipeline run.
#[derive(Debug, Clone)]
pub struct PipelineReport {
    /// Frames captured.
    pub captured: u32,
    /// Frames successfully decoded.
    pub decoded: u32,
    /// Frames dropped by the netsim.
    pub dropped: u64,
    /// Latency histogram of decoded frames.
    pub latency: LatencyHistogram,
}

/// Run `frames` frames through capture → encode → netsim → decode.
///
/// # Examples
///
/// ```
/// use sr_core::CaptureConfig;
/// use sr_testkit::e2e::run_pipeline;
/// use sr_testkit::netsim::ImpairmentConfig;
/// let cfg = CaptureConfig { width: 16, height: 16, fps: 30, ..Default::default() };
/// let report = run_pipeline(cfg, ImpairmentConfig::default(), 1, 4).unwrap();
/// assert!(report.captured > 0);
/// ```
pub fn run_pipeline(
    capture_cfg: CaptureConfig,
    impairment: ImpairmentConfig,
    seed: u64,
    frames: u32,
) -> Result<PipelineReport> {
    let clock = Arc::new(ManualClock::new(0));
    let mut cap = FakeCapturer::new_manual(capture_cfg.clone(), clock.clone());
    cap.start(&capture_cfg)?;
    let mut enc = FakeEncoder::new();
    let mut ecfg = EncoderConfig::new(
        Codec::H264,
        capture_cfg.width,
        capture_cfg.height,
        capture_cfg.fps,
        4000,
    );
    ecfg.pixel_format = PixelFormat::Bgra8;
    enc.configure(&ecfg)?;
    let mut dec = FakeDecoder::new();
    dec.configure(&DecoderConfig::new(
        Codec::H264,
        capture_cfg.width,
        capture_cfg.height,
        capture_cfg.fps,
    ))?;
    let mut sim = Netsim::new(impairment, seed);
    let mut latency = LatencyHistogram::new();
    let mut captured = 0u32;
    let mut decoded = 0u32;
    let interval_us = (1_000_000u64 / capture_cfg.fps as u64).max(1);
    for i in 0..frames {
        let t = i as u64 * interval_us;
        clock.set_us(t);
        let frame = match cap.next_frame(Duration::from_millis(10))? {
            Some(f) => f,
            None => continue,
        };
        captured += 1;
        let enc_frame = match enc.encode(&frame, i == 0)? {
            Some(e) => e,
            None => continue,
        };
        let deliveries = sim.send(t, &enc_frame.data);
        if deliveries.is_empty() {
            continue;
        }
        let mut max_due = t;
        for d in &deliveries {
            if d.at_us > max_due {
                max_due = d.at_us;
            }
        }
        let polled = sim.poll(max_due);
        for p in polled {
            if let Some(dec_frame) = dec.decode(&p.bytes, p.at_us)? {
                decoded += 1;
                let age = p.at_us.saturating_sub(dec_frame.pts_us);
                latency.record_us(age);
            }
        }
    }
    let stats = sim.stats();
    Ok(PipelineReport {
        captured,
        decoded,
        dropped: stats.dropped_loss + stats.dropped_overflow,
        latency,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netsim::ImpairmentConfig;
    use sr_core::CaptureConfig;

    #[test]
    fn pipeline_runs_with_perfect_link() {
        let cfg = CaptureConfig {
            width: 64,
            height: 48,
            fps: 60,
            ..Default::default()
        };
        let report = run_pipeline(cfg, ImpairmentConfig::default(), 1, 10).unwrap();
        assert!(report.captured > 0);
        assert_eq!(report.decoded, report.captured);
        assert_eq!(report.dropped, 0);
    }

    #[test]
    fn pipeline_with_loss() {
        let cfg = CaptureConfig {
            width: 64,
            height: 48,
            fps: 60,
            ..Default::default()
        };
        let imp = ImpairmentConfig {
            loss: 0.2,
            ..Default::default()
        };
        let report = run_pipeline(cfg, imp, 2, 50).unwrap();
        assert!(report.decoded <= report.captured);
    }

    #[test]
    fn pipeline_with_jitter_reports_latency() {
        let cfg = CaptureConfig {
            width: 64,
            height: 48,
            fps: 60,
            ..Default::default()
        };
        let imp = ImpairmentConfig {
            delay_ms: 5.0,
            jitter_ms: 2.0,
            ..Default::default()
        };
        let report = run_pipeline(cfg, imp, 7, 20).unwrap();
        assert!(report.captured > 0);
        assert!(report.latency.count() <= report.decoded as u64);
    }

    #[test]
    fn pipeline_throughput_all_frames() {
        let cfg = CaptureConfig {
            width: 32,
            height: 32,
            fps: 120,
            ..Default::default()
        };
        let report = run_pipeline(cfg, ImpairmentConfig::default(), 9, 60).unwrap();
        assert_eq!(report.captured, 60);
        assert_eq!(report.decoded, 60);
        assert_eq!(report.dropped, 0);
    }

    #[test]
    fn pipeline_loss_reports_drops_and_latency() {
        let cfg = CaptureConfig {
            width: 64,
            height: 48,
            fps: 60,
            ..Default::default()
        };
        let imp = ImpairmentConfig {
            delay_ms: 5.0,
            jitter_ms: 2.0,
            loss: 0.05,
            ..Default::default()
        };
        let report = run_pipeline(cfg, imp, 11, 100).unwrap();
        assert!(report.captured > 0);
        // With 5% loss some frames may be dropped; decoded <= captured.
        assert!(report.decoded <= report.captured);
        // Latency samples, when present, stay within a sane bound (delay + jitter).
        if report.latency.count() > 0 {
            assert!(
                report.latency.max_us() <= 20_000,
                "max latency {}us",
                report.latency.max_us()
            );
            assert!(report.latency.mean_us() >= 4_000.0);
        }
    }

    #[test]
    fn pipeline_zero_frames_returns_empty_report() {
        let cfg = CaptureConfig {
            width: 16,
            height: 16,
            fps: 30,
            ..Default::default()
        };
        let report = run_pipeline(cfg, ImpairmentConfig::default(), 1, 0).unwrap();
        assert_eq!(report.captured, 0);
        assert_eq!(report.decoded, 0);
        assert_eq!(report.dropped, 0);
        assert_eq!(report.latency.count(), 0);
    }

    #[test]
    fn pipeline_heavy_loss_still_decodes_some() {
        let cfg = CaptureConfig {
            width: 16,
            height: 16,
            fps: 30,
            ..Default::default()
        };
        let imp = ImpairmentConfig {
            loss: 0.3,
            ..Default::default()
        };
        let report = run_pipeline(cfg, imp, 3, 80).unwrap();
        assert!(report.decoded > 0);
        assert!(report.dropped > 0);
    }

    #[test]
    #[ignore]
    fn bench_pipeline_throughput() {
        let cfg = CaptureConfig {
            width: 1920,
            height: 1080,
            fps: 60,
            ..Default::default()
        };
        let frames = 120u32;
        let t = std::time::Instant::now();
        let report = run_pipeline(cfg, ImpairmentConfig::default(), 42, frames).unwrap();
        let elapsed = t.elapsed();
        let fps = report.decoded as f64 / elapsed.as_secs_f64();
        println!(
            "pipeline throughput: captured={} decoded={} in {:?} = {:.1} fps",
            report.captured, report.decoded, elapsed, fps
        );
        assert_eq!(report.decoded, frames);
    }
}
