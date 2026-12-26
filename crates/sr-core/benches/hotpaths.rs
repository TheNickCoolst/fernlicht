//! Hot-path benchmark for `sr-core`.
//!
//! Run with: `cargo bench -p sr-core` or
//! `cargo run --release --bench hotpaths -p sr-core`.
//! Measures the small value-type helpers that run on every frame in the
//! capture -> encode -> present pipeline. No allocations on the timed path
//! except where noted.

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use sr_core::{AudioFrame, EncoderConfig, MouseButton};
use sr_core::{Codec, CpuFrame, CursorShape, NativeSurface, PixelFormat, Rect, Resolution};

fn time_iters(iters: u64, f: impl Fn()) -> f64 {
    // Warmup.
    for _ in 0..1000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed().as_secs_f64();
    iters as f64 / elapsed / 1e6
}

fn main() {
    let iters: u64 = 10_000_000;

    // --- Rect -------------------------------------------------------------
    let a = Rect::new(10, 20, 100, 80);
    let b = Rect::new(50, 60, 120, 90);
    let bounds = Rect::new(0, 0, 1920, 1080);

    let mops = time_iters(iters, || {
        black_box(a.intersect(&b));
    });
    println!("rect_intersect          {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(a.union(&b));
    });
    println!("rect_union              {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(a.intersects(&b));
    });
    println!("rect_intersects         {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(a.clamp_to(&bounds));
    });
    println!("rect_clamp_to           {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(a.area());
    });
    println!("rect_area               {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(Rect::from_points(9, 9, 4, 2));
    });
    println!("rect_from_points        {mops:8.2} Mops/s");

    // --- Resolution / PixelFormat ----------------------------------------
    let res = Resolution::new(1920, 1080);
    let mops = time_iters(iters, || {
        black_box(res.pixels());
    });
    println!("resolution_pixels       {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(PixelFormat::Nv12.bytes_per_pixel());
    });
    println!("pixel_format_bpp        {mops:8.2} Mops/s");

    // --- Codec -----------------------------------------------------------
    let mops = time_iters(iters, || {
        black_box(Codec::parse("hevc"));
    });
    println!("codec_parse              {mops:8.2} Mops/s");

    let c = Codec::Hevc;
    let mops = time_iters(iters, || {
        black_box(c.as_str());
    });
    println!("codec_as_str             {mops:8.2} Mops/s");

    // --- NativeSurface accessors -----------------------------------------
    let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 64, 64));
    let mops = time_iters(iters, || {
        black_box(surf.width());
        black_box(surf.height());
        black_box(surf.format());
        black_box(surf.is_cpu());
    });
    println!("native_surface_access    {mops:8.2} Mops/s (4 calls)");

    let mops = time_iters(iters, || {
        black_box(surf.clone());
    });
    println!("native_surface_clone_cpu  {mops:8.2} Mops/s");

    // --- CapturedFrame damaged area --------------------------------------
    let mut cf = sr_core::CapturedFrame::new(
        1000,
        Resolution::new(8, 8),
        PixelFormat::Bgra8,
        NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 8)),
    );
    cf.damage.push(Rect::new(0, 0, 4, 4));
    cf.damage.push(Rect::new(0, 0, 8, 2));
    cf.damage.push(Rect::new(2, 2, 3, 3));
    cf.damage.push(Rect::new(5, 5, 1, 1));
    let mops = time_iters(iters, || {
        black_box(cf.damaged_area());
    });
    println!("captured_damaged_area    {mops:8.2} Mops/s");

    // --- CursorShape::is_valid ------------------------------------------
    let shape = CursorShape {
        width: 32,
        height: 32,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba: Bytes::from(vec![0u8; 32 * 32 * 4]),
    };
    let mops = time_iters(iters, || {
        black_box(shape.is_valid());
    });
    println!("cursor_shape_is_valid    {mops:8.2} Mops/s");

    // --- AudioFrame ------------------------------------------------------
    let af = AudioFrame::new(0, 48_000, 2, Bytes::from(vec![0u8; 240 * 4]));
    let mops = time_iters(iters, || {
        black_box(af.frames());
        black_box(af.duration_us());
    });
    println!("audio_frame_counts       {mops:8.2} Mops/s (2 calls)");

    // --- MouseButton roundtrip ------------------------------------------
    let mops = time_iters(iters, || {
        let v = MouseButton::Left.to_u8();
        black_box(MouseButton::from_u8(v));
    });
    println!("mouse_button_roundtrip   {mops:8.2} Mops/s");

    // --- GamepadState ----------------------------------------------------
    let gs = sr_core::GamepadState::default();
    let mops = time_iters(iters, || {
        let s = gs.with_button(sr_core::GamepadButton::South, true);
        black_box(s.button(sr_core::GamepadButton::South));
    });
    println!("gamepad_button_ops       {mops:8.2} Mops/s");

    // --- Plane::rows -----------------------------------------------------
    let plane = sr_core::Plane::new(Bytes::from(vec![0u8; 64 * 8]), 64);
    let mops = time_iters(iters, || {
        black_box(plane.rows());
    });
    println!("plane_rows               {mops:8.2} Mops/s");

    // --- Config validation ----------------------------------------------
    let ec = EncoderConfig::default();
    let mops = time_iters(iters, || {
        black_box(ec.validate().ok());
    });
    println!("encoder_config_validate  {mops:8.2} Mops/s");

    let ac = sr_core::AudioConfig::default();
    let mops = time_iters(iters, || {
        black_box(ac.validate().ok());
        black_box(ac.frames_per_chunk());
        black_box(ac.bytes_per_chunk());
    });
    println!("audio_config_ops         {mops:8.2} Mops/s (3 calls)");

    // --- Caps contains ---------------------------------------------------
    let caps = sr_core::EncoderCaps {
        backend: "test",
        codecs: vec![sr_core::Codec::H264, sr_core::Codec::Hevc],
        formats: vec![PixelFormat::Nv12, PixelFormat::Bgra8],
        hardware: true,
        dynamic_bitrate: true,
        dynamic_fps: false,
        forced_keyframes: true,
        max_width: 4096,
        max_height: 4096,
        max_fps: 120,
    };
    let mops = time_iters(iters, || {
        black_box(caps.supports_codec(Codec::H264));
        black_box(caps.supports_format(PixelFormat::Nv12));
    });
    println!("caps_supports            {mops:8.2} Mops/s (2 calls)");

    // --- CaptureConfig::resolved_size ------------------------------------
    let cc = sr_core::CaptureConfig {
        width: 0,
        height: 0,
        ..Default::default()
    };
    let disp = Resolution::new(1920, 1080);
    let mops = time_iters(iters, || {
        black_box(cc.resolved_size(disp));
    });
    println!("capture_resolved_size    {mops:8.2} Mops/s");

    // --- Rumble::is_nonzero ---------------------------------------------
    let r = sr_core::Rumble::uniform(5);
    let mops = time_iters(iters, || {
        black_box(r.is_nonzero());
    });
    println!("rumble_is_nonzero        {mops:8.2} Mops/s");

    // --- AudioCaps::unknown ---------------------------------------------
    let mops = time_iters(iters, || {
        black_box(sr_core::AudioCaps::unknown());
    });
    println!("audio_caps_unknown       {mops:8.2} Mops/s");

    // --- Allocation-heavy (reported separately, fewer iters) -------------
    let alloc_iters: u64 = 100_000;
    let t = Instant::now();
    for _ in 0..alloc_iters {
        black_box(CpuFrame::zeroed(PixelFormat::Bgra8, 1920, 1080));
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "cpu_frame_zeroed_1080p_bgra  {:.2} us/frame  ({:.1} frames/s)",
        secs / alloc_iters as f64 * 1e6,
        alloc_iters as f64 / secs
    );

    let t = Instant::now();
    for _ in 0..alloc_iters {
        black_box(CpuFrame::zeroed(PixelFormat::Nv12, 1920, 1080));
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "cpu_frame_zeroed_1080p_nv12  {:.2} us/frame  ({:.1} frames/s)",
        secs / alloc_iters as f64 * 1e6,
        alloc_iters as f64 / secs
    );
}
