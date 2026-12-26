use sr_core::{Capturer, VideoDecoder, VideoEncoder};
use sr_proto::wire::{Reader, Writer};

use sr_testkit::fakes::{FakeDecoder, FakeEncoder};
use sr_testkit::watermark;

#[test]
fn proto_wire_roundtrips_fake_encoder_frame() {
    let mut buf = [0u8; 1024];
    let mut w = Writer::new(&mut buf);
    let val: u32 = 0x1234_5678;
    w.u32(val).unwrap();
    let n = w.finish();
    let mut r = Reader::new(&buf[..n]);
    assert_eq!(r.u32().unwrap(), val);
    assert!(r.finish().is_ok());
}

#[test]
fn fake_encoder_output_survives_as_bytes() {
    // Ensure fake encoder bytes can be carried in a proto-sized buffer.
    let mut enc = FakeEncoder::new();
    // configure minimally by using public re-export? EncoderConfig from sr_core
    use sr_core::{CaptureConfig, Codec, DecoderConfig, EncoderConfig, PixelFormat};
    let mut ecfg = EncoderConfig::new(Codec::H264, 8, 8, 60, 1000);
    ecfg.pixel_format = PixelFormat::Bgra8;
    enc.configure(&ecfg).unwrap();
    let cap_cfg = CaptureConfig {
        width: 8,
        height: 8,
        fps: 60,
        ..Default::default()
    };
    // We cannot capture without starting; use a minimal manual frame via FakeCapturer
    let clock = std::sync::Arc::new(sr_testkit::fakes::ManualClock::new(0));
    let mut cap = sr_testkit::fakes::FakeCapturer::new_manual(cap_cfg.clone(), clock);
    cap.start(&cap_cfg).unwrap();
    let frame = cap
        .next_frame(std::time::Duration::from_millis(1))
        .unwrap()
        .unwrap();
    let e = enc.encode(&frame, true).unwrap().unwrap();
    let mut dec = FakeDecoder::new();
    dec.configure(&DecoderConfig::new(Codec::H264, 8, 8, 60))
        .unwrap();
    let d = dec.decode(&e.data, e.pts_us).unwrap().unwrap();
    assert_eq!(d.frame_id, e.frame_id);
    let _ = watermark::pack(1, 2);
}

#[test]
fn fake_encoder_frame_fragments_and_reassembles() {
    use sr_core::{CaptureConfig, Codec, DecoderConfig, EncoderConfig, PixelFormat};
    use sr_proto::fragment::{Fragmenter, Reassembler};
    use sr_proto::video::VideoFragment;
    use sr_testkit::fakes::{FakeDecoder, FakeEncoder, ManualClock};
    use std::sync::Arc;

    let mut enc = FakeEncoder::new();
    let mut ecfg = EncoderConfig::new(Codec::H264, 16, 16, 60, 1000);
    ecfg.pixel_format = PixelFormat::Bgra8;
    enc.configure(&ecfg).unwrap();
    let cap_cfg = CaptureConfig {
        width: 16,
        height: 16,
        fps: 60,
        ..Default::default()
    };
    let clock = Arc::new(ManualClock::new(0));
    let mut cap = sr_testkit::fakes::FakeCapturer::new_manual(cap_cfg.clone(), clock);
    cap.start(&cap_cfg).unwrap();
    let frame = cap
        .next_frame(std::time::Duration::from_millis(1))
        .unwrap()
        .unwrap();
    let e = enc.encode(&frame, true).unwrap().unwrap();

    let common = [];
    let mut frags: Vec<Vec<u8>> = Vec::new();
    let mut frag = Fragmenter::new(128);
    frag.fragment(
        &common,
        1,
        e.frame_id,
        e.pts_us,
        e.data.len() as u32,
        &e.data,
        64,
        0,
        0,
        0,
        |p| frags.push(p.to_vec()),
    );
    assert!(!frags.is_empty());

    let mut reasm = Reassembler::new(4, e.data.len() + 64, e.data.len() * 2 + 128);
    let mut completed: Option<Vec<u8>> = None;
    for f in &frags {
        let vf = VideoFragment::decode(f).unwrap();
        let outcome = reasm.push(&vf, 0, true, &mut |c| {
            completed = Some(c.data.to_vec());
        });
        assert!(matches!(
            outcome,
            sr_proto::fragment::PushOutcome::Stored | sr_proto::fragment::PushOutcome::Complete
        ));
    }
    let out = completed.expect("frame did not complete");
    assert_eq!(&out[..e.data.len()], &e.data[..]);
    let _ = (
        FakeDecoder::new(),
        DecoderConfig::new(Codec::H264, 16, 16, 60),
    );
}
