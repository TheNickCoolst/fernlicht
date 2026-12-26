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

    // Decoder side: unconfigured decode returns InvalidState, whatever the data.
    let mut dec = default_decoder();
    let dcfg = DecoderConfig {
        width: 64,
        height: 64,
        ..Default::default()
    };
    assert!(dec.configure(&dcfg).is_err());
    assert!(matches!(dec.decode(&[], 0), Err(Error::InvalidState(_))));
    let _ = dec.flush();
}
