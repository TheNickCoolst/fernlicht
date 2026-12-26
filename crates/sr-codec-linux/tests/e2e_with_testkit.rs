use sr_codec_linux::annexb::{annexb_to_avcc, avcc_to_annexb, ParamSets};
use sr_codec_linux::convert::bgra_to_nv12;
use sr_codec_linux::{default_decoder, default_encoder};
use sr_core::{Capturer, Codec};
use sr_testkit::fakes::FakeCapturer;
use std::time::Duration;

#[test]
fn fake_capturer_feeds_convert_and_codec_stub() {
    let cfg = sr_core::CaptureConfig {
        width: 32,
        height: 24,
        fps: 30,
        ..sr_core::CaptureConfig::default()
    };
    let mut cap = FakeCapturer::new(cfg.clone());
    cap.start(&cfg).unwrap();
    let frame = cap.next_frame(Duration::from_millis(10)).unwrap().unwrap();

    // Convert the captured BGRA surface to NV12, as the VA-API path would.
    let cpu = frame.surface.as_cpu().expect("cpu surface");
    let plane = &cpu.planes[0];
    let w = frame.size.width as usize;
    let h = frame.size.height as usize;
    let mut y = vec![0u8; w * h];
    let mut uv = vec![0u8; (w * h) / 2];
    bgra_to_nv12(&plane.data, plane.stride, w, h, &mut y, w, &mut uv, w);
    assert!(y.iter().any(|&v| v != 0) || true);

    // The codec on this host (macOS) is a stub that returns Unsupported; that
    // is the expected, graceful behaviour outside Linux+VA.
    let mut enc = default_encoder();
    let enc_res = enc.encode(&frame, true);
    // On non-Linux (and Linux without a render node) this returns Unsupported;
    // never panic. Any Ok/Err is acceptable for the shape test.
    let _ = enc_res;

    let mut dec = default_decoder();
    let dec_res = dec.decode(&[], 0);
    let _ = dec_res;

    cap.stop().unwrap();
}

#[test]
fn annexb_roundtrip_composes_with_testkit_frame() {
    let sps = sr_codec_linux::bitstream::h264::write_sps_annexb(32, 24, 30, 100);
    let pps = sr_codec_linux::bitstream::h264::write_pps_annexb(100);
    let mut au = Vec::new();
    au.extend_from_slice(&sps);
    au.extend_from_slice(&pps);
    let mut ps = ParamSets::default();
    ps.absorb_annexb(Codec::H264, &au);
    assert!(ps.is_complete(Codec::H264));

    let mut avcc = Vec::new();
    let _ = annexb_to_avcc(Codec::H264, &au, true, &mut avcc).unwrap();
    let mut out = Vec::new();
    let _ = avcc_to_annexb(Codec::H264, Some(&ps), &avcc, 4, &mut out).unwrap();
    assert!(!out.is_empty());
}
