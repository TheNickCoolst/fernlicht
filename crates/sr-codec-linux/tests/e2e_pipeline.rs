use sr_codec_linux::{default_decoder, default_encoder};
use sr_core::{
    CapturedFrame, CpuFrame, DecoderConfig, EncoderConfig, Error, NativeSurface, PixelFormat,
    Resolution,
};

#[test]
fn encode_decode_roundtrip_returns_clear_errors_without_hardware() {
    let mut enc = default_encoder();
    let cfg = EncoderConfig {
        width: 64,
        height: 64,
        fps: 30,
        bitrate_kbps: 1000,
        ..Default::default()
    };
    // On the host (no VA-API) configure fails cleanly with Unsupported.
    assert!(enc.configure(&cfg).is_err());

    // Build a CPU captured frame matching the configured size.
    let frame = CapturedFrame::new(
        0,
        Resolution::new(64, 64),
        PixelFormat::Bgra8,
        NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 64, 64)),
    );

    // encode must return an error, never panic, on the (unconfigured) encoder.
    assert!(enc.encode(&frame, true).is_err());

    // Decoder side: without hardware it cannot be configured, and decodes nothing.
    let mut dec = default_decoder();
    let dcfg = DecoderConfig {
        width: 64,
        height: 64,
        ..Default::default()
    };
    assert!(dec.configure(&dcfg).is_err());
    assert!(dec.decode(&[0, 0, 0, 1, 0x65], 0).is_err());
    // Where there is a real decoder, even no data is too early. The stub on other
    // systems has nothing to do then.
    let nothing = dec.decode(&[], 0);
    if cfg!(target_os = "linux") {
        assert!(matches!(nothing, Err(Error::InvalidState(_))));
    } else {
        assert!(matches!(nothing, Ok(None)));
    }
    let _ = dec.flush();
}
