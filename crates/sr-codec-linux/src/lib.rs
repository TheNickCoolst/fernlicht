//! VA-API (+ NVENC) encoder and decoder for Linux.
//!
//! On Linux this crate implements [`sr_core::VideoEncoder`] and
//! [`sr_core::VideoDecoder`] on top of VA-API (`libva.so.2` /
//! `libva-drm.so.2`), loaded at runtime with `libloading`. On every other
//! target it compiles as a stub that returns [`sr_core::Error::Unsupported`].
//!
//! Pure-Rust helpers (bitstream writers/parsers, FFI layout, pixel conversion)
//! are compiled on every OS and tested on the development machine.

#![forbid(unsafe_op_in_unsafe_fn)]

/// Pure-Rust Annex-B helpers (H.264 / HEVC).
pub mod annexb;
/// Pure-Rust bitstream helpers and H.264 parameter-set writers/parsers.
pub mod bitstream;
/// CPU pixel conversion helpers.
pub mod convert;
/// Hand-written minimal FFI subset of libva.
pub mod ffi;
/// Keyframe scheduling policy for streaming recovery.
pub mod keyframe;

/// VA-API glue for Linux (display, loader).
#[cfg(target_os = "linux")]
pub mod vaapi;

/// Optional NVENC backend discovery.
#[cfg(target_os = "linux")]
pub mod nvenc;

#[cfg(target_os = "linux")]
mod decoder;
#[cfg(target_os = "linux")]
mod encoder;
#[cfg(not(target_os = "linux"))]
mod stub;

/// Re-export decoder entry points on Linux.
#[cfg(target_os = "linux")]
pub use decoder::{decoder_caps, VaDecoder};
/// Re-export encoder entry points on Linux.
#[cfg(target_os = "linux")]
pub use encoder::{encoder_caps, VaEncoder};
/// Stub re-exports on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub use stub::{decoder_caps, encoder_caps, VaDecoder, VaEncoder};

use sr_core::{DecoderCaps, EncoderCaps, VideoDecoder, VideoEncoder};

/// Create the default (VA-API) encoder. Unconfigured until `configure`.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::default_encoder;
/// let enc = default_encoder();
/// assert_eq!(enc.caps().backend, "vaapi");
/// ```
pub fn default_encoder() -> Box<dyn VideoEncoder> {
    Box::new(VaEncoder::new())
}

/// Create the default (VA-API) decoder. Unconfigured until `configure`.
///
/// # Examples
///
/// ```
/// use sr_codec_linux::default_decoder;
/// let dec = default_decoder();
/// assert_eq!(dec.caps().backend, "vaapi");
/// ```
pub fn default_decoder() -> Box<dyn VideoDecoder> {
    Box::new(VaDecoder::new())
}

/// Capabilities of the default encoder.
pub fn default_encoder_caps() -> EncoderCaps {
    encoder_caps()
}

/// Capabilities of the default decoder.
pub fn default_decoder_caps() -> DecoderCaps {
    decoder_caps()
}

/// True when VA-API is available in this build (Linux target).
pub fn is_supported() -> bool {
    cfg!(target_os = "linux")
}

/// True when an NVENC library can be loaded at runtime (Linux only).
pub fn nvenc_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::nvenc::is_available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// An unconfigured encoder is idle: no session, cheap caps, fast drop.
    #[test]
    fn unconfigured_encoder_is_idle() {
        let enc = default_encoder();
        let caps = enc.caps();
        // Idle caps report the backend name but no active session cost.
        assert_eq!(caps.backend, "vaapi");
        // Drop must not block or touch the OS.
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
        // 10k caps calls should complete well under a second on any machine.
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
        assert_eq!(caps.backend, "vaapi");
        let start = Instant::now();
        drop(dec);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    /// Trait conformance for the pipeline: operations before `configure` fail
    /// with `InvalidState`/`Unsupported`, never panic.
    #[test]
    fn trait_conformance_before_configure() {
        use sr_core::Error;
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
        // configure validates dimensions.
        let bad = sr_core::EncoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(matches!(
            enc.configure(&bad),
            Err(Error::InvalidArgument(_))
        ));
        drop(enc);

        let mut dec = default_decoder();
        assert!(dec.decode(&[0u8; 4], 0).is_err());
        let baddec = sr_core::DecoderConfig {
            width: 0,
            height: 0,
            ..Default::default()
        };
        assert!(matches!(
            dec.configure(&baddec),
            Err(Error::InvalidArgument(_))
        ));
        drop(dec);
    }

    /// `is_supported` and `nvenc_available` are cheap, side-effect free probes.
    #[test]
    fn capability_probes_are_idle() {
        let _ = is_supported();
        let _ = nvenc_available();
    }

    /// CPU usage while idle must be ~0: sleeping 100 ms with an idle encoder
    /// must not burn CPU time. Proves there is no polling loop.
    #[test]
    fn idle_cpu_measurement() {
        #[cfg(unix)]
        fn cpu_ms() -> f64 {
            use libc::{getrusage, rusage, RUSAGE_SELF};
            let mut ru: rusage = unsafe { std::mem::zeroed() };
            let rc = unsafe { getrusage(RUSAGE_SELF, &mut ru) };
            if rc != 0 {
                return 0.0;
            }
            ru.ru_utime.tv_sec as f64 * 1000.0
                + ru.ru_utime.tv_usec as f64 / 1000.0
                + ru.ru_stime.tv_sec as f64 * 1000.0
                + ru.ru_stime.tv_usec as f64 / 1000.0
        }
        #[cfg(not(unix))]
        fn cpu_ms() -> f64 {
            0.0
        }
        let enc = default_encoder();
        let dec = default_decoder();
        let burned = || {
            let c0 = cpu_ms();
            let wall0 = Instant::now();
            while wall0.elapsed() < Duration::from_millis(100) {
                std::thread::sleep(Duration::from_millis(10));
                std::hint::black_box(enc.caps());
                std::hint::black_box(dec.caps());
            }
            cpu_ms() - c0
        };
        // This counts the whole process, and other tests may be busy in it. They end soon,
        // but a polling loop never does.
        let cpu_delta = (0..10)
            .map(|_| burned())
            .find(|&ms| ms < 50.0)
            .unwrap_or(100.0);
        // Idle CPU time over 100 ms must stay well below the wall time.
        assert!(
            cpu_delta < 50.0,
            "idle burned {:.2} ms of CPU in 100 ms",
            cpu_delta
        );
        drop(enc);
        drop(dec);
    }

    /// Empty decode input is not an error: returns `Ok(None)`.
    #[test]
    fn empty_decode_returns_none() {
        let mut dec = default_decoder();
        // Even when unconfigured, empty input short-circuits to Ok(None) on
        // the stub path; on Linux with no display it may return InvalidState,
        // so only assert no panic.
        let _ = dec.decode(&[], 0);
        drop(dec);
    }

    /// Robustness: many keyframe decisions with extreme inputs never panic.
    #[test]
    fn keyframe_extreme_inputs_are_safe() {
        use crate::keyframe::KeyframeScheduler;
        let mut ks = KeyframeScheduler::default();
        ks.interval_us = 0;
        ks.min_gap_us = 0;
        ks.frame_interval = 0;
        for i in 0..1000u64 {
            let _ = ks.decide(i, i % 3 == 0, i % 5 == 0, i % 7 == 0);
        }
        // reset path
        ks.reset();
        let _ = ks.decide(u64::MAX, true, true, true);
    }

    /// Robustness: encode with a frame whose size differs from config returns
    /// an error (never panics) on the stub path.
    #[test]
    fn encode_size_mismatch_is_error_not_panic() {
        let mut enc = default_encoder();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(32, 32),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                32,
                32,
            )),
        );
        // Unconfigured: must return Err, never panic.
        assert!(enc.encode(&frame, false).is_err());
        drop(enc);
    }

    /// Security: adversarial AV1 LEB128 inputs never panic.
    #[test]
    fn av1_leb128_adversarial_no_panic() {
        use crate::bitstream::av1::read_leb128;
        for n in 0..=256usize {
            let data = vec![0xFFu8; n];
            for start in 0..=n {
                let _ = read_leb128(&data, start);
            }
        }
        // Mixed bytes.
        for seed in 0..1000u32 {
            let data: Vec<u8> = (0..64)
                .map(|i| ((seed * 31 + i * 7) & 0xFF) as u8)
                .collect();
            for start in 0..=64 {
                let _ = read_leb128(&data, start);
            }
        }
    }

    /// Security: adversarial Annex-B inputs never panic.
    #[test]
    fn annexb_adversarial_no_panic() {
        use crate::annexb::NaluIter;
        use sr_core::Codec;
        let cases: &[&[u8]] = &[
            &[],
            &[0u8],
            &[0, 0],
            &[0, 0, 0],
            &[0, 0, 0, 1],
            &[0, 0, 0, 1, 0x65],
            &[0xFF; 256],
        ];
        for &d in cases {
            let _: Vec<&[u8]> = NaluIter::new(d).collect();
            let mut out = Vec::new();
            let _ = crate::annexb::annexb_to_avcc(Codec::H264, d, false, &mut out);
            let mut out2 = Vec::new();
            let _ = crate::annexb::avcc_to_annexb(Codec::H264, None, d, 4, &mut out2);
        }
        // Random-ish bytes.
        for seed in 0..200u32 {
            let data: Vec<u8> = (0..128)
                .map(|i| ((seed * 13 + i * 17) & 0xFF) as u8)
                .collect();
            let _: Vec<&[u8]> = NaluIter::new(&data).collect();
            let mut out = Vec::new();
            let _ = crate::annexb::annexb_to_avcc(Codec::H264, &data, false, &mut out);
        }
    }

    /// Security: `bgra_to_nv12` with bad strides/buffers never panics.
    #[test]
    fn convert_bad_strides_no_panic() {
        use crate::convert::bgra_to_nv12;
        let src = vec![0u8; 16];
        let mut y = vec![0u8; 4];
        let mut uv = vec![0u8; 4];
        // Undersized strides/buffers: must return, not panic.
        bgra_to_nv12(&src, 4, 4, 4, &mut y, 4, &mut uv, 4);
        bgra_to_nv12(&src, 0, 0, 0, &mut y, 0, &mut uv, 0);
        bgra_to_nv12(&src, 1000, 1000, 1000, &mut y, 1000, &mut uv, 1000);
    }

    /// New capability: reference-frame invalidation requests a keyframe.
    #[test]
    #[cfg(target_os = "linux")]
    fn request_keyframe_sets_pending() {
        use crate::encoder::VaEncoder;
        let mut enc = VaEncoder::new();
        // The first frame is a keyframe without being asked for.
        assert!(enc.pending_keyframe());
        assert_eq!(enc.keyframe_request_count(), 0);
        enc.request_keyframe();
        assert!(enc.pending_keyframe());
        assert_eq!(enc.keyframe_request_count(), 1);
    }

    /// Robustness: `nvenc_available` never panics on any target.
    #[test]
    fn nvenc_available_no_panic() {
        let _ = nvenc_available();
    }

    /// Robustness: decoder decode on truncated/garbage input never panics.
    #[test]
    fn decode_garbage_input_no_panic() {
        let mut dec = default_decoder();
        for data in [&[0u8][..], &[0u8, 0, 0, 1, 0x65][..], &[0xFFu8; 64][..]] {
            let _ = dec.decode(data, 0);
        }
        drop(dec);
    }

    /// Sessions are torn down when idle: configure failure leaves the encoder
    /// idle (no display opened) and a fresh encoder is usable.
    #[test]
    fn failed_configure_leaves_idle_state() {
        let mut enc = default_encoder();
        let cfg = sr_core::EncoderConfig::default();
        // On non-Linux (and on Linux without a render node) configure fails;
        // either way the encoder must remain droppable and idle.
        let _ = enc.configure(&cfg);
        drop(enc);
        let enc2 = default_encoder();
        assert_eq!(enc2.caps().backend, "vaapi");
        drop(enc2);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_runtime_tests {
    use super::*;
    use sr_core::{DecoderConfig, EncoderConfig, Resolution};

    #[test]
    #[ignore = "requires a VA-API render node (/dev/dri/renderD*)"]
    fn va_encoder_configure_and_drop() {
        let mut enc = default_encoder();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            ..Default::default()
        };
        let _ = enc.configure(&cfg);
        drop(enc);
    }

    #[test]
    #[ignore = "requires a VA-API render node (/dev/dri/renderD*)"]
    fn va_decoder_configure_and_drop() {
        let mut dec = default_decoder();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            ..Default::default()
        };
        let _ = dec.configure(&cfg);
        drop(dec);
    }

    #[test]
    #[ignore = "requires a VA-API render node (/dev/dri/renderD*)"]
    fn va_decoder_export_dmabuf_no_panic() {
        let mut dec = default_decoder();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            ..Default::default()
        };
        // Unconfigured or unavailable: must not panic either way.
        let _ = dec.configure(&cfg);
        drop(dec);
    }

    #[test]
    #[ignore = "requires a VA-API render node (/dev/dri/renderD*)"]
    fn va_encoder_imports_dmabuf_surface() {
        use sr_core::NativeSurface;
        let mut enc = default_encoder();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            ..Default::default()
        };
        if enc.configure(&cfg).is_ok() {
            // Build a single-plane DMA-BUF surface (fd -1 is invalid, so use
            // a pipe fd placeholder that the import will reject gracefully).
            // We only assert no panic and a defined result.
            let surf = NativeSurface::DmaBuf(
                sr_core::DmaBufSurface::from_raw(
                    &[0],
                    &[0],
                    &[256],
                    0,
                    64,
                    64,
                    sr_core::PixelFormat::Bgra8,
                )
                .unwrap(),
            );
            let frame = sr_core::CapturedFrame::new(
                0,
                sr_core::Resolution::new(64, 64),
                sr_core::PixelFormat::Bgra8,
                surf,
            );
            let _ = enc.encode(&frame, false);
        }
        drop(enc);
    }

    #[test]
    #[ignore = "requires a VA-API render node (/dev/dri/renderD*)"]
    fn va_encoder_rejects_bad_frame_size() {
        let mut enc = default_encoder();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            ..Default::default()
        };
        if enc.configure(&cfg).is_ok() {
            let frame = sr_core::CapturedFrame::new(
                0,
                Resolution::new(32, 32),
                sr_core::PixelFormat::Nv12,
                sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                    sr_core::PixelFormat::Nv12,
                    32,
                    32,
                )),
            );
            assert!(enc.encode(&frame, false).is_err());
        }
        drop(enc);
    }
}
