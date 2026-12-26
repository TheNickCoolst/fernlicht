//! Hot-path benchmarks for sr-proto.
//!
//! Manual timing (no external harness). Each micro-benchmark prints
//! `ns/op` for the encode+decode roundtrip of one hot path.
//! Results are black-boxed so the compiler cannot remove the work.

use std::hint::black_box;
use std::time::Instant;

use sr_core::InputEvent;
use sr_proto::ack::ControlAck;
use sr_proto::audio::AudioPacket;
use sr_proto::control::{Capabilities, ControlMessage};
use sr_proto::cursor::{rle_decode, rle_encode, CursorPosition};
use sr_proto::feedback::{PacketStatus, ReceiverReport};
use sr_proto::fragment::{Fragmenter, PushOutcome, Reassembler};
use sr_proto::header::Header;
use sr_proto::input::{decode_input_event, encode_input_event, InputBatch};
use sr_proto::nack::Nack;
use sr_proto::ping::{Ping, Pong};
use sr_proto::rumble::{Rumble, RumblePacket};
use sr_proto::video::VideoFragment;
use sr_proto::wire::{Reader, Writer};
use sr_proto::{Header as H2, Packet, PacketType, PROTOCOL_VERSION};

fn show(name: &str, iters: usize, dt: std::time::Duration) {
    let ns = dt.as_nanos() as f64 / iters.max(1) as f64;
    println!(
        "{:<26} iters={:<8} time={:?} ns/op={:.1}",
        name, iters, dt, ns
    );
}

fn bench_header() {
    let h = H2 {
        version: PROTOCOL_VERSION,
        packet_type: 1,
        flags: 0x1F,
        session_id: 7,
        seq: 9,
        timestamp_us: 1000,
    };
    let mut buf = [0u8; Header::SIZE];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(h.encode(&mut buf));
        let _ = black_box(Header::decode(&buf));
    }
    show("header roundtrip", iters, t.elapsed());
}

fn bench_packet() {
    let payload: &[u8] = b"hello";
    let mut buf = [0u8; 32];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let n = black_box(Packet::encode(
            &mut buf,
            PacketType::Ping,
            0,
            1,
            1,
            1000,
            payload,
        ))
        .unwrap();
        let _ = black_box(Packet::parse(&buf[..n]));
    }
    show("packet (header+payload)", iters, t.elapsed());
}

fn bench_video_fragment() {
    let data = vec![0xABu8; 1130];
    let vf = VideoFragment {
        stream_id: 1,
        frame_id: 42,
        pts_us: 1234,
        orig_len: 200_000,
        frag_index: 0,
        frag_count: 2,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let mut buf = vec![0u8; VideoFragment::encoded_len(data.len())];
    let iters = 500_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(vf.encode(&mut buf));
        let _ = black_box(VideoFragment::decode(&buf));
    }
    show("video fragment roundtrip", iters, t.elapsed());
}

fn bench_audio() {
    let payload = vec![0xCDu8; 1000];
    let ap = AudioPacket {
        audio_seq: 5,
        pts_us: 99,
        payload: &payload,
    };
    let mut buf = vec![0u8; AudioPacket::encoded_len(payload.len())];
    let iters = 500_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(ap.encode(&mut buf));
        let _ = black_box(AudioPacket::decode(&buf));
    }
    show("audio roundtrip", iters, t.elapsed());
}

fn bench_cursor_position() {
    let pos = CursorPosition {
        x: 1,
        y: 2,
        visible: true,
    };
    let mut buf = [0u8; CursorPosition::SIZE];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(pos.encode(&mut buf));
        let _ = black_box(CursorPosition::decode(&buf));
    }
    show("cursor position roundtrip", iters, t.elapsed());
}

fn bench_ping_pong() {
    let ping = Ping { nonce: 42 };
    let pong = Pong {
        nonce: 42,
        ping_timestamp: 1000,
    };
    let mut pbuf = [0u8; Ping::SIZE];
    let mut ybuf = [0u8; Pong::SIZE];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(ping.encode(&mut pbuf));
        let _ = black_box(Ping::decode(&pbuf));
        let _ = black_box(pong.encode(&mut ybuf));
        let _ = black_box(Pong::decode(&ybuf));
    }
    show("ping/pong roundtrip", iters, t.elapsed());
}

fn bench_control_ack() {
    let ca = ControlAck {
        cum_ack: 10,
        sack_base: 0,
        sack_bits: 0xFF,
    };
    let mut buf = vec![0u8; ControlAck::SIZE];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(ca.encode(&mut buf));
        let _ = black_box(ControlAck::decode(&buf));
    }
    show("control ack roundtrip", iters, t.elapsed());
}

fn bench_rumble() {
    let rp = RumblePacket {
        gamepad_id: 0,
        rumble: Rumble {
            weak_left: 1,
            weak_right: 2,
            strong_left: 3,
            strong_right: 4,
        },
        duration_ms: 100,
    };
    let mut buf = vec![0u8; RumblePacket::SIZE];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(rp.encode(&mut buf));
        let _ = black_box(RumblePacket::decode(&buf));
    }
    show("rumble roundtrip", iters, t.elapsed());
}

fn bench_nack() {
    let n = Nack {
        frame_id: 5,
        indices: vec![0, 1, 2],
    };
    let mut buf = vec![0u8; 4 + 1 + n.indices.len() * 2];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(n.encode(&mut buf));
        let _ = black_box(Nack::decode(&buf));
    }
    show("nack roundtrip", iters, t.elapsed());
}

fn bench_input_event() {
    let e = InputEvent::MouseMoveAbs { x: 5, y: 7 };
    let mut buf = [0u8; 6];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(encode_input_event(&e, &mut buf));
        let mut r = Reader::new(&buf);
        let _ = black_box(decode_input_event(&mut r));
    }
    show("input event roundtrip", iters, t.elapsed());
}

fn bench_input_batch() {
    let events = vec![
        InputEvent::MouseMoveAbs { x: 1, y: 2 },
        InputEvent::MouseMoveAbs { x: 3, y: 4 },
        InputEvent::MouseMoveAbs { x: 5, y: 6 },
        InputEvent::MouseMoveAbs { x: 7, y: 8 },
    ];
    let batch = InputBatch { seq: 1, events };
    let mut buf = vec![0u8; batch.encoded_len()];
    let iters = 500_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(batch.encode(&mut buf));
        let _ = black_box(InputBatch::decode(&buf));
    }
    show("input batch roundtrip", iters, t.elapsed());
}

fn bench_feedback() {
    let statuses: Vec<PacketStatus> = (0..32usize)
        .map(|i| PacketStatus {
            received: i % 2 == 0,
            delta_250us: i as u32,
        })
        .collect();
    let rep = ReceiverReport {
        base_seq: 0,
        feedback_seq: 1,
        recv_time_us: 0,
        statuses,
    };
    let mut buf = vec![0u8; rep.encoded_len()];
    let iters = 200_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(rep.encode(&mut buf));
        let _ = black_box(ReceiverReport::decode(&buf));
    }
    show("feedback roundtrip", iters, t.elapsed());
}

fn bench_rle() {
    let input: Vec<u8> = (0..300usize)
        .map(|i| if i % 32 == 0 { 0u8 } else { (i % 251) as u8 })
        .collect();
    let mut out = vec![0u8; input.len() + 16];
    let mut out2 = vec![0u8; input.len()];
    let iters = 200_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let n = black_box(rle_encode(&input, &mut out)).unwrap();
        let _ = black_box(rle_decode(&out[..n], &mut out2));
    }
    show("rle encode+decode", iters, t.elapsed());
}

fn bench_control_message() {
    let caps = Capabilities {
        codecs: 1,
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
        hdr: false,
        audio: true,
        features: 0,
    };
    let msg = ControlMessage::Capabilities(caps);
    let mut tmp = vec![0u8; 64];
    let need = msg.encode(&mut tmp).unwrap();
    let mut buf = vec![0u8; need];
    let iters = 500_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = black_box(msg.encode(&mut buf));
        let _ = black_box(ControlMessage::decode(&buf));
    }
    show("control message roundtrip", iters, t.elapsed());
}

fn bench_varint() {
    let v: u32 = 123_456;
    let mut buf = [0u8; 5];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        {
            let mut w = Writer::new(&mut buf);
            let _ = black_box(w.varint_u32(v));
        }
        let mut r = Reader::new(&buf);
        let _ = black_box(r.varint_u32());
    }
    show("varint encode+decode", iters, t.elapsed());
}

fn bench_fragmenter() {
    let data = vec![9u8; 2260];
    let hdr = [0u8; 16];
    let mut f = Fragmenter::new(1200);
    let iters = 100_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let mut count = 0usize;
        f.fragment(&hdr, 1, 7, 100, 2260, &data, 1130, 0, 0, 0, |_| {
            count += 1;
        });
        assert_eq!(count, 2);
    }
    show("fragmenter (2 packets)", iters, t.elapsed());
}

fn bench_reassembler() {
    let data = [0xABu8; 100];
    let vf0 = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 10,
        orig_len: 100,
        frag_index: 0,
        frag_count: 2,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data[..50],
    };
    let vf1 = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 10,
        orig_len: 100,
        frag_index: 1,
        frag_count: 2,
        frag_offset: 50,
        fec_group_id: 0,
        fec_shard_index: 1,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data[50..],
    };
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
    let iters = 100_000usize;
    let t = Instant::now();
    for _ in 0..iters {
        let o0 = r.push(&vf0, 1, true, &mut |_| {});
        let o1 = r.push(&vf1, 2, true, &mut |_| {});
        assert!(matches!(o0, PushOutcome::Stored));
        assert!(matches!(o1, PushOutcome::Complete));
    }
    show("reassembler push (2 frags)", iters, t.elapsed());
}

fn main() {
    bench_header();
    bench_packet();
    bench_video_fragment();
    bench_audio();
    bench_cursor_position();
    bench_ping_pong();
    bench_control_ack();
    bench_rumble();
    bench_nack();
    bench_input_event();
    bench_input_batch();
    bench_feedback();
    bench_rle();
    bench_control_message();
    bench_varint();
    bench_fragmenter();
    bench_reassembler();
}
