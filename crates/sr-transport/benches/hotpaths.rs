//! Hot-path benchmark for `sr-transport`.
//!
//! Run with: `cargo run --release --bench hotpaths -p sr-transport`
//! (or `cargo bench -p sr-transport`).

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sr_transport::{
    BufferPool, DatagramSocket, Header, Kind, Pacer, Stages, Transport, TransportConfig,
    FLAG_KEYFRAME, FLAG_LAST, HEADER_LEN,
};

struct NullSocket {
    sent: AtomicUsize,
}
impl NullSocket {
    fn new() -> Self {
        Self {
            sent: AtomicUsize::new(0),
        }
    }
}
impl DatagramSocket for NullSocket {
    fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
        self.sent.fetch_add(1, Ordering::Relaxed);
        Ok(buf.len())
    }
    fn recv(&self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "none"))
    }
}

struct ScriptedSocket {
    recv_queue: Mutex<Vec<Vec<u8>>>,
}
impl ScriptedSocket {
    fn new() -> Self {
        Self {
            recv_queue: Mutex::new(Vec::new()),
        }
    }
    fn push(&self, data: Vec<u8>) {
        self.recv_queue.lock().unwrap().push(data);
    }
}
impl DatagramSocket for ScriptedSocket {
    fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
    fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut q = self.recv_queue.lock().unwrap();
        if let Some(pkt) = q.pop() {
            // pop from end for O(1); order not important for throughput
            let n = pkt.len().min(buf.len());
            buf[..n].copy_from_slice(&pkt[..n]);
            Ok(n)
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "none"))
        }
    }
}

fn make_video_packet(frame_id: u32, frag_index: u16, frag_count: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; HEADER_LEN + payload.len()];
    let mut h = Header {
        kind: Kind::Video,
        flags: 0,
        seq: 1,
        frame_id,
        pts_us: 42,
        frag_index,
        frag_count,
        payload_len: payload.len() as u16,
        aux: 0,
    };
    if frag_index == frag_count - 1 {
        h.flags |= FLAG_LAST;
    }
    if frag_index == 0 {
        h.flags |= FLAG_KEYFRAME;
    }
    h.encode(&mut buf);
    buf[HEADER_LEN..].copy_from_slice(payload);
    buf
}

fn main() {
    // Header encode/decode
    let h = Header {
        kind: Kind::Video,
        flags: FLAG_KEYFRAME | FLAG_LAST,
        seq: 42,
        frame_id: 7,
        pts_us: 123_456_789,
        frag_index: 3,
        frag_count: 10,
        payload_len: 1150,
        aux: 2,
    };
    let mut buf = [0u8; HEADER_LEN];
    let iters = 5_000_000u64;
    let start = Instant::now();
    for _ in 0..iters {
        h.encode(black_box(&mut buf));
        black_box(Header::decode(&buf));
    }
    let us = start.elapsed().as_micros() as f64 / iters as f64;
    println!("header_encode_decode   {us:.4} us/op");

    // BufferPool checkout
    let pool = BufferPool::new(64);
    let start = Instant::now();
    for _ in 0..iters {
        let b = pool.checkout(1200);
        black_box(b.len());
        drop(b);
    }
    let us = start.elapsed().as_micros() as f64 / iters as f64;
    println!("buffer_checkout        {us:.4} us/op");

    // Pacer
    let mut pacer = Pacer::new(20_000_000, 4096, 5000, 0);
    let start = Instant::now();
    for i in 0..iters {
        pacer.refill(i);
        black_box(pacer.can_send(i, 1200, i));
        pacer.consume(1200);
    }
    let us = start.elapsed().as_micros() as f64 / iters as f64;
    println!("pacer_refill_can_send  {us:.4} us/op");

    // Send path: small frame (1 fragment)
    let sock = Arc::new(NullSocket::new());
    let cfg = TransportConfig::default();
    let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
    let frame = vec![0u8; 1200];
    let n = 200_000u32;
    let start = Instant::now();
    for i in 0..n {
        let _ = t
            .sender()
            .send_video_frame(i as u64 * 1000, i, 0, false, &frame);
    }
    let elapsed = start.elapsed();
    println!(
        "send_video_1frag       {:.2} us/frame  {:.0} frames/s",
        elapsed.as_micros() as f64 / n as f64,
        n as f64 / elapsed.as_secs_f64()
    );
    t.shutdown();

    // Send path: large frame
    let sock = Arc::new(NullSocket::new());
    let cfg = TransportConfig::default();
    let mut t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
    let frame = vec![0u8; 64 * 1024];
    let n = 2_000u32;
    let start = Instant::now();
    for i in 0..n {
        let _ = t
            .sender()
            .send_video_frame(i as u64 * 1000, i, 0, i % 30 == 0, &frame);
    }
    let elapsed = start.elapsed();
    println!(
        "send_video_64k         {:.2} us/frame  {:.0} frames/s  ({} packets)",
        elapsed.as_micros() as f64 / n as f64,
        n as f64 / elapsed.as_secs_f64(),
        sock.sent.load(Ordering::Relaxed)
    );
    t.shutdown();

    // Receive path: reassembly of many single-fragment frames
    let sock = Arc::new(ScriptedSocket::new());
    let cfg = TransportConfig::default();
    let t = Transport::from_socket(sock.clone(), cfg, Stages::default(), None).unwrap();
    let m = 50_000u32;
    for i in 0..m {
        sock.push(make_video_packet(i, 0, 1, &[0xAB; 100]));
    }
    let start = Instant::now();
    while t.poll_events().len() < m as usize {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let elapsed = start.elapsed();
    println!(
        "recv_reassemble_1frag  {:.2} us/frame  {:.0} frames/s",
        elapsed.as_micros() as f64 / m as f64,
        m as f64 / elapsed.as_secs_f64()
    );
    t.shutdown();
}
