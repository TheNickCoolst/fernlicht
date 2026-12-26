//! Hot-path benchmarks and stand-alone timing probes for `sr-client`.
//! Criterion harness: `cargo bench -p sr-client -- benches/hotpaths.rs`
//! Standalone probe: `cargo run --example hotpaths_probe` (when added later).

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use std::time::Duration;

criterion_group!(benches, jitter_push_pop, main_loop_poll);
criterion_main!(benches);

fn jitter_push_pop(c: &mut Criterion) {
    c.bench_function("jitter_push_pop", |b| {
        b.iter_batched(
            || {
                let frames: Vec<Vec<u8>> = (0..50).map(|i| vec![i as u8; 1920]).collect();
                let buf = sr_audio::JitterBuffer::new(50, 6);
                (buf, frames)
            },
            |t| {
                let mut buf = t.0;
                let frames = &t.1;
                for f in frames {
                    let _ = buf.push(sr_audio::JitterFrame {
                        seq: 0,
                        pts_us: 0,
                        data: f.clone(),
                    });
                }
                for _ in 0..frames.len() {
                    let _ = buf.pop();
                }
            },
            BatchSize::SmallInput,
        );
    });
}

fn main_loop_poll(c: &mut Criterion) {
    c.bench_function("main_loop_poll", |b| {
        b.iter_batched(
            || (Duration::from_millis(5),),
            |t| {
                let sleep = t.0;
                std::thread::sleep(sleep);
            },
            BatchSize::SmallInput,
        );
    });
}
