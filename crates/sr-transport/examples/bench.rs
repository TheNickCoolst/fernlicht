use std::time::Instant;

use sr_transport::{Stages, Transport, TransportConfig};

fn main() {
    let host: std::net::SocketAddr = "127.0.0.1:49192".parse().unwrap();
    let peer: std::net::SocketAddr = "127.0.0.1:49193".parse().unwrap();
    let cfg = TransportConfig::default();
    let mut t = Transport::bind(host, peer, cfg, Stages::with_bitrate(4000), None).unwrap();
    let frame = vec![0u8; 1200];
    let n = 10_000u32;
    let start = Instant::now();
    for i in 0..n {
        let _ = t
            .sender()
            .send_video_frame(i as u64 * 1000, i, 0, false, &frame);
    }
    let elapsed = start.elapsed();
    let per_frame_us = elapsed.as_micros() as f64 / n as f64;
    let pps = n as f64 / elapsed.as_secs_f64();
    println!("frames: {}", n);
    println!("elapsed: {:.3}s", elapsed.as_secs_f64());
    println!("us per frame: {:.2}", per_frame_us);
    println!("packets/s: {:.0}", pps);
    t.shutdown();
}
