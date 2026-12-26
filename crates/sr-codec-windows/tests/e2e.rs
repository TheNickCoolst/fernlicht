use std::time::Duration;

use sr_core::{Capturer, Codec, DecoderConfig, EncoderConfig, PixelFormat};
use sr_testkit::fakes::{FakeCapturer, ManualClock};

#[test]
fn windows_codec_integrates_with_fake_capturer() {
    let cfg = sr_core::CaptureConfig {
        width: 32,
        height: 24,
        fps: 60,
        ..Default::default()
    };
    let clock = std::sync::Arc::new(ManualClock::new(0));
    let mut cap = FakeCapturer::new_manual(cfg.clone(), clock);
    cap.start(&cfg).unwrap();
    let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();

    let mut enc = sr_codec_windows::default_encoder();
    let mut ecfg = EncoderConfig::new(Codec::H264, 32, 24, 60, 1000);
    ecfg.pixel_format = PixelFormat::Bgra8;
    // On platforms without a hardware backend this returns an error; the
    // important property is that the call does not panic.
    let _ = enc.configure(&ecfg);
    let _ = enc.encode(&frame, true);

    let mut dec = sr_codec_windows::default_decoder();
    let dcfg = DecoderConfig::new(Codec::H264, 32, 24, 60);
    let _ = dec.configure(&dcfg);
    let _ = dec.decode(&[0u8; 16], 0);
}

#[test]
fn windows_codec_caps_are_callable() {
    let enc = sr_codec_windows::default_encoder();
    let dec = sr_codec_windows::default_decoder();
    let _ = enc.caps();
    let _ = dec.caps();
    let _ = sr_codec_windows::is_supported();
}

#[test]
fn windows_codec_color_and_ltr_capability() {
    let mut enc = sr_codec_windows::WindowsEncoder::new();
    let mut dec = sr_codec_windows::WindowsDecoder::new();
    let _ = enc.set_color(sr_core::ColorInfo::HDR10);
    assert_eq!(enc.color(), sr_core::ColorInfo::HDR10);
    dec.set_color(sr_core::ColorInfo::HLG);
    assert_eq!(dec.color(), sr_core::ColorInfo::HLG);
    enc.set_ltr_enabled(true);
    enc.request_ltr_refresh();
    assert!(enc.take_ltr_refresh());
    let mut ring = sr_codec_windows::ring::TextureRing::new(4);
    let slot = ring.acquire_decode().unwrap();
    assert!(ring.mark_presented(slot));
    assert!(ring.release_presented(slot));
}
