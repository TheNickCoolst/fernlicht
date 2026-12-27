//! Roundtrip and malformed-input tests for sr-proto.

use sr_core::{Codec, GamepadState, InputEvent, Level, MouseButton, TouchPhase};
use sr_proto::ack::ControlAck;
use sr_proto::audio::AudioPacket;
use sr_proto::control::{
    Capabilities, ControlMessage, DisplayInfo, Network, Pointer, PointerShape, Rect, StreamConfig,
    Thrift, MAX_POINTER_PART, MAX_POINTER_SIDE,
};
use sr_proto::cursor::{
    pack_pixels, rle_decode, rle_encode, unpack_pixels, CursorEncoding, CursorPosition,
    CursorShapePacket,
};
use sr_proto::feedback::{PacketStatus, ReceiverReport};
use sr_proto::header::{Header, PacketType, PROTOCOL_VERSION};
use sr_proto::input::{InputBatch, InputPacket};
use sr_proto::nack::Nack;
use sr_proto::ping::{Ping, Pong};
use sr_proto::rumble::RumblePacket;
use sr_proto::video::VideoFragment;
use sr_proto::Packet;

fn pointer_shape() -> PointerShape {
    PointerShape {
        shape: 3,
        width: 32,
        height: MAX_POINTER_SIDE,
        hot_x: 31,
        hot_y: 0,
        part: 1,
        parts: 2,
        data: vec![9; MAX_POINTER_PART],
    }
}

#[test]
fn a_pointer_shape_that_cannot_be_is_refused() {
    // A header of the transport and the encryption have to fit in as well.
    let mut buf = [0u8; 1200 - 32 - 24];
    let good = ControlMessage::PointerShape(pointer_shape())
        .encode(&mut buf)
        .unwrap();
    assert!(ControlMessage::decode(&buf[..good]).is_ok());
    // Name, size, hot spot, part: where they are in the message and what is wrong.
    for (at, value) in [
        (1, 0),
        (5, 0),
        (5, 257),
        (7, 0),
        (7, 257),
        (9, 32),
        (11, 256),
        (13, 2),
    ] {
        let mut bad = buf[..good].to_vec();
        bad[at..at + 2].copy_from_slice(&u16::to_le_bytes(value));
        assert!(ControlMessage::decode(&bad).is_err(), "{value} at {at}");
    }
    let long = PointerShape {
        data: vec![0; MAX_POINTER_PART + 1],
        ..pointer_shape()
    };
    assert!(ControlMessage::PointerShape(long)
        .encode(&mut [0u8; 2000])
        .is_err());
}

#[test]
fn pixels_are_packed_without_loss() {
    let pixel = |n: u32| n.to_le_bytes();
    let row = |pixels: &[u32]| pixels.iter().flat_map(|&n| pixel(n)).collect::<Vec<u8>>();
    let different: Vec<u32> = (0..700).collect();
    let mixed: Vec<u32> = (0..900)
        .map(|i| if i % 7 < 3 { 5 } else { i % 11 })
        .collect();
    let pairs: Vec<u32> = (0..400).map(|i| i / 2).collect();
    for pixels in [
        vec![],
        vec![8],
        vec![8; 128],
        vec![8; 129],
        vec![8; 131],
        different,
        mixed,
        pairs,
    ] {
        let rgba = row(&pixels);
        let packed = pack_pixels(&rgba);
        assert_eq!(
            unpack_pixels(&packed, pixels.len()).unwrap(),
            rgba,
            "{} pixels",
            pixels.len()
        );
        assert!(packed.len() <= rgba.len() + rgba.len() / 512 + 1);
        // Neither too much nor too little.
        assert!(unpack_pixels(&packed, pixels.len() + 1).is_err());
        assert!(pixels.is_empty() || unpack_pixels(&packed, pixels.len() - 1).is_err());
        assert!(
            packed.is_empty() || unpack_pixels(&packed[..packed.len() - 1], pixels.len()).is_err()
        );
    }
    assert_eq!(
        pack_pixels(&row(&[0; 1024])).len(),
        8 * 5,
        "nothing to see costs nothing"
    );
}

#[test]
fn header_roundtrip() {
    let h = Header {
        version: PROTOCOL_VERSION,
        packet_type: PacketType::VideoFragment.as_u8(),
        flags: 0x1F,
        session_id: 0xDEADBEEF,
        seq: 12345,
        timestamp_us: 0x12345678,
    };
    let mut buf = [0u8; Header::SIZE];
    let n = h.encode(&mut buf).unwrap();
    assert_eq!(n, Header::SIZE);
    let (h2, rest) = Header::decode(&buf).unwrap();
    assert_eq!(h, h2);
    assert!(rest.is_empty());
}

#[test]
fn header_rejects_bad_version_and_short() {
    let mut buf = [0u8; Header::SIZE];
    buf[0] = 99;
    assert!(Header::decode(&buf).is_err());
    assert!(Header::decode(&buf[..10]).is_err());
}

#[test]
fn video_fragment_roundtrip() {
    let data = vec![7u8; 1130];
    let vf = VideoFragment {
        stream_id: 1,
        frame_id: 42,
        pts_us: 1_234_567,
        orig_len: 200_000,
        frag_index: 3,
        frag_count: 177,
        frag_offset: 3390,
        fec_group_id: 5,
        fec_shard_index: 3,
        fec_data_count: 8,
        fec_parity_count: 2,
        data: &data,
    };
    let mut buf = vec![0u8; VideoFragment::encoded_len(data.len())];
    let n = vf.encode(&mut buf).unwrap();
    assert_eq!(n, buf.len());
    let vf2 = VideoFragment::decode(&buf).unwrap();
    assert_eq!(vf, vf2);
}

#[test]
fn video_fragment_rejects_bad_counts() {
    let mut buf = vec![0u8; 64];
    let vf = VideoFragment {
        stream_id: 0,
        frame_id: 1,
        pts_us: 0,
        orig_len: 10,
        frag_index: 0,
        frag_count: 0,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &[],
    };
    let n = vf.encode(&mut buf).unwrap();
    assert!(VideoFragment::decode(&buf[..n]).is_err());
}

#[test]
fn audio_roundtrip() {
    let payload = vec![0xABu8; 200];
    let a = AudioPacket {
        audio_seq: 9,
        pts_us: 48000,
        payload: &payload,
    };
    let mut buf = vec![0u8; AudioPacket::encoded_len(payload.len())];
    let n = a.encode(&mut buf).unwrap();
    let a2 = AudioPacket::decode(&buf[..n]).unwrap();
    assert_eq!(a, a2);
}

#[test]
fn cursor_position_roundtrip() {
    let c = CursorPosition {
        x: 1000,
        y: 2000,
        visible: true,
    };
    let mut buf = [0u8; CursorPosition::SIZE];
    let n = c.encode(&mut buf).unwrap();
    assert_eq!(CursorPosition::decode(&buf[..n]).unwrap(), c);
}

#[test]
fn cursor_shape_roundtrip_raw() {
    let data = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
    let c = CursorShapePacket {
        width: 2,
        height: 1,
        hotspot_x: 1,
        hotspot_y: 0,
        encoding: CursorEncoding::Raw,
        data: &data,
    };
    let mut buf = vec![0u8; CursorShapePacket::encoded_len(data.len())];
    let n = c.encode(&mut buf).unwrap();
    let c2 = CursorShapePacket::decode(&buf[..n]).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn cursor_rle_roundtrip() {
    let mut input = Vec::new();
    for i in 0..1000u32 {
        input.push((i % 7) as u8);
    }
    // add long runs
    input.extend(std::iter::repeat_n(0u8, 500));
    input.extend(std::iter::repeat_n(255u8, 300));
    let mut enc = vec![0u8; input.len() * 2 + 16];
    let n = rle_encode(&input, &mut enc).unwrap();
    let mut dec = vec![0u8; input.len()];
    let m = rle_decode(&enc[..n], &mut dec).unwrap();
    assert_eq!(m, input.len());
    assert_eq!(dec, input);
}

#[test]
fn input_batch_roundtrip() {
    let events = vec![
        InputEvent::MouseMoveAbs { x: 100, y: 200 },
        InputEvent::MouseMoveRel { dx: -5, dy: 7 },
        InputEvent::MouseButton {
            btn: MouseButton::Left,
            down: true,
        },
        InputEvent::Scroll { dx: 0, dy: 120 },
        InputEvent::Key {
            hid_usage: 0x04,
            down: true,
        },
        InputEvent::Text("hello".to_string()),
        InputEvent::Gamepad {
            id: 0,
            state: GamepadState {
                buttons: 0b101,
                axes: [1, -2, 3, -4, 5, -6],
            },
        },
        InputEvent::Touch {
            id: 2,
            x: 10,
            y: 20,
            phase: TouchPhase::Move,
        },
    ];
    let b = InputBatch { seq: 77, events };
    let mut buf = vec![0u8; b.encoded_len()];
    let n = b.encode(&mut buf).unwrap();
    let b2 = InputBatch::decode(&buf[..n]).unwrap();
    assert_eq!(b, b2);
}

#[test]
fn input_packet_redundant_roundtrip() {
    let p = InputPacket {
        batches: vec![
            InputBatch {
                seq: 10,
                events: vec![InputEvent::Key {
                    hid_usage: 4,
                    down: true,
                }],
            },
            InputBatch {
                seq: 9,
                events: vec![InputEvent::Key {
                    hid_usage: 4,
                    down: false,
                }],
            },
        ],
    };
    let mut buf = vec![0u8; p.encoded_len()];
    let n = p.encode(&mut buf).unwrap();
    let p2 = InputPacket::decode(&buf[..n]).unwrap();
    assert_eq!(p, p2);
}

#[test]
fn control_messages_roundtrip() {
    let msgs = vec![
        ControlMessage::Hello {
            min_version: 1,
            max_version: 2,
            nonce: 0xCAFE,
        },
        ControlMessage::Capabilities(Capabilities::from_codecs(
            &[Codec::H264, Codec::Hevc],
            3840,
            2160,
            60,
            true,
            true,
        )),
        ControlMessage::StreamStart(StreamConfig {
            codec: 0,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 20000,
            cursor_mode: 0,
            audio: true,
            display_id: 0,
        }),
        ControlMessage::StreamStop { reason: 1 },
        ControlMessage::KeyframeRequest { stream_id: 0 },
        ControlMessage::FrameLost {
            first_frame: 100,
            last_frame: 105,
        },
        ControlMessage::Clipboard {
            text: "clipboard text ✓".to_string(),
        },
        ControlMessage::DisplayList {
            displays: vec![
                DisplayInfo {
                    id: 0,
                    width: 1920,
                    height: 1080,
                    primary: true,
                    name: "Main".into(),
                },
                DisplayInfo {
                    id: 1,
                    width: 2560,
                    height: 1440,
                    primary: false,
                    name: "Side".into(),
                },
            ],
        },
        ControlMessage::SelectDisplay { display_id: 1 },
        ControlMessage::Network(Network {
            number: 7,
            limit_kbps: 3_200,
            loss_permille: 15,
        }),
        ControlMessage::Pointer(Pointer {
            number: 1,
            shape: 0,
            at: None,
            display: (0, 0),
        }),
        ControlMessage::Pointer(Pointer {
            number: u32::MAX,
            shape: 3,
            at: Some((0, 65_535)),
            display: (1920, 1080),
        }),
        ControlMessage::PointerShape(pointer_shape()),
        ControlMessage::Thrift(Thrift {
            number: 65_535,
            level: Level::Extreme,
            automatic: true,
        }),
        ControlMessage::Goodbye { reason: 0 },
        ControlMessage::Damage {
            frame_id: 42,
            rects: vec![
                Rect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 100,
                },
                Rect {
                    x: 200,
                    y: 100,
                    width: 50,
                    height: 50,
                },
            ],
        },
    ];
    for m in msgs {
        let mut buf = vec![0u8; 4096];
        let n = m.encode(&mut buf).unwrap();
        let m2 = ControlMessage::decode(&buf[..n]).unwrap();
        assert_eq!(m, m2);
    }
}

#[test]
fn a_level_that_does_not_exist_is_refused() {
    let mut buf = [0u8; 16];
    let n = ControlMessage::Thrift(Thrift::default())
        .encode(&mut buf)
        .unwrap();
    assert!(ControlMessage::decode(&buf[..n]).is_ok());
    buf[n - 2] = Level::ALL.len() as u8;
    assert!(ControlMessage::decode(&buf[..n]).is_err());
}

#[test]
fn feedback_roundtrip() {
    let statuses = vec![
        PacketStatus {
            received: true,
            delta_250us: 0,
        },
        PacketStatus {
            received: true,
            delta_250us: 3,
        },
        PacketStatus {
            received: false,
            delta_250us: 0,
        },
        PacketStatus {
            received: true,
            delta_250us: 1000,
        },
        PacketStatus {
            received: false,
            delta_250us: 0,
        },
    ];
    let r = ReceiverReport {
        base_seq: 100,
        feedback_seq: 7,
        recv_time_us: 9_000_000,
        statuses,
    };
    let mut buf = vec![0u8; r.encoded_len()];
    let n = r.encode(&mut buf).unwrap();
    let r2 = ReceiverReport::decode(&buf[..n]).unwrap();
    assert_eq!(r, r2);
}

#[test]
fn nack_roundtrip() {
    let n = Nack {
        frame_id: 55,
        indices: vec![0, 2, 5, 9],
    };
    let mut buf = vec![0u8; 64];
    let len = n.encode(&mut buf).unwrap();
    assert_eq!(Nack::decode(&buf[..len]).unwrap(), n);
}

#[test]
fn ping_pong_roundtrip() {
    let p = Ping { nonce: 123 };
    let mut buf = [0u8; 16];
    let n = p.encode(&mut buf).unwrap();
    assert_eq!(Ping::decode(&buf[..n]).unwrap(), p);
    let po = Pong {
        nonce: 123,
        ping_timestamp: 999,
    };
    let n = po.encode(&mut buf).unwrap();
    assert_eq!(Pong::decode(&buf[..n]).unwrap(), po);
}

#[test]
fn ack_roundtrip() {
    let a = ControlAck {
        cum_ack: 10,
        sack_base: 11,
        sack_bits: 0b1011,
    };
    let mut buf = [0u8; 32];
    let n = a.encode(&mut buf).unwrap();
    assert_eq!(ControlAck::decode(&buf[..n]).unwrap(), a);
}

#[test]
fn packet_parse_and_encode() {
    let payload = b"hello world";
    let mut buf = vec![0u8; Header::SIZE + payload.len()];
    let n = Packet::encode(&mut buf, PacketType::Control, 0, 7, 1, 1234, payload).unwrap();
    assert_eq!(n, Header::SIZE + payload.len());
    let p = Packet::parse(&buf[..n]).unwrap();
    assert_eq!(p.header.session_id, 7);
    assert_eq!(p.header.seq, 1);
    assert_eq!(p.payload, payload);
    assert_eq!(p.packet_type().unwrap(), PacketType::Control);
}

#[test]
fn malformed_inputs_never_panic() {
    // Feed random-ish garbage to every decoder.
    let mut seed = 0x12345678u32;
    for len in 0..64usize {
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (seed >> 16) as u8;
        }
        let _ = Header::decode(&buf);
        let _ = Packet::parse(&buf);
        let _ = VideoFragment::decode(&buf);
        let _ = AudioPacket::decode(&buf);
        let _ = CursorPosition::decode(&buf);
        let _ = CursorShapePacket::decode(&buf);
        let _ = InputBatch::decode(&buf);
        let _ = InputPacket::decode(&buf);
        let _ = ControlMessage::decode(&buf);
        let _ = ReceiverReport::decode(&buf);
        let _ = Nack::decode(&buf);
        let _ = Ping::decode(&buf);
        let _ = Pong::decode(&buf);
        let _ = ControlAck::decode(&buf);
        let _ = RumblePacket::decode(&buf);
        let mut out = vec![0u8; len];
        let _ = rle_decode(&buf, &mut out);
    }
}

#[test]
fn encode_buffer_too_small() {
    let vf = VideoFragment {
        stream_id: 0,
        frame_id: 1,
        pts_us: 0,
        orig_len: 100,
        frag_index: 0,
        frag_count: 1,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &[0u8; 100],
    };
    let mut small = [0u8; 4];
    assert!(vf.encode(&mut small).is_err());
}
