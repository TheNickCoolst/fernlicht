//! Hot-path benchmark for `sr-host`.
//! Run with: `cargo run --release --bench hotpaths -p sr-host`
//!
//! The benchmark covers the per-frame and per-packet work the host does
//! itself: receive ring push/pop, stats recording, adaptive feedback and
//! resolution policy updates, control event handling and the synthetic
//! pattern capture/encode path used by tests and `--test-pattern`.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sr_core::{
    CaptureConfig, Capturer, EncoderConfig, InputEvent, InputInjector, MouseButton, Resolution,
    VideoEncoder,
};
use sr_host::adaptive::{AdaptiveConfig, AdaptiveQuality, FeedbackSample};
use sr_host::pattern::{PatternCapturer, PatternEncoder};
use sr_host::pipeline::EncControl;
use sr_host::resolution::{required_kbps, ResolutionPolicy, ResolutionPolicyConfig};
use sr_host::ring::Ring;
use sr_host::stats::Stats;
use sr_host::transport::EventHandler;
use sr_proto::control::ControlMessage;
use sr_proto::input::{InputBatch, InputPacket};

fn time_iters(iters: u64, mut f: impl FnMut()) -> f64 {
    for _ in 0..200 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    iters as f64 / elapsed / 1e6
}

fn report(name: &str, mops: f64) {
    let ns = if mops > 0.0 {
        1000.0 / mops
    } else {
        f64::INFINITY
    };
    println!("{name:<32} {mops:9.3} Mops/s  {ns:9.1} ns/op");
}

struct NoopInjector;
impl InputInjector for NoopInjector {
    fn inject(&mut self, _event: &InputEvent) -> sr_core::Result<()> {
        Ok(())
    }
}

fn main() {
    // --- Ring: push when empty (no waiter) + try_pop ---
    let ring: Ring<u32> = Ring::new(256);
    let mops = time_iters(2_000_000, || {
        black_box(ring.push(1)).ok();
        black_box(ring.try_pop());
    });
    report("ring_push_pop_no_waiter", mops);

    // --- Ring: full ring overwrite (steady-state input queue) ---
    let ring: Ring<u32> = Ring::new(64);
    for i in 0..64 {
        let _ = ring.push(i);
    }
    let mops = time_iters(2_000_000, || {
        black_box(ring.push(7)).ok();
        black_box(ring.try_pop());
    });
    report("ring_push_pop_full", mops);

    // --- Ring: push with a blocked waiter on another thread ---
    let ring: Arc<Ring<u32>> = Arc::new(Ring::new(1));
    {
        let r = Arc::clone(&ring);
        std::thread::spawn(move || loop {
            if r.pop().is_none() {
                break;
            }
        });
    }
    // Push while a consumer drains; measures the notify path.
    let mops = time_iters(500_000, || {
        black_box(ring.push(1)).ok();
        std::thread::yield_now();
    });
    ring.close();
    report("ring_push_with_waiter", mops);

    // --- Stats: per-frame recording (encoded + keyframe + sent) ---
    let stats = Stats::new();
    let mops = time_iters(2_000_000, || {
        stats.record_encoded(1200, 850);
        if black_box(false) {
            stats.record_keyframe();
        }
        stats.record_sent(42);
    });
    report("stats_record_frame", mops);

    // --- Stats: snapshot at stats interval ---
    let stats = Stats::new();
    let mut now = 0u64;
    let mops = time_iters(200_000, || {
        now += 2_000_000;
        black_box(stats.snapshot(now));
        black_box(stats.latency());
    });
    report("stats_snapshot_and_latency", mops);

    // --- Adaptive feedback in the mid band (no command) ---
    let mut adaptive = AdaptiveQuality::new(AdaptiveConfig::default(), 8_000, 60);
    let mid = FeedbackSample {
        loss_permille: 20,
        rtt_ms: 15,
    };
    let mops = time_iters(5_000_000, || {
        black_box(adaptive.on_feedback(black_box(&mid)));
    });
    report("adaptive_feedback_mid", mops);

    // --- Adaptive feedback with reduction (hysteresis fires) ---
    let mut adaptive = AdaptiveQuality::new(AdaptiveConfig::default(), 8_000, 60);
    let high = FeedbackSample {
        loss_permille: 120,
        rtt_ms: 40,
    };
    let mops = time_iters(2_000_000, || {
        black_box(adaptive.on_feedback(black_box(&high)));
    });
    report("adaptive_feedback_high", mops);

    // --- Resolution policy: on_sample in same band (common case) ---
    let mut policy = ResolutionPolicy::new(ResolutionPolicyConfig::new(1920, 1080));
    let mops = time_iters(5_000_000, || {
        black_box(policy.on_sample(black_box(12_000), black_box(60)));
    });
    report("resolution_on_sample", mops);

    // --- Resolution policy: target_index scan ---
    let policy = ResolutionPolicy::new(ResolutionPolicyConfig::new(1920, 1080));
    let mops = time_iters(5_000_000, || {
        black_box(policy.target_index(black_box(4_000), black_box(60)));
    });
    report("resolution_target_index", mops);

    // --- required_kbps ---
    let res = Resolution::new(1920, 1080);
    let mops = time_iters(10_000_000, || {
        black_box(required_kbps(black_box(res), black_box(60), black_box(90)));
    });
    report("required_kbps", mops);

    // --- Control event handling (keyframe request) ---
    let control = EncControl::new(12_000, 60);
    let mut handler = EventHandler::new();
    let msg = ControlMessage::KeyframeRequest { stream_id: 0 };
    let mut cbuf = [0u8; 64];
    let n = msg.encode(&mut cbuf).unwrap();
    let mops = time_iters(2_000_000, || {
        handler.handle_control(black_box(&cbuf[..n]), &control);
    });
    report("control_keyframe_event", mops);

    // --- Input event handling: first batch injects ---
    let mut inj = NoopInjector;
    let mut seq = 1u32;
    let batch_at = |seq: u32| {
        let packet = InputPacket {
            batches: vec![InputBatch {
                seq,
                events: vec![
                    InputEvent::MouseMoveAbs { x: 100, y: 200 },
                    InputEvent::MouseButton {
                        btn: MouseButton::Left,
                        down: true,
                    },
                ],
            }],
        };
        let mut buf = vec![0u8; packet.encoded_len()];
        let n = packet.encode(&mut buf).unwrap();
        buf.truncate(n);
        buf
    };
    let packets: Vec<Vec<u8>> = (1..=64).map(batch_at).collect();
    let mops = time_iters(1_000_000, || {
        let p = &packets[(seq as usize) & 63];
        seq = seq.wrapping_add(1);
        let mut h = EventHandler::new();
        h.handle_input(p, &mut inj);
    });
    report("input_event_decode_inject", mops);

    // --- Input event handling: duplicate batch (dedupe fast path) ---
    let mut h = EventHandler::new();
    let pkt = batch_at(1);
    h.handle_input(&pkt, &mut inj); // establish seq 1
    let mops = time_iters(2_000_000, || {
        h.handle_input(black_box(&pkt), &mut inj);
    });
    report("input_event_duplicate", mops);

    // --- Pattern capture: 1280x720 moving frame (draw + copy, no pacing) ---
    let mut cap = PatternCapturer::new(1280, 720, 240, false);
    cap.start(&CaptureConfig::new(1280, 720)).unwrap();
    let mut id = 0u32;
    let mops = time_iters(2_000, || {
        let f = cap.render_frame(id).unwrap();
        id = id.wrapping_add(1);
        black_box(f);
    });
    let _ = cap.stop();
    report("pattern_capture_1280x720", mops);

    // --- Pattern encoder: 160x120 header frame ---
    let mut cap = PatternCapturer::new(160, 120, 60, false);
    cap.start(&CaptureConfig::new(160, 120)).unwrap();
    let frame = cap.next_frame(Duration::from_millis(100)).unwrap().unwrap();
    let mut enc = PatternEncoder::new();
    enc.configure(&EncoderConfig::new(
        sr_core::Codec::H264,
        160,
        120,
        60,
        12_000,
    ))
    .unwrap();
    let mops = time_iters(1_000_000, || {
        let r = enc.encode(black_box(&frame), false).unwrap();
        black_box(r);
    });
    report("pattern_encode", mops);
}
