//! Example: exercise sr-proto encode/decode round trips and print stats.
//!
//! Run with: `cargo run -p sr-proto --example roundtrip --release`

use std::time::Instant;

use sr_proto::audio::AudioPacket;
use sr_proto::control::ControlMessage;
use sr_proto::cursor::CursorPosition;
use sr_proto::feedback::{PacketStatus, ReceiverReport};
use sr_proto::header::Header;
use sr_proto::input::{InputBatch, InputPacket};
use sr_proto::nack::Nack;
use sr_proto::ping::Ping;
use sr_proto::rumble::{Rumble, RumblePacket};
use sr_proto::video::VideoFragment;
use sr_proto::InputEvent;

fn main() {
    let iters = 200_000usize;

    // Header
    let h = Header {
        version: 1,
        packet_type: 1,
        flags: 0,
        session_id: 7,
        seq: 1,
        timestamp_us: 1000,
    };
    let mut buf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = h.encode(&mut buf);
        let _ = Header::decode(&buf);
    }
    report("header", iters, t.elapsed());

    // VideoFragment
    let data = vec![42u8; 1130];
    let vf = VideoFragment {
        stream_id: 1,
        frame_id: 7,
        pts_us: 1000,
        orig_len: 100000,
        frag_index: 0,
        frag_count: 89,
        frag_offset: 0,
        fec_group_id: 1,
        fec_shard_index: 0,
        fec_data_count: 4,
        fec_parity_count: 1,
        data: &data,
    };
    let mut vbuf = vec![0u8; 1200];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = vf.encode(&mut vbuf);
        let _ = VideoFragment::decode(&vbuf);
    }
    report("video_fragment", iters, t.elapsed());

    // AudioPacket
    let ap = AudioPacket {
        audio_seq: 1,
        pts_us: 1000,
        payload: &[1u8, 2, 3, 4, 5],
    };
    let mut abuf = vec![0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = ap.encode(&mut abuf);
        let _ = AudioPacket::decode(&abuf);
    }
    report("audio", iters, t.elapsed());

    // InputPacket
    let ip = InputPacket {
        batches: vec![InputBatch {
            seq: 1,
            events: vec![InputEvent::MouseMoveAbs { x: 100, y: 200 }],
        }],
    };
    let mut ibuf = vec![0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = ip.encode(&mut ibuf);
        let _ = InputPacket::decode(&ibuf);
    }
    report("input", iters, t.elapsed());

    // ControlMessage
    let cm = ControlMessage::KeyframeRequest { stream_id: 1 };
    let mut cbuf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let n = cm.encode(&mut cbuf).unwrap();
        let _ = ControlMessage::decode(&cbuf[..n]);
    }
    report("control", iters, t.elapsed());

    // ReceiverReport
    let rr = ReceiverReport {
        base_seq: 1,
        feedback_seq: 1,
        recv_time_us: 1000,
        statuses: vec![
            PacketStatus {
                received: true,
                delta_250us: 4
            };
            64
        ],
    };
    let mut rbuf = vec![0u8; 4096];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = rr.encode(&mut rbuf);
        let _ = ReceiverReport::decode(&rbuf);
    }
    report("feedback", iters, t.elapsed());

    // RumblePacket
    let rp = RumblePacket {
        gamepad_id: 1,
        rumble: Rumble {
            weak_left: 32767,
            weak_right: 16383,
            strong_left: 0,
            strong_right: 0,
        },
        duration_ms: 200,
    };
    let mut rubuf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let n = rp.encode(&mut rubuf).unwrap();
        let _ = RumblePacket::decode(&rubuf[..n]);
    }
    report("rumble", iters, t.elapsed());

    // Ping/Pong
    let pg = Ping { nonce: 1 };
    let mut pbuf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let n = pg.encode(&mut pbuf).unwrap();
        let _ = Ping::decode(&pbuf[..n]);
    }
    report("ping", iters, t.elapsed());

    // Nack
    let nk = Nack {
        frame_id: 7,
        indices: vec![1, 2, 3],
    };
    let mut nbuf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let n = nk.encode(&mut nbuf).unwrap();
        let _ = Nack::decode(&nbuf[..n]);
    }
    report("nack", iters, t.elapsed());

    // CursorPosition
    let cp = CursorPosition {
        x: 100,
        y: 200,
        visible: true,
    };
    let mut cpbuf = [0u8; 64];
    let t = Instant::now();
    for _ in 0..iters {
        let n = cp.encode(&mut cpbuf).unwrap();
        let _ = CursorPosition::decode(&cpbuf[..n]);
    }
    report("cursor", iters, t.elapsed());

    // RSS / CPU
    print_resource_usage();
}

fn report(name: &str, iters: usize, dt: std::time::Duration) {
    let ns = dt.as_nanos() as f64 / iters as f64;
    let ops = iters as f64 / dt.as_secs_f64();
    println!(
        "{:<16} iters={:>9} time={:>10.3?} ns/op={:>8.1} ops/s={:>12.0}",
        name, iters, dt, ns, ops
    );
}

#[cfg(unix)]
fn print_resource_usage() {
    // SAFETY: getrusage is safe to call.
    unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) == 0 {
            // ru_maxrss is in KB on Linux, bytes on macOS.
            let rss = ru.ru_maxrss as u64;
            let rss_kb = if cfg!(target_os = "macos") {
                rss / 1024
            } else {
                rss
            };
            let user_us = ru.ru_utime.tv_sec as i64 * 1_000_000 + ru.ru_utime.tv_usec as i64;
            let sys_us = ru.ru_stime.tv_sec as i64 * 1_000_000 + ru.ru_stime.tv_usec as i64;
            println!(
                "maxrss={} KB  user_cpu={:.3} ms  sys_cpu={:.3} ms",
                rss_kb,
                user_us as f64 / 1000.0,
                sys_us as f64 / 1000.0
            );
        }
    }
}

#[cfg(not(unix))]
fn print_resource_usage() {
    println!("resource usage: not available on this platform");
}
