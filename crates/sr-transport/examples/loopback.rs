use std::net::SocketAddr;
use std::time::{Duration, Instant};

use sr_transport::{Stages, Transport, TransportConfig};

fn main() {
    let host: SocketAddr = "127.0.0.1:49190".parse().unwrap();
    let peer: SocketAddr = "127.0.0.1:49191".parse().unwrap();

    let cfg = TransportConfig::default();
    let mut sender =
        Transport::bind(host, peer, cfg.clone(), Stages::with_bitrate(4000), None).unwrap();
    let receiver = Transport::bind(peer, host, cfg, Stages::with_bitrate(4000), None).unwrap();

    let frame = vec![0u8; 64 * 1024];
    let count = 200u32;
    let start = Instant::now();
    for i in 0..count {
        let _ = sender
            .sender()
            .send_video_frame(i as u64 * 1000, i, 0, i % 30 == 0, &frame);
    }
    // wait for delivery
    std::thread::sleep(Duration::from_millis(200));
    let elapsed = start.elapsed();
    let bytes = count as usize * frame.len();
    let mbps = (bytes as f64 * 8.0) / elapsed.as_secs_f64() / 1_000_000.0;
    println!(
        "sent {} frames ({} bytes) in {:.3}s",
        count,
        bytes,
        elapsed.as_secs_f64()
    );
    println!("throughput: {:.2} Mbps", mbps);
    println!("rtt: {} us", sender.rtt_us());
    println!("receiver events polled: {}", receiver.poll_events().len());
    sender.shutdown();
    // receiver drops
    drop(receiver);
}
