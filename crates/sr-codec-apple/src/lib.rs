//! # sr-codec-apple — VideoToolbox encode + decode for SuperRemote
//!
//! Apple-hardware video codec crate implementing [`sr_core::VideoEncoder`] and
//! [`sr_core::VideoDecoder`] on top of VideoToolbox (`VTCompressionSession` /
//! `VTDecompressionSession`). On every other target the crate compiles as a
//! stub that returns [`sr_core::Error::Unsupported`].
//!
//! * Codecs: H.264 (High) and HEVC (Main / Main10), hardware only.
//! * Encode input: `NativeSurface::IoSurface` (zero-copy via
//!   `CVPixelBufferCreateWithIOSurface`) or CPU NV12 / BGRA / P010 planes
//!   (copied into one pooled CVPixelBuffer).
//! * Encode output: Annex-B with parameter sets repeated in front of every
//!   keyframe, written into pooled buffers (no per-frame allocation in steady
//!   state). No B-frames, very long GOP, keyframes on demand.
//! * Decode input: Annex-B (parameter sets are picked up from keyframes; a
//!   change rebuilds the format description and session).
//! * Decode output: IOSurface-backed, Metal-compatible `CVPixelBuffer` wrapped in
//!   [`sr_core::NativeSurface`] for zero-copy present.
//! * Live changes: `set_bitrate` / `set_fps` without a session rebuild.
//! * Reference-frame invalidation (Long-Term Reference frames): enable with
//!   `low_latency`; expose `last_ltr_token`, `acknowledge_ltr`,
//!   `request_ltr_refresh` so the transport can recover from loss with a
//!   refresh frame instead of a full IDR.
//! * No FFmpeg, no async runtime, no polling: the VideoToolbox output callback
//!   signals a condition variable.
//!
//! Pure-Rust Annex-B helpers live in [`annexb`] and are compiled on every OS.
//!
//! ## Example
//!
//! ```no_run
//! use sr_codec_apple::{default_encoder, default_decoder};
//! let enc = default_encoder();
//! let dec = default_decoder();
//! ```

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod annexb;

#[cfg(target_os = "macos")]
mod cf;
#[cfg(target_os = "macos")]
mod decoder;
#[cfg(target_os = "macos")]
mod encoder;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
pub use decoder::{decoder_caps, VtDecoder, MAX_INPUT_BYTES};
#[cfg(target_os = "macos")]
pub use encoder::{encoder_caps, VtEncoder};
#[cfg(not(target_os = "macos"))]
pub use stub::{decoder_caps, encoder_caps, VtDecoder, VtEncoder};

use sr_core::{DecoderCaps, EncoderCaps, VideoDecoder, VideoEncoder};

/// Create the default (VideoToolbox) encoder. Unconfigured until
/// `configure` is called.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::default_encoder;
/// use sr_core::VideoEncoder;
/// let enc = default_encoder();
/// let _ = enc.caps();
/// ```
pub fn default_encoder() -> Box<dyn VideoEncoder> {
    Box::new(VtEncoder::new())
}

/// Create the default (VideoToolbox) decoder. Unconfigured until
/// `configure` is called.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::default_decoder;
/// use sr_core::VideoDecoder;
/// let dec = default_decoder();
/// let _ = dec.caps();
/// ```
pub fn default_decoder() -> Box<dyn VideoDecoder> {
    Box::new(VtDecoder::new())
}

/// Capabilities of the default encoder.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::default_encoder_caps;
/// let c = default_encoder_caps();
/// assert!(c.max_width > 0 || !c.hardware);
/// ```
pub fn default_encoder_caps() -> EncoderCaps {
    encoder_caps()
}

/// Capabilities of the default decoder.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::default_decoder_caps;
/// let c = default_decoder_caps();
/// let _ = c.backend;
/// ```
pub fn default_decoder_caps() -> DecoderCaps {
    decoder_caps()
}

/// True when hardware VideoToolbox codecs are available in this build.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::is_supported;
/// // Compiles on every platform.
/// let _ = is_supported();
/// ```
pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

#[cfg(all(test, target_os = "macos"))]
mod idle_tests {
    use super::*;
    use sr_core::{DecoderConfig, EncoderConfig};

    /// Hardware-only: configure + drop sessions and confirm teardown is clean.
    /// Run with: cargo test -p sr-codec-apple -- --ignored idle_teardown
    #[test]
    #[ignore]
    fn idle_teardown() {
        if !is_supported() {
            return;
        }
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let mut ec = EncoderConfig::new(sr_core::Codec::H264, 640, 360, 60, 4000);
        ec.pixel_format = sr_core::PixelFormat::Nv12;
        enc.configure(&ec).unwrap();
        let mut dc = DecoderConfig::new(sr_core::Codec::H264, 640, 360, 60);
        dc.pixel_format = sr_core::PixelFormat::Nv12;
        dec.configure(&dc).unwrap();
        // Drop triggers session invalidate + release.
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: exercise the zero-copy IOSurface encode/decode path.
    /// Run with: cargo test -p sr-codec-apple -- --ignored iosurface_roundtrip
    #[test]
    #[ignore]
    fn iosurface_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{CapturedFrame, DecoderConfig, EncoderConfig, PixelFormat, Resolution};
        // Build an IOSurface-backed CVPixelBuffer via VideoToolbox helper.
        use crate::cf;
        // Create a CPU-free NV12 CVPixelBuffer that carries its own IOSurface.
        let width = 320u32;
        let height = 180u32;
        let mut attrs = cf::Dict::new();
        attrs.set_i32(
            unsafe { cf::kCVPixelBufferPixelFormatTypeKey },
            crate::encoder::cv_pixel_format(PixelFormat::Nv12) as i32,
        );
        attrs.set_i32(unsafe { cf::kCVPixelBufferWidthKey }, width as i32);
        attrs.set_i32(unsafe { cf::kCVPixelBufferHeightKey }, height as i32);
        attrs.set_bool(unsafe { cf::kCVPixelBufferMetalCompatibilityKey }, true);
        let io = cf::Dict::new();
        attrs.set_raw(
            unsafe { cf::kCVPixelBufferIOSurfacePropertiesKey },
            io.as_ref() as cf::CFTypeRef,
        );
        let mut pb: cf::CVPixelBufferRef = std::ptr::null_mut();
        let status = unsafe {
            cf::CVPixelBufferCreate(
                std::ptr::null(),
                width as usize,
                height as usize,
                crate::encoder::cv_pixel_format(PixelFormat::Nv12),
                attrs.as_ref() as cf::CFDictionaryRef,
                &mut pb,
            )
        };
        assert_eq!(status, 0, "CVPixelBufferCreate status {status}");
        assert!(!pb.is_null());
        // Fill NV12 planes.
        unsafe {
            assert_eq!(cf::CVPixelBufferLockBaseAddress(pb, 0), 0);
            let y = cf::CVPixelBufferGetBaseAddressOfPlane(pb, 0) as *mut u8;
            let ystride = cf::CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
            for row in 0..height as usize {
                std::ptr::write_bytes(y.add(row * ystride), 64, width as usize);
            }
            let uv = cf::CVPixelBufferGetBaseAddressOfPlane(pb, 1) as *mut u8;
            let uvstride = cf::CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
            for row in 0..(height as usize / 2) {
                std::ptr::write_bytes(uv.add(row * uvstride), 128, width as usize);
            }
            cf::CVPixelBufferUnlockBaseAddress(pb, 0);
        }
        // Extract IOSurface.
        let ios = unsafe { cf::CVPixelBufferGetIOSurface(pb) };
        assert!(!ios.is_null());
        let surface = unsafe {
            sr_core::NativeSurface::from_iosurface(ios, width, height, PixelFormat::Nv12).unwrap()
        };
        // Keep pb alive until surface retains iosurface.
        unsafe { cf::CFRelease(pb as cf::CFTypeRef) };

        // Encode.
        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, width, height, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(width, height),
            PixelFormat::Nv12,
            surface,
        );
        let encoded = enc.encode(&frame, true).unwrap().unwrap();
        assert!(encoded.keyframe);

        // Decode.
        let mut dec = default_decoder();
        let mut dcfg = DecoderConfig::new(sr_core::Codec::H264, width, height, 60);
        dcfg.pixel_format = PixelFormat::Nv12;
        dec.configure(&dcfg).unwrap();
        let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap().unwrap();
        assert_eq!(decoded.size, Resolution::new(width, height));
        assert!(
            !decoded.surface.is_cpu(),
            "decoded surface should be IOSurface-backed"
        );
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: resolution change round-trips on one decoder.
    #[test]
    #[ignore]
    fn resolution_change_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{
            CapturedFrame, DecoderConfig, EncoderConfig, NativeSurface, PixelFormat, Resolution,
        };
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        for (w, h) in [(320u32, 180u32), (160u32, 90u32)] {
            let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, w, h, 60, 4000);
            ecfg.pixel_format = PixelFormat::Nv12;
            enc.configure(&ecfg).unwrap();
            let mut dcfg = DecoderConfig::new(sr_core::Codec::H264, w, h, 60);
            dcfg.pixel_format = PixelFormat::Nv12;
            // Keep decoder configured at first size; param sets drive rebuild.
            if w == 320 {
                dec.configure(&dcfg).unwrap();
            }
            // Build CPU NV12 frame.
            let cpu = sr_core::CpuFrame::zeroed(PixelFormat::Nv12, w, h);
            let frame = CapturedFrame::new(
                0,
                Resolution::new(w, h),
                PixelFormat::Nv12,
                NativeSurface::Cpu(cpu),
            );
            let encoded = enc.encode(&frame, true).unwrap().unwrap();
            let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap();
            // First resolution decodes; second relies on param-set rebuild.
            if let Some(d) = decoded {
                assert_eq!(d.size, Resolution::new(w, h));
            }
        }
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: LTR (reference-frame invalidation) smoke test.
    #[test]
    #[ignore]
    fn ltr_smoke() {
        if !is_supported() {
            return;
        }
        use crate::encoder::VtEncoder;
        use sr_core::{CapturedFrame, EncoderConfig, NativeSurface, PixelFormat, Resolution};
        let mut enc = VtEncoder::new();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        ecfg.low_latency = true;
        enc.configure(&ecfg).unwrap();
        assert!(enc.ltr_enabled());
        enc.request_ltr_refresh();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        let encoded = enc.encode(&frame, false).unwrap();
        assert!(encoded.is_some(), "LTR refresh should produce a frame");
        // Token may or may not be present depending on encoder; not asserted.
        let _ = enc.last_ltr_token();
        drop(enc);
    }

    /// Hardware-only: 1080p round-trip smoke test.
    #[test]
    #[ignore]
    fn roundtrip_1080p() {
        if !is_supported() {
            return;
        }
        use sr_core::{
            CapturedFrame, DecoderConfig, EncoderConfig, NativeSurface, PixelFormat, Resolution,
        };
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 1920, 1080, 60, 8000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        let mut dcfg = DecoderConfig::new(sr_core::Codec::H264, 1920, 1080, 60);
        dcfg.pixel_format = PixelFormat::Nv12;
        dec.configure(&dcfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(1920, 1080),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 1920, 1080)),
        );
        let encoded = enc.encode(&frame, true).unwrap().unwrap();
        let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap().unwrap();
        assert_eq!(decoded.size, Resolution::new(1920, 1080));
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: a picture that is still held is not decoded into.
    #[test]
    #[ignore]
    fn held_pictures_keep_their_surface() {
        if !is_supported() {
            return;
        }
        use sr_core::{
            CapturedFrame, DecoderConfig, EncoderConfig, NativeSurface, PixelFormat, Resolution,
        };
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 1280, 720, 60, 8000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        dec.configure(&DecoderConfig::new(sr_core::Codec::H264, 1280, 720, 60))
            .unwrap();
        let mut held = std::collections::VecDeque::new();
        for i in 0..60u64 {
            let cpu = sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 1280, 720);
            let frame = CapturedFrame::new(
                i * 16_667,
                Resolution::new(1280, 720),
                PixelFormat::Nv12,
                NativeSurface::Cpu(cpu),
            );
            let Some(encoded) = enc.encode(&frame, i == 0).unwrap() else {
                continue;
            };
            let Some(decoded) = dec.decode(&encoded.data, encoded.pts_us).unwrap() else {
                continue;
            };
            let NativeSurface::IoSurface(surface) = &decoded.surface else {
                panic!("not an IOSurface");
            };
            let at = surface.as_ptr();
            assert!(!held.iter().any(|(old, _)| *old == at), "reused at {i}");
            held.push_back((at, decoded));
            if held.len() > 6 {
                held.pop_front();
            }
        }
        assert!(held.len() > 5);
    }

    /// Hardware-only: IOSurface round-trip with BGRA (macOS capture format).
    #[test]
    #[ignore]
    fn iosurface_roundtrip_bgra() {
        if !is_supported() {
            return;
        }
        use crate::cf;
        use sr_core::{CapturedFrame, DecoderConfig, EncoderConfig, PixelFormat, Resolution};
        let width = 320u32;
        let height = 180u32;
        let mut attrs = cf::Dict::new();
        attrs.set_i32(
            unsafe { cf::kCVPixelBufferPixelFormatTypeKey },
            crate::encoder::cv_pixel_format(PixelFormat::Bgra8) as i32,
        );
        attrs.set_i32(unsafe { cf::kCVPixelBufferWidthKey }, width as i32);
        attrs.set_i32(unsafe { cf::kCVPixelBufferHeightKey }, height as i32);
        attrs.set_bool(unsafe { cf::kCVPixelBufferMetalCompatibilityKey }, true);
        let io = cf::Dict::new();
        attrs.set_raw(
            unsafe { cf::kCVPixelBufferIOSurfacePropertiesKey },
            io.as_ref() as cf::CFTypeRef,
        );
        let mut pb: cf::CVPixelBufferRef = std::ptr::null_mut();
        let status = unsafe {
            cf::CVPixelBufferCreate(
                std::ptr::null(),
                width as usize,
                height as usize,
                crate::encoder::cv_pixel_format(PixelFormat::Bgra8),
                attrs.as_ref() as cf::CFDictionaryRef,
                &mut pb,
            )
        };
        assert_eq!(status, 0, "CVPixelBufferCreate status {status}");
        assert!(!pb.is_null());
        unsafe {
            assert_eq!(cf::CVPixelBufferLockBaseAddress(pb, 0), 0);
            let base = cf::CVPixelBufferGetBaseAddress(pb) as *mut u8;
            let stride = cf::CVPixelBufferGetBytesPerRow(pb);
            for row in 0..height as usize {
                for x in 0..width as usize {
                    let p = base.add(row * stride + x * 4);
                    *p = (x & 0xFF) as u8;
                    *p.add(1) = (row & 0xFF) as u8;
                    *p.add(2) = 128;
                    *p.add(3) = 255;
                }
            }
            cf::CVPixelBufferUnlockBaseAddress(pb, 0);
        }
        let ios = unsafe { cf::CVPixelBufferGetIOSurface(pb) };
        assert!(!ios.is_null());
        let surface = unsafe {
            sr_core::NativeSurface::from_iosurface(ios, width, height, PixelFormat::Bgra8).unwrap()
        };
        unsafe { cf::CFRelease(pb as cf::CFTypeRef) };

        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, width, height, 60, 4000);
        ecfg.pixel_format = PixelFormat::Bgra8;
        enc.configure(&ecfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(width, height),
            PixelFormat::Bgra8,
            surface,
        );
        let encoded = enc.encode(&frame, true).unwrap().unwrap();
        assert!(encoded.keyframe);

        let mut dec = default_decoder();
        let mut dcfg = DecoderConfig::new(sr_core::Codec::H264, width, height, 60);
        dcfg.pixel_format = PixelFormat::Bgra8;
        // Decoder may fall back to NV12 if BGRA output is unsupported; either way
        // it must produce a frame of the right size.
        dec.configure(&dcfg).unwrap();
        let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap().unwrap();
        assert_eq!(decoded.size, Resolution::new(width, height));
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: forced keyframe on demand.
    #[test]
    #[ignore]
    fn keyframe_on_demand() {
        if !is_supported() {
            return;
        }
        use sr_core::{CapturedFrame, EncoderConfig, NativeSurface, PixelFormat, Resolution};
        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        let e0 = enc.encode(&frame, false).unwrap().unwrap();
        assert!(e0.keyframe, "first frame must be keyframe");
        let e1 = enc.encode(&frame, false).unwrap().unwrap();
        assert!(!e1.keyframe, "second frame should be P-frame");
        let e2 = enc.encode(&frame, true).unwrap().unwrap();
        assert!(e2.keyframe, "forced keyframe must be keyframe");
        drop(enc);
    }

    /// Hardware-only: bitrate change at runtime.
    #[test]
    #[ignore]
    fn bitrate_change() {
        if !is_supported() {
            return;
        }
        use sr_core::{CapturedFrame, EncoderConfig, NativeSurface, PixelFormat, Resolution};
        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        assert!(enc.set_bitrate(2000).is_ok());
        assert!(enc.set_bitrate(0).is_err());
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        let encoded = enc.encode(&frame, true).unwrap();
        assert!(encoded.is_some());
        drop(enc);
    }

    /// Hardware-only: HEVC round-trip.
    #[test]
    #[ignore]
    fn hevc_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{
            CapturedFrame, DecoderConfig, EncoderConfig, NativeSurface, PixelFormat, Resolution,
        };
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::Hevc, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        let mut dcfg = DecoderConfig::new(sr_core::Codec::Hevc, 320, 180, 60);
        dcfg.pixel_format = PixelFormat::Nv12;
        dec.configure(&dcfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        let encoded = enc.encode(&frame, true).unwrap().unwrap();
        assert!(encoded.keyframe);
        let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap().unwrap();
        assert_eq!(decoded.size, Resolution::new(320, 180));
        drop(enc);
        drop(dec);
    }

    /// Hardware-only (M3 and later): there is no encoder for AV1 here, so this
    /// decodes two frames that SVT-AV1 made.
    #[test]
    #[ignore]
    fn av1_is_decoded() {
        use sr_core::{Codec, DecoderConfig, PixelFormat, Resolution};
        if !default_decoder_caps().supports_codec(Codec::Av1) {
            return;
        }
        let streams = [
            (
                &include_bytes!("../tests/data/two-frames-128x64.obu")[..],
                PixelFormat::Nv12,
            ),
            // Ten bits come out as such, whatever was asked for.
            (
                &include_bytes!("../tests/data/two-frames-10-bit.obu")[..],
                PixelFormat::P010,
            ),
        ];
        for (stream, format) in streams {
            // Every frame begins with a temporal delimiter, which hosts leave out.
            let second = (2..stream.len()).find(|&i| stream[i..].starts_with(&[0x12, 0, 0x32]));
            let (first, second) = stream.split_at(second.expect("two frames"));
            assert_eq!(Codec::of_keyframe(first), Some(Codec::Av1));
            assert_eq!(Codec::of_keyframe(&first[2..]), Some(Codec::Av1));

            let mut dec = default_decoder();
            let mut config = DecoderConfig::new(Codec::Av1, 1920, 1080, 60);
            config.pixel_format = PixelFormat::Nv12;
            dec.configure(&config).unwrap();
            // Nothing can be shown without a keyframe.
            assert!(dec.decode(&second[2..], 0).unwrap().is_none());
            for (pts, frame) in [first, second].into_iter().enumerate() {
                let picture = dec.decode(&frame[2..], pts as u64).unwrap().unwrap();
                assert_eq!(picture.size, Resolution::new(128, 64));
                assert_eq!((picture.pts_us, picture.format), (pts as u64, format));
            }
        }
    }

    /// Hardware-only: BGRA and P010 round-trip.
    #[test]
    #[ignore]
    fn pixel_format_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{
            CapturedFrame, DecoderConfig, EncoderConfig, NativeSurface, PixelFormat, Resolution,
        };
        for pf in [PixelFormat::Bgra8, PixelFormat::P010] {
            let mut enc = default_encoder();
            let mut dec = default_decoder();
            let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 160, 90, 60, 4000);
            ecfg.pixel_format = pf;
            enc.configure(&ecfg).unwrap();
            let mut dcfg = DecoderConfig::new(sr_core::Codec::H264, 160, 90, 60);
            dcfg.pixel_format = pf;
            dec.configure(&dcfg).unwrap();
            let frame = CapturedFrame::new(
                0,
                Resolution::new(160, 90),
                pf,
                NativeSurface::Cpu(sr_core::CpuFrame::zeroed(pf, 160, 90)),
            );
            let encoded = enc.encode(&frame, true).unwrap().unwrap();
            let decoded = dec.decode(&encoded.data, encoded.pts_us).unwrap().unwrap();
            assert_eq!(decoded.size, Resolution::new(160, 90));
            drop(enc);
            drop(dec);
        }
    }

    /// Hardware-only: fps change at runtime.
    #[test]
    #[ignore]
    fn fps_change() {
        if !is_supported() {
            return;
        }
        use sr_core::{CapturedFrame, EncoderConfig, NativeSurface, PixelFormat, Resolution};
        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        assert!(enc.set_fps(30).is_ok());
        assert!(enc.set_fps(0).is_err());
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        assert!(enc.encode(&frame, true).unwrap().is_some());
        drop(enc);
    }

    /// Hardware-only: idle CPU after teardown is ~0%.
    #[test]
    #[ignore]
    fn idle_cpu_measurement() {
        if !is_supported() {
            return;
        }
        use sr_core::{DecoderConfig, EncoderConfig};
        // Configure + drop sessions.
        {
            let mut enc = default_encoder();
            let mut dec = default_decoder();
            let mut ec = EncoderConfig::new(sr_core::Codec::H264, 640, 360, 60, 4000);
            ec.pixel_format = sr_core::PixelFormat::Nv12;
            enc.configure(&ec).unwrap();
            let mut dc = DecoderConfig::new(sr_core::Codec::H264, 640, 360, 60);
            dc.pixel_format = sr_core::PixelFormat::Nv12;
            dec.configure(&dc).unwrap();
            drop(enc);
            drop(dec);
        }
        // Measure CPU time over 1 s of idle.
        #[cfg(unix)]
        extern "C" {
            fn clock() -> i64;
        }
        #[cfg(unix)]
        let cpu_start = unsafe { clock() as f64 / 1_000_000.0 };
        #[cfg(not(unix))]
        let cpu_start = 0.0;
        std::thread::sleep(std::time::Duration::from_secs(1));
        #[cfg(unix)]
        let cpu_idle = unsafe { clock() as f64 / 1_000_000.0 } - cpu_start;
        #[cfg(not(unix))]
        let cpu_idle = 0.0;
        // Allow a generous bound: 5% of one core.
        assert!(
            cpu_idle < 0.05,
            "idle CPU too high: {cpu_idle:.4} s over 1 s"
        );
    }

    /// Hardware-only: HEVC Main10 (P010) round-trip preserves 10-bit format.
    #[test]
    #[ignore]
    fn hevc_main10_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{DecoderConfig, EncoderConfig};
        let mut enc = default_encoder();
        let mut dec = default_decoder();
        let mut ec = EncoderConfig::new(sr_core::Codec::Hevc, 320, 240, 30, 2000);
        ec.pixel_format = sr_core::PixelFormat::P010;
        enc.configure(&ec).unwrap();
        let mut dc = DecoderConfig::new(sr_core::Codec::Hevc, 320, 240, 30);
        dc.pixel_format = sr_core::PixelFormat::P010;
        dec.configure(&dc).unwrap();
        // Build a minimal P010 CPU frame (Y + UV planes, 10-bit in 16-bit).
        let frame_cpu = sr_core::CpuFrame::zeroed(sr_core::PixelFormat::P010, 320, 240);
        let surface = sr_core::NativeSurface::Cpu(frame_cpu);
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(320, 240),
            sr_core::PixelFormat::P010,
            surface,
        );
        let ef = enc.encode(&frame, true).unwrap().expect("encoded");
        let df = dec.decode(&ef.data, ef.pts_us).unwrap().expect("decoded");
        assert_eq!(df.format, sr_core::PixelFormat::P010);
    }

    /// Hardware-only: HDR10 (P010 + PQ color) round-trip.
    #[test]
    #[ignore]
    fn hdr10_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{DecoderConfig, EncoderConfig};
        let mut enc = crate::VtEncoder::new();
        let mut dec = crate::VtDecoder::new();
        let mut ec = EncoderConfig::new(sr_core::Codec::Hevc, 320, 240, 30, 2000);
        ec.pixel_format = sr_core::PixelFormat::P010;
        enc.configure(&ec).unwrap();
        let _ = enc.set_color(sr_core::ColorInfo::HDR10);
        assert_eq!(enc.color(), sr_core::ColorInfo::HDR10);
        let mut dc = DecoderConfig::new(sr_core::Codec::Hevc, 320, 240, 30);
        dc.pixel_format = sr_core::PixelFormat::P010;
        dec.configure(&dc).unwrap();
        dec.set_color(sr_core::ColorInfo::HDR10);
        let frame_cpu = sr_core::CpuFrame::zeroed(sr_core::PixelFormat::P010, 320, 240);
        let surface = sr_core::NativeSurface::Cpu(frame_cpu);
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(320, 240),
            sr_core::PixelFormat::P010,
            surface,
        );
        let ef = enc.encode(&frame, true).unwrap().expect("encoded");
        let df = dec.decode(&ef.data, ef.pts_us).unwrap().expect("decoded");
        assert_eq!(df.format, sr_core::PixelFormat::P010);
        drop(enc);
        drop(dec);
    }

    /// Hardware-only: flush completes without error.
    #[test]
    #[ignore]
    fn flush_roundtrip() {
        if !is_supported() {
            return;
        }
        use sr_core::{CapturedFrame, EncoderConfig, NativeSurface, PixelFormat, Resolution};
        let mut enc = default_encoder();
        let mut ecfg = EncoderConfig::new(sr_core::Codec::H264, 320, 180, 60, 4000);
        ecfg.pixel_format = PixelFormat::Nv12;
        enc.configure(&ecfg).unwrap();
        let frame = CapturedFrame::new(
            0,
            Resolution::new(320, 180),
            PixelFormat::Nv12,
            NativeSurface::Cpu(sr_core::CpuFrame::zeroed(PixelFormat::Nv12, 320, 180)),
        );
        let _ = enc.encode(&frame, true);
        assert!(enc.flush().is_ok());
        drop(enc);
    }
}
