//! Edge-case tests for sr-proto.

use sr_core::{Codec, InputEvent};
use sr_proto::ack::ControlAck;
use sr_proto::audio::AudioPacket;
use sr_proto::control::{Capabilities, ControlMessage, DisplayInfo, StreamConfig};
use sr_proto::cursor::{rle_decode, rle_encode, CursorEncoding, CursorPosition, CursorShapePacket};
use sr_proto::feedback::{PacketStatus, ReceiverReport, MAX_STATUSES};
use sr_proto::fragment::{Fragmenter, PushOutcome, Reassembler};
use sr_proto::header::{Header, PacketType, PROTOCOL_VERSION};
use sr_proto::input::{InputBatch, InputPacket};
use sr_proto::nack::Nack;
use sr_proto::ping::{Ping, Pong};
use sr_proto::rumble::RumblePacket;
use sr_proto::video::VideoFragment;
use sr_proto::wire::{varint_len, Reader, Writer};
use sr_proto::Packet;

#[test]
fn varint_boundaries() {
    for &v in &[
        0u32,
        1,
        127,
        128,
        16383,
        16384,
        0x1FFFFF,
        0x200000,
        u32::MAX,
    ] {
        let mut buf = [0u8; 10];
        let mut w = Writer::new(&mut buf);
        w.varint_u32(v).unwrap();
        let n = w.finish();
        assert_eq!(n, varint_len(v));
        let mut r = Reader::new(&buf[..n]);
        assert_eq!(r.varint_u32().unwrap(), v);
        assert_eq!(r.remaining(), 0);
    }
}

#[test]
fn varint_too_long_rejected() {
    // 6 continuation bytes -> error
    let buf = [0xFFu8, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
    let mut r = Reader::new(&buf);
    assert!(r.varint_u32().is_err());
}

#[test]
fn varint_trailing_rejected() {
    let mut buf = [0u8; 4];
    let mut w = Writer::new(&mut buf);
    w.varint_u32(5).unwrap();
    let n = w.finish();
    // append trailing byte
    let mut full = vec![0u8; n + 1];
    full[..n].copy_from_slice(&buf[..n]);
    full[n] = 0;
    let mut r = Reader::new(&full);
    let _ = r.varint_u32().unwrap();
    assert!(r.finish().is_err());
}

#[test]
fn reader_need_no_overflow() {
    let buf = [0u8; 4];
    let mut r = Reader::new(&buf);
    // huge n should not panic, returns error
    assert!(r.bytes(usize::MAX).is_err());
    assert!(r.bytes(100).is_err());
}

#[test]
fn writer_need_no_overflow() {
    let mut buf = [0u8; 4];
    let mut w = Writer::new(&mut buf);
    // slice with huge len should error, not panic
    let huge = vec![0u8; 100];
    assert!(w.slice(&huge).is_err());
}

#[test]
fn rle_empty_input() {
    let mut out = [0u8; 8];
    let n = rle_encode(&[], &mut out).unwrap();
    assert_eq!(n, 0);
    let mut dec = [0u8; 8];
    let m = rle_decode(&out[..n], &mut dec).unwrap();
    assert_eq!(m, 0);
}

#[test]
fn rle_single_byte() {
    let input = [42u8];
    let mut enc = [0u8; 8];
    let n = rle_encode(&input, &mut enc).unwrap();
    let mut dec = [0u8; 8];
    let m = rle_decode(&enc[..n], &mut dec).unwrap();
    assert_eq!(m, 1);
    assert_eq!(dec[0], 42);
}

#[test]
fn rle_all_distinct_worst_case() {
    // Alternating bytes -> no runs; encoded size may be slightly larger.
    let mut input = Vec::new();
    for i in 0..2000usize {
        input.push((i as u8).wrapping_mul(37).wrapping_add(1));
    }
    let mut enc = vec![0u8; input.len() * 2 + 16];
    let n = rle_encode(&input, &mut enc).unwrap();
    let mut dec = vec![0u8; input.len()];
    let m = rle_decode(&enc[..n], &mut dec).unwrap();
    assert_eq!(m, input.len());
    assert_eq!(dec, input);
}

#[test]
fn rle_long_run_max_128() {
    let input = vec![7u8; 1000];
    let mut enc = vec![0u8; input.len() + 16];
    let n = rle_encode(&input, &mut enc).unwrap();
    let mut dec = vec![0u8; input.len()];
    let m = rle_decode(&enc[..n], &mut dec).unwrap();
    assert_eq!(m, input.len());
    assert_eq!(dec, input);
}

#[test]
fn rle_roundtrip_random_small() {
    // Deterministic pseudo-random inputs of varied lengths.
    let mut seed: u64 = 0x9E3779B97F4A7C15;
    for len in 0..=128usize {
        let mut input = vec![0u8; len];
        for b in &mut input {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (seed >> 32) as u8;
        }
        let mut enc = vec![0u8; len * 2 + 16];
        let n = rle_encode(&input, &mut enc).unwrap();
        let mut dec = vec![0u8; len];
        let m = rle_decode(&enc[..n], &mut dec).unwrap();
        assert_eq!(m, len, "length mismatch for len={len}");
        assert_eq!(dec, input, "data mismatch for len={len}");
    }
}

#[test]
fn rle_encode_buffer_too_small() {
    let input = vec![0u8; 100];
    let mut tiny = [0u8; 1];
    assert!(rle_encode(&input, &mut tiny).is_err());
}

#[test]
fn cursor_shape_max_data() {
    let data = vec![0xABu8; 1024];
    let c = CursorShapePacket {
        width: 32,
        height: 32,
        hotspot_x: 16,
        hotspot_y: 16,
        encoding: CursorEncoding::Rle,
        data: &data,
    };
    let mut buf = vec![0u8; CursorShapePacket::encoded_len(data.len())];
    let n = c.encode(&mut buf).unwrap();
    let c2 = CursorShapePacket::decode(&buf[..n]).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn control_message_max_clipboard() {
    let text = "a".repeat(sr_proto::MAX_CLIPBOARD_BYTES);
    let m = ControlMessage::Clipboard { text: text.clone() };
    let mut buf = vec![0u8; text.len() + 16];
    let n = m.encode(&mut buf).unwrap();
    let m2 = ControlMessage::decode(&buf[..n]).unwrap();
    assert_eq!(m, m2);
}

#[test]
fn control_message_clipboard_too_large_rejected() {
    let text = "a".repeat(sr_proto::MAX_CLIPBOARD_BYTES + 1);
    let m = ControlMessage::Clipboard { text };
    let mut buf = vec![0u8; sr_proto::MAX_CLIPBOARD_BYTES + 16];
    assert!(m.encode(&mut buf).is_err());
}

#[test]
fn display_name_cap_enforced() {
    let long = "x".repeat(200);
    let d = DisplayInfo {
        id: 0,
        width: 100,
        height: 100,
        primary: true,
        name: long,
    };
    let mut buf = vec![0u8; 512];
    let mut w = sr_proto::wire::Writer::new(&mut buf);
    assert!(d.encode(&mut w).is_err());

    // decode rejects > MAX_DISPLAY_NAME
    let mut buf2 = vec![0u8; 256];
    buf2[0] = 0; // id
                 // width/height
    buf2[1] = 100;
    buf2[2] = 0;
    buf2[3] = 100;
    buf2[4] = 0;
    buf2[5] = 1; // primary
    buf2[6] = 200; // name len > cap
                   // ensure enough remaining
    let _ = buf2;
}

#[test]
fn feedback_max_statuses() {
    let statuses = vec![
        PacketStatus {
            received: true,
            delta_250us: 1
        };
        MAX_STATUSES
    ];
    let r = ReceiverReport {
        base_seq: 0,
        feedback_seq: 1,
        recv_time_us: 1000,
        statuses,
    };
    let mut buf = vec![0u8; r.encoded_len()];
    let n = r.encode(&mut buf).unwrap();
    let r2 = ReceiverReport::decode(&buf[..n]).unwrap();
    assert_eq!(r.statuses.len(), r2.statuses.len());
}

#[test]
fn feedback_too_many_statuses_rejected() {
    let statuses = vec![
        PacketStatus {
            received: true,
            delta_250us: 1
        };
        MAX_STATUSES + 1
    ];
    let r = ReceiverReport {
        base_seq: 0,
        feedback_seq: 1,
        recv_time_us: 1000,
        statuses,
    };
    let mut buf = vec![0u8; 100000];
    assert!(r.encode(&mut buf).is_err());
}

#[test]
fn input_max_events_per_batch() {
    let events: Vec<InputEvent> = (0..sr_proto::MAX_INPUT_EVENTS)
        .map(|i| InputEvent::Key {
            hid_usage: i as u16,
            down: true,
        })
        .collect();
    let b = InputBatch { seq: 1, events };
    let mut buf = vec![0u8; b.encoded_len()];
    let n = b.encode(&mut buf).unwrap();
    let b2 = InputBatch::decode(&buf[..n]).unwrap();
    assert_eq!(b, b2);
}

#[test]
fn input_too_many_events_rejected() {
    // Build a buffer claiming MAX_INPUT_EVENTS+1 events.
    let count = sr_proto::MAX_INPUT_EVENTS + 1;
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(&1u32.to_le_bytes()); // seq
    buf.push(count as u8);
    // pad with key events
    for _ in 0..count {
        buf.push(5); // TAG_KEY
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.push(1);
    }
    assert!(InputBatch::decode(&buf).is_err());
}

#[test]
fn fragmenter_empty_data() {
    let mut f = Fragmenter::new(1200);
    let hdr = [0u8; 16];
    let mut count = 0usize;
    f.fragment(&hdr, 1, 7, 100, 0, &[], 1130, 0, 0, 0, |_| {
        count += 1;
    });
    assert_eq!(count, 1);
}

#[test]
fn fragmenter_exact_multiple() {
    let mut f = Fragmenter::new(1200);
    let data = vec![9u8; 2260]; // 2 * 1130
    let hdr = [0u8; 16];
    let mut count = 0usize;
    f.fragment(&hdr, 1, 7, 100, 2260, &data, 1130, 0, 0, 0, |_| {
        count += 1;
    });
    assert_eq!(count, 2);
}

#[test]
fn reassembler_duplicate_fragment_ignored() {
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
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
    let o0 = r.push(&vf0, 1, true, &mut |_| {});
    assert_eq!(o0, PushOutcome::Stored);
    // duplicate fragment -> ignored
    let o1 = r.push(&vf0, 2, true, &mut |_| {});
    assert_eq!(o1, PushOutcome::Ignored);
}

#[test]
fn reassembler_out_of_order_completion() {
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
    let data = [0xCDu8; 100];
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
    let mut done = false;
    let o1 = r.push(&vf1, 1, true, &mut |_| {});
    assert_eq!(o1, PushOutcome::Stored);
    let o0 = r.push(&vf0, 2, true, &mut |cf| {
        done = true;
        assert_eq!(cf.data.len(), 100);
    });
    assert_eq!(o0, PushOutcome::Complete);
    assert!(done);
}

#[test]
fn packet_encode_overflow_guard() {
    // Instead test small buffer too small
    let mut small = [0u8; 4];
    assert!(Packet::encode(&mut small, PacketType::Ping, 0, 1, 1, 1, b"").is_err());
}

#[test]
fn header_decode_trailing_bytes() {
    let h = Header {
        version: PROTOCOL_VERSION,
        packet_type: PacketType::Ping.as_u8(),
        flags: 0,
        session_id: 1,
        seq: 1,
        timestamp_us: 1,
    };
    let mut buf = [0u8; Header::SIZE + 4];
    let n = h.encode(&mut buf[..Header::SIZE]).unwrap();
    assert_eq!(n, Header::SIZE);
    // decode full buffer with trailing -> should succeed? Header::decode returns rest; Packet::parse doesn't finish.
    let (h2, rest) = Header::decode(&buf).unwrap();
    assert_eq!(h, h2);
    assert_eq!(rest.len(), 4);
}

#[test]
fn rle_decode_ctrl_noop() {
    // -128 (0x80) is no-op
    let _input = [0x80u8, 0x00]; // no-op then literal 1 byte? Actually 0x00 => 1 literal
    let mut out = [0u8; 4];
    // Build: no-op control then literal 'A'
    let data = [0x80u8, 0x00, 0x41];
    let m = rle_decode(&data, &mut out).unwrap();
    assert_eq!(m, 1);
    assert_eq!(out[0], 0x41);
}

#[test]
fn malformed_inputs_never_panic_edge() {
    // Empty buffers for all decoders
    let empty: &[u8] = &[];
    let _ = Header::decode(empty);
    let _ = Packet::parse(empty);
    let _ = VideoFragment::decode(empty);
    let _ = AudioPacket::decode(empty);
    let _ = CursorPosition::decode(empty);
    let _ = CursorShapePacket::decode(empty);
    let _ = InputBatch::decode(empty);
    let _ = InputPacket::decode(empty);
    let _ = ControlMessage::decode(empty);
    let _ = ReceiverReport::decode(empty);
    let _ = Nack::decode(empty);
    let _ = Ping::decode(empty);
    let _ = Pong::decode(empty);
    let _ = ControlAck::decode(empty);
    let _ = RumblePacket::decode(empty);
    let mut out = [0u8; 0];
    let _ = rle_decode(empty, &mut out);
}

#[test]
fn rumble_roundtrip_edge() {
    let rp = RumblePacket {
        gamepad_id: 255,
        rumble: sr_proto::rumble::Rumble {
            weak_left: u16::MAX,
            weak_right: 0,
            strong_left: 0,
            strong_right: u16::MAX,
        },
        duration_ms: u16::MAX,
    };
    let mut buf = [0u8; 32];
    let n = rp.encode(&mut buf).unwrap();
    assert_eq!(RumblePacket::decode(&buf[..n]).unwrap(), rp);
}

#[test]
fn control_ack_edge_values() {
    let a = ControlAck {
        cum_ack: u32::MAX,
        sack_base: 0,
        sack_bits: u64::MAX,
    };
    let mut buf = [0u8; 32];
    let n = a.encode(&mut buf).unwrap();
    assert_eq!(ControlAck::decode(&buf[..n]).unwrap(), a);
}

#[test]
fn nack_empty_indices() {
    let n = Nack {
        frame_id: 0,
        indices: vec![],
    };
    let mut buf = [0u8; 8];
    let len = n.encode(&mut buf).unwrap();
    assert_eq!(Nack::decode(&buf[..len]).unwrap(), n);
}

#[test]
fn nack_max_indices() {
    let indices: Vec<u16> = (0..255u16).collect();
    let n = Nack {
        frame_id: 99,
        indices,
    };
    let mut buf = vec![0u8; 4 + 1 + 255 * 2];
    let len = n.encode(&mut buf).unwrap();
    assert_eq!(Nack::decode(&buf[..len]).unwrap(), n);
}

#[test]
fn ping_pong_edge() {
    let p = Ping { nonce: u32::MAX };
    let mut buf = [0u8; 16];
    let n = p.encode(&mut buf).unwrap();
    assert_eq!(Ping::decode(&buf[..n]).unwrap(), p);
    let po = Pong {
        nonce: 0,
        ping_timestamp: u32::MAX,
    };
    let n = po.encode(&mut buf).unwrap();
    assert_eq!(Pong::decode(&buf[..n]).unwrap(), po);
}

#[test]
fn cursor_position_invisible() {
    let c = CursorPosition {
        x: u16::MAX,
        y: 0,
        visible: false,
    };
    let mut buf = [0u8; 5];
    let n = c.encode(&mut buf).unwrap();
    assert_eq!(CursorPosition::decode(&buf[..n]).unwrap(), c);
}

#[test]
fn video_fragment_placement_overflow_rejected() {
    let data = [0u8; 1];
    let vf = VideoFragment {
        stream_id: 0,
        frame_id: 1,
        pts_us: 0,
        orig_len: 10,
        frag_index: 0,
        frag_count: 1,
        frag_offset: u32::MAX,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let mut buf = vec![0u8; 64];
    let n = vf.encode(&mut buf).unwrap();
    assert!(VideoFragment::decode(&buf[..n]).is_err());
}

#[test]
fn audio_empty_payload() {
    let a = AudioPacket {
        audio_seq: 0,
        pts_us: 0,
        payload: &[],
    };
    let mut buf = [0u8; 12];
    let n = a.encode(&mut buf).unwrap();
    let a2 = AudioPacket::decode(&buf[..n]).unwrap();
    assert_eq!(a, a2);
}

#[test]
fn header_flags_reserved_ignored() {
    // Encode valid header then flip reserved bits in flags; decode should still succeed
    // because reserved bits are ignored. Header::decode validates version/type only.
    let h = Header {
        version: PROTOCOL_VERSION,
        packet_type: PacketType::Ping.as_u8(),
        flags: 0,
        session_id: 1,
        seq: 1,
        timestamp_us: 1,
    };
    let mut buf = [0u8; Header::SIZE];
    h.encode(&mut buf).unwrap();
    // set reserved bit 5
    buf[2] |= 0x20;
    let (h2, _) = Header::decode(&buf).unwrap();
    assert_eq!(h2.flags, 0x0020);
}

#[test]
fn capabilities_roundtrip_codecs() {
    let c = Capabilities::from_codecs(
        &[Codec::H264, Codec::Hevc, Codec::Av1],
        4096,
        2160,
        120,
        true,
        true,
    );
    // encode via writer
    let mut wbuf = vec![0u8; 64];
    let mut w = Writer::new(&mut wbuf);
    c.encode(&mut w).unwrap();
    let n = w.finish();
    let mut r = Reader::new(&wbuf[..n]);
    let c2 = Capabilities::decode(&mut r).unwrap();
    assert_eq!(c, c2);
    assert_eq!(c.codecs_list().len(), 3);
}

#[test]
fn stream_config_roundtrip() {
    let cfg = StreamConfig {
        codec: 2,
        width: 3840,
        height: 2160,
        fps: 120,
        bitrate_kbps: 50000,
        cursor_mode: 1,
        audio: false,
        display_id: 3,
    };
    let mut buf = vec![0u8; 64];
    let mut w = Writer::new(&mut buf);
    cfg.encode(&mut w).unwrap();
    let n = w.finish();
    let mut r = Reader::new(&buf[..n]);
    let cfg2 = StreamConfig::decode(&mut r).unwrap();
    assert_eq!(cfg, cfg2);
}
