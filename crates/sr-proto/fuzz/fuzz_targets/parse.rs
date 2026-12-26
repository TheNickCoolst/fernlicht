#![no_main]
use libfuzzer_sys::fuzz_target;

use sr_proto::audio::AudioPacket;
use sr_proto::control::ControlMessage;
use sr_proto::cursor::{CursorPosition, CursorShapePacket, rle_decode, unpack_pixels};
use sr_proto::feedback::ReceiverReport;
use sr_proto::header::Header;
use sr_proto::input::InputPacket;
use sr_proto::nack::Nack;
use sr_proto::packet::Packet;
use sr_proto::ping::{Ping, Pong};
use sr_proto::ack::ControlAck;
use sr_proto::rumble::RumblePacket;
use sr_proto::video::VideoFragment;

fuzz_target!(|data: &[u8]| {
    let _ = Header::decode(data);
    let _ = Packet::parse(data);
    let _ = VideoFragment::decode(data);
    let _ = AudioPacket::decode(data);
    let _ = CursorPosition::decode(data);
    let _ = CursorShapePacket::decode(data);
    let _ = InputPacket::decode(data);
    let _ = ControlMessage::decode(data);
    let _ = ReceiverReport::decode(data);
    let _ = Nack::decode(data);
    let _ = Ping::decode(data);
    let _ = Pong::decode(data);
    let _ = ControlAck::decode(data);
    let _ = RumblePacket::decode(data);
    // RLE decode must not panic on garbage; size output generously.
    let mut out = vec![0u8; data.len().saturating_mul(2).saturating_add(1)];
    let _ = rle_decode(data, &mut out);
    let _ = unpack_pixels(data, 4096);
});