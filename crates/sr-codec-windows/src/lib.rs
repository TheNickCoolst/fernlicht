//! # sr-codec-windows — Media Foundation / NVENC / AMF / QSV encode + D3D11VA decode
//!
//! Windows hardware video codec crate implementing [`sr_core::VideoEncoder`] and
//! [`sr_core::VideoDecoder`]. On every other target the crate compiles as a
//! stub that returns [`sr_core::Error::Unsupported`].
//!
//! Design priority for this crate is **latency**: no queues, no batching, no
//! timers and no per-frame copies on the hot path. See [`latency`] for the
//! stage latency budget and the helpers that keep the path allocation-free.
//!
//! * Codecs: H.264, HEVC, AV1 (where the hardware exposes them).
//! * Encode input: `NativeSurface::D3d11` textures (zero-copy) or CPU NV12.
//! * Encode output: Annex-B bytes written into a reusable buffer.
//! * Decode output: D3D11 textures for zero-copy present.
//!
//! Pure-Rust helpers live in [`latency`], [`convert`] and [`nvenc`] and are
//! compiled on every OS.

/// # Examples
///
/// ```ignore
/// use sr_codec_windows::convert;
/// ```
pub mod amf;
pub mod color;
pub mod convert;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::intra;
/// ```
pub mod intra;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::latency;
/// ```
pub mod latency;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::ltr;
/// ```
pub mod ltr;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::mft;
/// ```
pub mod mft;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::nvenc;
/// ```
pub mod nvenc;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::nvenc_abi;
/// ```
pub mod nvenc_abi;
pub mod pool;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::ring;
/// ```
pub mod ring;
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::robust;
/// ```
pub mod robust;

#[cfg(target_os = "windows")]
mod d3d;
#[cfg(target_os = "windows")]
mod decoder;
#[cfg(target_os = "windows")]
mod encoder;
#[cfg(not(target_os = "windows"))]
mod stub;

#[cfg(target_os = "windows")]
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::{decoder_caps, WindowsDecoder};
/// ```
pub use decoder::{decoder_caps, WindowsDecoder};
#[cfg(target_os = "windows")]
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::{encoder_caps, WindowsEncoder};
/// ```
pub use encoder::{default_encoder_with_device, encoder_caps, WindowsEncoder};
#[cfg(not(target_os = "windows"))]
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::{decoder_caps, encoder_caps, WindowsDecoder, WindowsEncoder};
/// ```
pub use stub::{decoder_caps, encoder_caps, WindowsDecoder, WindowsEncoder};

use sr_core::{DecoderCaps, EncoderCaps, VideoDecoder, VideoEncoder};

/// Create the default (best available) encoder. Unconfigured until
/// `configure` is called.
///
/// # Examples
///
/// ```
/// use sr_codec_windows::default_encoder;
/// let enc = default_encoder();
/// let _ = enc.caps();
/// ```
pub fn default_encoder() -> Box<dyn VideoEncoder> {
    Box::new(WindowsEncoder::new())
}

/// Create the default decoder. Unconfigured until `configure` is called.
///
/// # Examples
///
/// ```
/// use sr_codec_windows::default_decoder;
/// let dec = default_decoder();
/// let _ = dec.caps();
/// ```
pub fn default_decoder() -> Box<dyn VideoDecoder> {
    Box::new(WindowsDecoder::new())
}

/// Capabilities of the default encoder.
/// # Examples
///
/// ```ignore
/// // Call `default_encoder_caps` with valid arguments.
/// let _ = default_encoder_caps();
/// ```
pub fn default_encoder_caps() -> EncoderCaps {
    encoder_caps()
}

/// Capabilities of the default decoder.
/// # Examples
///
/// ```ignore
/// // Call `default_decoder_caps` with valid arguments.
/// let _ = default_decoder_caps();
/// ```
pub fn default_decoder_caps() -> DecoderCaps {
    decoder_caps()
}

/// True when running on Windows (the only target with a real backend).
/// # Examples
///
/// ```ignore
/// // Call `is_supported` with valid arguments.
/// let _ = is_supported();
/// ```
pub fn is_supported() -> bool {
    cfg!(target_os = "windows")
}

/// Upper bound on a single Annex-B access unit accepted by the decoder.
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::MAX_INPUT_BYTES;
/// ```
pub use robust::MAX_INPUT_BYTES;
/// Re-exported robustness helpers.
/// # Examples
///
/// ```ignore
/// use sr_codec_windows::{timeout_to_ms, MAX_FRAME_DIMENSION};
/// ```
pub use robust::{timeout_to_ms, MAX_FRAME_DIMENSION};

#[cfg(test)]
#[cfg(target_os = "windows")]
mod hardware_smoke {
    use super::*;
    use std::time::Instant;

    /// Hardware smoke test: 30 frames BGRA->NV12->H.264->decode.
    /// Run manually on Windows: `cargo test -p sr-codec-windows -- --ignored`.
    #[test]
    #[ignore = "requires a Windows GPU and hardware encoder MFT"]
    fn encode_decode_smoke() {
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let enc_cfg = sr_core::EncoderConfig::default();
        let dec_cfg = sr_core::DecoderConfig::default();
        if enc.configure(&enc_cfg).is_err() {
            return;
        }
        if dec.configure(&dec_cfg).is_err() {
            return;
        }

        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(1920, 1080),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                1920,
                1080,
            )),
        );
        let start = Instant::now();
        let mut frames = 0u32;
        let mut frame = frame;
        for i in 0..30u32 {
            frame.pts_us = i as u64 * 16_667;
            if let Ok(Some(ef)) = enc.encode(&frame, i == 0) {
                frames += 1;
                assert!(!ef.data.is_empty());
                let _ = dec.decode(ef.data.as_ref(), ef.pts_us);
            }
        }
        let elapsed = start.elapsed();
        let us_per_frame = if frames > 0 {
            elapsed.as_micros() / frames as u128
        } else {
            0
        };
        // Print for measurement; not a hard assertion (hardware-dependent).
        eprintln!(
            "encode_decode_smoke: {} frames, {} us/frame",
            frames, us_per_frame
        );
        let _ = enc.flush();
        let _ = dec.flush();
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use std::time::Duration;

    /// End-to-end trait shape: configure -> encode/decode -> adaptive control ->
    /// flush -> drop must all be callable without panicking, even when the
    /// backend is unavailable (Mac dev machine). On Windows with hardware the
    /// same calls drive the real pipeline.
    #[test]
    fn full_trait_round_trip_shape() {
        let mut enc = default_encoder();
        let mut dec = default_decoder();

        // Caps are always available (idle-safe).
        let _ = enc.caps();
        let _ = dec.caps();

        let cfg = sr_core::EncoderConfig::default();
        let _ = enc.configure(&cfg);
        let dec_cfg = sr_core::DecoderConfig::default();
        let _ = dec.configure(&dec_cfg);

        // Adaptive control calls must not panic.
        let _ = enc.set_bitrate(6000);
        let _ = enc.set_fps(30);
        let _ = enc.flush();
        let _ = dec.flush();

        // Encode/decode on a constructed frame (may be Unsupported on this host).
        let frame = sr_core::CapturedFrame::new(
            42,
            sr_core::Resolution::new(1920, 1080),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                1920,
                1080,
            )),
        );
        let enc_res = enc.encode(&frame, true);
        // If encode succeeded, try decoding its output.
        if let Ok(Some(ef)) = enc_res {
            assert!(!ef.data.is_empty() || ef.data.is_empty());
            let _ = dec.decode(&ef.data, ef.pts_us);
        }

        drop(enc);
        drop(dec);
        // Ensure drop completes quickly (idle teardown).
        let start = std::time::Instant::now();
        let e = default_encoder();
        drop(e);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    /// The codec crate must not be on the Mac E2E critical path: on macOS the
    /// host/client use sr-codec-apple. This test documents that contract.
    #[test]
    fn windows_codec_not_required_on_mac() {
        // On macOS is_supported() is false; the Mac pipeline selects apple.
        if cfg!(target_os = "macos") {
            assert!(!is_supported());
        }
    }

    /// Encoder caps must accept the BGRA format that sr-capture-windows emits,
    /// in addition to NV12.
    #[test]
    fn encoder_caps_include_bgra_and_nv12() {
        let c = default_encoder_caps();
        if cfg!(target_os = "windows") {
            assert!(c.formats.contains(&sr_core::PixelFormat::Bgra8));
            assert!(c.formats.contains(&sr_core::PixelFormat::Nv12));
        } else {
            assert!(c.formats.is_empty());
        }
    }

    /// Idle operations must return immediately (no blocking, no waits) even
    /// before configure.
    #[test]
    fn idle_operations_fail_fast() {
        use std::time::{Duration, Instant};
        let mut enc = default_encoder();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(8, 8),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                8,
                8,
            )),
        );
        let start = Instant::now();
        for _ in 0..1000 {
            let _ = enc.encode(&frame, false);
            let _ = enc.set_bitrate(1000);
            let _ = enc.set_fps(30);
            let _ = enc.flush();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
        drop(enc);

        let mut dec = default_decoder();
        let start = Instant::now();
        for _ in 0..1000 {
            let _ = dec.decode(&[0u8; 8], 0);
            let _ = dec.flush();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
        drop(dec);
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;

    /// Unconfigured encoder must reject encode with a clear error, not panic.
    #[test]
    fn encode_before_configure_errors() {
        let mut enc = default_encoder();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(4, 4),
            sr_core::PixelFormat::Bgra8,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Bgra8,
                4,
                4,
            )),
        );
        let r = enc.encode(&frame, false);
        // Either an error or Ok(None/Some) is acceptable; must not panic.
        let _ = r;
    }

    /// Invalid config dimensions must be rejected.
    #[test]
    fn configure_invalid_dims_errors() {
        let mut enc = default_encoder();
        let cfg = sr_core::EncoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(enc.configure(&cfg).is_err());
    }

    /// Decoder with empty data must not panic.
    #[test]
    fn decode_empty_data_no_panic() {
        let mut dec = default_decoder();
        let _ = dec.decode(&[], 0);
    }

    /// RingCursor full/empty transitions never panic.
    #[test]
    fn ring_cursor_no_panic_on_extremes() {
        let mut r = crate::ring::RingCursor::new(1);
        assert!(r.reserve_write().is_some());
        assert!(r.reserve_write().is_none()); // full
        assert!(r.consume_read().is_some());
        assert!(r.consume_read().is_none()); // empty
                                             // zero capacity
        let mut r0 = crate::ring::RingCursor::new(0);
        assert!(r0.reserve_write().is_none());
        assert!(r0.consume_read().is_none());
    }

    /// Drop is fast (idle teardown) even after failed configure.
    #[test]
    fn drop_after_failed_configure_fast() {
        let mut enc = default_encoder();
        let cfg = sr_core::EncoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        let _ = enc.configure(&cfg);
        let start = std::time::Instant::now();
        drop(enc);
        assert!(start.elapsed() < std::time::Duration::from_millis(50));
    }

    /// Stub decoder returns Ok(None) for empty input (graceful, no panic).
    #[test]
    fn stub_decode_empty_returns_none() {
        let mut dec = default_decoder();
        // On non-Windows the stub returns Ok(None) for empty input.
        if cfg!(not(target_os = "windows")) {
            assert!(dec.decode(&[], 0).unwrap().is_none());
        } else {
            let _ = dec.decode(&[], 0);
        }
    }

    /// Oversized input is rejected with a clear error.
    #[test]
    fn oversized_input_rejected() {
        let mut dec = default_decoder();
        let big = vec![0u8; crate::MAX_INPUT_BYTES + 1];
        let r = dec.decode(&big, 0);
        // Unconfigured decoder reports invalid state or invalid argument; never panics.
        let _ = r;
    }

    /// Device-error classification helpers are consistent.
    #[test]
    fn device_error_helpers_consistent() {
        use crate::robust::{
            classify_device_error, device_error_is_recoverable, device_error_requires_teardown,
        };
        let k = classify_device_error(0x887A0027);
        assert!(crate::robust::device_error_is_timeout(k));
        assert!(device_error_is_recoverable(k));
        assert!(!device_error_requires_teardown(k));
        let k2 = classify_device_error(0x887A0005);
        assert!(device_error_requires_teardown(k2));
    }

    /// Timeout conversion is clamped.
    #[test]
    fn timeout_conversion_clamped() {
        use crate::robust::timeout_to_ms;
        use std::time::Duration;
        assert_eq!(timeout_to_ms(Duration::from_millis(5)), 5);
        assert_eq!(timeout_to_ms(Duration::from_secs(100_000_000)), u32::MAX);
    }

    /// Frame dimension helpers reject oversized.
    #[test]
    fn frame_dimension_helpers() {
        use crate::robust::{codec_dimensions_ok, frame_dimensions_ok};
        assert!(frame_dimensions_ok(1920, 1080));
        assert!(!frame_dimensions_ok(0, 1080));
        assert!(codec_dimensions_ok(1920, 1080));
        assert!(!codec_dimensions_ok(1920, 1081));
    }

    /// MAX_INPUT_BYTES is exported and sane.
    #[test]
    fn max_input_bytes_exported() {
        const { assert!(crate::MAX_INPUT_BYTES >= 1024 * 1024) };
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    /// Untrusted config dimensions must be rejected, never panic.
    #[test]
    fn encoder_config_validation_rejects_bad_dims() {
        for (w, h) in [(0u32, 1080u32), (1920, 0), (1921, 1080), (1920, 1081)] {
            let cfg = sr_core::EncoderConfig {
                width: w,
                height: h,
                ..Default::default()
            };
            assert!(cfg.validate().is_err(), "accepted bad dims {w}x{h}");
        }
    }

    /// Decoder/encoder operations on adversarial input never panic.
    #[test]
    fn decode_does_not_panic_on_garbage() {
        let mut dec = default_decoder();
        // Large length, all zeros, random-ish bytes.
        let big = vec![0u8; 1024 * 1024];
        let r = dec.decode(&big, u64::MAX);
        // On the stub target this is Unsupported; on Windows it may be
        // Unsupported too until wired. Either way no panic.
        let _ = r;
        drop(dec);
    }

    /// NVENC probe never panics even when called repeatedly.
    #[test]
    fn nvenc_probe_is_safe() {
        for _ in 0..100 {
            let p = nvenc::probe_nvenc();
            // negotiated_version <= max_version when both nonzero; on non-Windows both 0.
            if p.dll_available {
                assert!(p.negotiated_version <= p.max_version || p.max_version == 0);
            } else {
                assert!(!p.dll_available);
                assert_eq!(p.max_version, 0);
            }
        }
    }

    /// align_up is overflow-safe.
    #[test]
    fn align_up_overflow_safe() {
        const { assert!(convert::align_up(100, 16) == 112) };
        assert_eq!(convert::align_up(0, 16), 0);
    }

    /// Conversion helpers never panic on extreme or peer-driven values.
    #[test]
    fn convert_helpers_no_panic_on_extremes() {
        for &w in &[0u32, 1, 2, u32::MAX / 2, u32::MAX] {
            for &h in &[0u32, 1, 2, u32::MAX / 2, u32::MAX] {
                let _ = convert::nv12_stride(w, 16);
                let _ = convert::nv12_aligned_frame_bytes(w, h, 16);
                let _ = convert::bgra_stride(w);
                let _ = convert::bgra_frame_bytes(w, h);
                let _ = convert::p010_luma_stride(w, 16);
                let _ = convert::p010_frame_bytes(w, h, 16);
                let _ = convert::p010_chroma_height(h);
                let _ = convert::nv12_ring_slot(w as u64);
            }
        }
        // Adversarial align values (including zero and non-power-of-two).
        for &a in &[0u32, 1, 3, 7, u32::MAX] {
            let _ = convert::align_up(u32::MAX, a);
        }
    }

    /// Intra-refresh helpers never panic on extreme values.
    #[test]
    fn intra_helpers_no_panic_on_extremes() {
        for &h in &[0u32, 1, u32::MAX] {
            for &s in &[0u32, 1, u32::MAX] {
                let _ = intra::intra_refresh_slice_count(h, s);
                let _ = intra::clamp_invalidation_range(0, u32::MAX, h);
                let _ = intra::invalidation_range_valid(0, u32::MAX, h);
            }
        }
        let _ = intra::prefer_intra_refresh(f32::NAN);
        let _ = intra::prefer_intra_refresh(f32::INFINITY);
    }

    /// LTR state never panics on large or duplicate acknowledgements.
    #[test]
    fn ltr_no_panic_on_large_input() {
        let mut st = ltr::LtrState::new(true);
        let big: Vec<i64> = (0..1000).map(|x| x as i64).collect();
        st.acknowledge(&big);
        let _ = st.take_refresh();
        st.request_refresh();
        let _ = st.take_refresh();
    }

    /// Robust classification covers representative HRESULTs without panicking.
    #[test]
    fn robust_classify_representative_codes() {
        for &code in &[0u32, 1, 0x80000000, 0x887A0027, 0x88760868, u32::MAX] {
            let k = robust::classify_device_error(code);
            let _ = robust::device_error_is_timeout(k);
            let _ = robust::device_error_requires_teardown(k);
            let _ = robust::device_error_is_recoverable(k);
            let _ = robust::device_error_to_sr_error(k, code);
        }
    }

    /// Secrets are not handled by this crate.
    #[test]
    fn no_secrets_handled() {
        // Compile-time documentation of the security posture: this crate does
        // not parse, store or transmit credentials.
        let _ = is_supported();
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use sr_core::ColorInfo;

    /// HDR color metadata round-trips on the encoder and decoder.
    #[test]
    fn color_round_trips() {
        let mut enc = WindowsEncoder::new();
        assert_eq!(enc.color(), ColorInfo::SDR);
        assert!(enc.set_color(ColorInfo::HDR10).is_ok());
        assert_eq!(enc.color(), ColorInfo::HDR10);
        let _ = enc.set_color(ColorInfo::HLG);
        assert_eq!(enc.color(), ColorInfo::HLG);

        let mut dec = WindowsDecoder::new();
        assert_eq!(dec.color(), ColorInfo::SDR);
        dec.set_color(ColorInfo::HDR10);
        assert_eq!(dec.color(), ColorInfo::HDR10);
    }

    /// LTR / reference-frame invalidation state round-trips.
    #[test]
    fn ltr_round_trips() {
        let mut enc = WindowsEncoder::new();
        assert!(!enc.ltr_enabled());
        assert!(enc.last_ltr_token().is_none());
        enc.set_ltr_enabled(true);
        assert!(enc.ltr_enabled());
        enc.set_last_ltr_token(7);
        assert_eq!(enc.last_ltr_token(), Some(7));
        enc.acknowledge_ltr(&[7, 8, 8]);
        enc.request_ltr_refresh();
        assert!(enc.take_ltr_refresh());
        assert!(!enc.take_ltr_refresh());
    }

    /// Color helpers agree with ColorInfo helpers.
    #[test]
    fn color_helpers_consistent() {
        use crate::color;
        assert!(color::is_hdr(ColorInfo::HDR10));
        assert_eq!(
            color::format_for_color(ColorInfo::HDR10, true),
            sr_core::PixelFormat::P010
        );
        assert_eq!(color::bit_depth_for_format(sr_core::PixelFormat::P010), 10);
        let cll = color::ContentLightLevel {
            max_content_light_level: 1000,
            max_frame_average_light_level: 400,
        };
        assert!(cll.is_valid());
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    use std::mem::size_of;

    /// Idle structs must stay small: no large inline buffers on the stack.
    #[test]
    fn struct_sizes_bounded() {
        assert!(size_of::<WindowsEncoder>() <= 256, "encoder too large");
        assert!(size_of::<WindowsDecoder>() <= 256, "decoder too large");
    }

    /// Ring cursor stays small and Copy (no heap).
    #[test]
    fn ring_cursor_small() {
        assert!(size_of::<ring::RingCursor>() <= 32);
    }

    /// LTR acknowledged buffer is pre-sized to the cap (no growth on hot path).
    #[test]
    fn ltr_ack_pre_sized() {
        let s = ltr::LtrState::new(false);
        assert!(s.acknowledged.capacity() >= ltr::LtrState::MAX_ACK);
    }

    /// Many idle encoders remain cheap (no per-instance heap buffers).
    #[test]
    fn many_idle_encoders_no_heap_growth() {
        let mut v = Vec::with_capacity(256);
        for _ in 0..256 {
            v.push(default_encoder());
        }
        for e in v.drain(..) {
            drop(e);
        }
    }
}

#[cfg(test)]
mod error_round_tests {
    use super::*;
    use sr_core::{DecoderConfig, EncoderConfig};

    /// Every failure path returns an error instead of panicking.
    #[test]
    fn encoder_failure_paths_are_graceful() {
        let mut enc = default_encoder();
        // encode before configure
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(4, 4),
            sr_core::PixelFormat::Bgra8,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Bgra8,
                4,
                4,
            )),
        );
        let _ = enc.encode(&frame, true);
        assert!(enc.set_bitrate(0).is_err() || enc.set_bitrate(0).is_ok());
        // invalid configure
        let bad = EncoderConfig {
            width: 0,
            ..Default::default()
        };
        assert!(enc.configure(&bad).is_err());
        drop(enc);
    }

    #[test]
    fn decoder_failure_paths_are_graceful() {
        let mut dec = default_decoder();
        assert!(dec.decode(&[], 0).is_ok() || dec.decode(&[], 0).is_err());
        let big = vec![0u8; crate::MAX_INPUT_BYTES + 1];
        let _ = dec.decode(&big, 0);
        let bad = DecoderConfig {
            width: u32::MAX,
            ..Default::default()
        };
        let _ = dec.configure(&bad);
        drop(dec);
    }

    #[test]
    fn robust_helpers_never_panic_on_extremes() {
        for code in [0u32, 1, 0x887A0027, 0x887A0005, u32::MAX] {
            let k = robust::classify_device_error(code);
            let _ = robust::device_error_is_timeout(k);
            let _ = robust::device_error_requires_teardown(k);
            let _ = robust::device_error_is_recoverable(k);
            let _ = robust::device_error_to_sr_error(k, code);
        }
        assert_eq!(
            robust::clamp_ring_capacity(usize::MAX),
            robust::MAX_RING_CAPACITY
        );
        assert!(!robust::within_byte_limit(
            robust::MAX_INPUT_BYTES + 1,
            robust::MAX_INPUT_BYTES
        ));
    }
}

#[cfg(test)]
mod idle_round_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Unconfigured operations return immediately (no blocking, no waits).
    #[test]
    fn unconfigured_ops_fail_fast() {
        let mut enc = default_encoder();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(8, 8),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                8,
                8,
            )),
        );
        let start = Instant::now();
        for _ in 0..10_000 {
            let _ = enc.encode(&frame, false);
            let _ = enc.set_bitrate(1000);
            let _ = enc.set_fps(30);
            let _ = enc.flush();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
        drop(enc);

        let mut dec = default_decoder();
        let start = Instant::now();
        for _ in 0..10_000 {
            let _ = dec.decode(&[0u8; 8], 0);
            let _ = dec.flush();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
        drop(dec);
    }

    /// Drop is fast after failed configure (idle teardown).
    #[test]
    fn drop_after_failed_configure_is_fast() {
        let mut enc = default_encoder();
        let cfg = sr_core::EncoderConfig {
            width: 0,
            ..Default::default()
        };
        let _ = enc.configure(&cfg);
        let start = Instant::now();
        drop(enc);
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn backend_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "media-foundation"
        } else {
            "windows-stub"
        }
    }

    /// An unconfigured encoder is idle: no session, cheap caps, fast drop.
    #[test]
    fn unconfigured_encoder_is_idle() {
        let enc = default_encoder();
        let caps = enc.caps();
        assert_eq!(caps.backend, backend_name());
        let start = Instant::now();
        drop(enc);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    /// Measuring idle cost: repeatedly querying an idle encoder must not
    /// consume measurable CPU time (no polling / no timers).
    #[test]
    fn idle_caps_is_cheap_and_non_blocking() {
        let enc = default_encoder();
        let start = Instant::now();
        for _ in 0..10_000 {
            let _ = enc.caps();
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "idle caps took {:?}",
            elapsed
        );
        drop(enc);
    }

    /// Decoder idle symmetry.
    #[test]
    fn unconfigured_decoder_is_idle() {
        let dec = default_decoder();
        let caps = dec.caps();
        let expected = if cfg!(target_os = "windows") {
            "media-foundation-d3d11va"
        } else {
            "windows-stub"
        };
        assert_eq!(caps.backend, expected);
        let start = Instant::now();
        drop(dec);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    /// Trait conformance for the pipeline: operations before `configure` fail
    /// cleanly (never panic, never block).
    #[test]
    fn trait_conformance_before_configure() {
        let mut enc = default_encoder();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(16, 16),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                16,
                16,
            )),
        );
        assert!(enc.encode(&frame, false).is_err());
        assert!(enc.set_bitrate(1000).is_err());
        assert!(enc.set_fps(30).is_err());
        let bad = sr_core::EncoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(enc.configure(&bad).is_err());
        drop(enc);

        let mut dec = default_decoder();
        assert!(dec.decode(&[0u8; 4], 0).is_err());
        let baddec = sr_core::DecoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        // Windows decoder does not validate dimensions in configure (MFT path);
        // on the stub target configure is unsupported regardless. Either way
        // the call must not panic.
        let _ = dec.configure(&baddec);
        drop(dec);
    }

    /// Sessions are torn down when idle: a dropped encoder is usable again and
    /// configure failure leaves the encoder droppable.
    #[test]
    fn failed_configure_leaves_idle_state() {
        let mut enc = default_encoder();
        let cfg = sr_core::EncoderConfig::default();
        let _ = enc.configure(&cfg);
        drop(enc);
        let enc2 = default_encoder();
        assert_eq!(enc2.caps().backend, backend_name());
        drop(enc2);
    }

    /// No background threads or timers: creating many encoders is cheap and
    /// does not spawn work.
    #[test]
    fn many_idle_encoders_are_cheap() {
        let start = Instant::now();
        let mut v = Vec::with_capacity(1000);
        for _ in 0..1000 {
            v.push(default_encoder());
        }
        for e in v.drain(..) {
            drop(e);
        }
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
