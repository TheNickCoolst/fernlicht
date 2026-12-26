//! Hot-path benchmark for `sr-codec-windows`.

use std::hint::black_box;
use std::time::Instant;

use sr_codec_windows::convert::{align_up, nv12_stride, p010_frame_bytes};
use sr_codec_windows::intra::{clamp_invalidation_range, intra_refresh_slice_count};
use sr_codec_windows::latency::nv12_frame_bytes;
use sr_codec_windows::latency::{
    frame_interval_100ns, kbps_to_bps, mf_time_to_us, nv12_chroma_height, ring_next, us_to_mf_time,
};
use sr_codec_windows::ring::RingCursor;
use sr_codec_windows::robust::{classify_device_error, timeout_to_ms};
use sr_core::Rect;

fn time_iters(iters: u64, f: impl Fn()) -> f64 {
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
    let iters: u64 = 1_000_000;

    let mops = time_iters(iters, || {
        black_box(us_to_mf_time(12345));
    });
    println!("us_to_mf_time          {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(mf_time_to_us(123450));
    });
    println!("mf_time_to_us          {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(frame_interval_100ns(60));
    });
    println!("frame_interval_100ns   {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(kbps_to_bps(8000));
    });
    println!("kbps_to_bps            {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(ring_next(5, 3));
    });
    println!("ring_next              {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(nv12_chroma_height(1080));
    });
    println!("nv12_chroma_height     {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(nv12_frame_bytes(1920, 1080, 1920));
    });
    println!("nv12_frame_bytes       {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(align_up(1921, 16));
    });
    println!("align_up               {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(nv12_stride(1921, 16));
    });
    println!("nv12_stride            {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(p010_frame_bytes(1920, 1080, 16));
    });
    println!("p010_frame_bytes       {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(intra_refresh_slice_count(1080, 32));
    });
    println!("intra_refresh_slices   {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(clamp_invalidation_range(2, 7, 10));
    });
    println!("clamp_invalidation     {mops:8.2} Mops/s");

    // Ring cursor hot path.
    let iters2: u64 = 100_000;
    let t = Instant::now();
    for _ in 0..iters2 {
        let mut r = RingCursor::new(3);
        for _ in 0..3 {
            black_box(r.reserve_write());
        }
        for _ in 0..3 {
            black_box(r.consume_read());
        }
    }
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "ring_cursor_3x3        {:8.2} Mops/s",
        (iters2 * 6) as f64 / elapsed / 1e6
    );

    // is_full_frame_damage with a few rects.
    let rects = vec![Rect::new(0, 0, 1920, 1080)];
    let mops = time_iters(iters, || {
        black_box(sr_codec_windows::latency::is_full_frame_damage(
            &rects, 1920, 1080,
        ));
    });
    println!("is_full_frame_damage   {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(sr_codec_windows::convert::bgra_stride(1920));
    });
    println!("bgra_stride            {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(sr_codec_windows::nvenc::select_backend(true, 3));
    });
    println!("select_backend         {mops:8.2} Mops/s");

    // LTR acknowledge (small vec).
    let mut st = sr_codec_windows::ltr::LtrState::new(true);
    let t = Instant::now();
    for _ in 0..iters {
        st.acknowledge(&[1, 2, 3]);
        black_box(());
    }
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "ltr_acknowledge        {:8.2} Mops/s",
        iters as f64 / elapsed / 1e6
    );

    let mops = time_iters(iters, || {
        black_box(classify_device_error(0x887A0027));
    });
    println!("classify_device_error  {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(timeout_to_ms(std::time::Duration::from_millis(5)));
    });
    println!("timeout_to_ms          {mops:8.2} Mops/s");

    let mops = time_iters(iters, || {
        black_box(sr_codec_windows::color::mf_primaries(
            sr_core::ColorInfo::HDR10,
        ));
    });
    println!("color_mf_primaries     {mops:8.2} Mops/s");

    // TextureRing acquire/mark/release.
    let t = Instant::now();
    for _ in 0..iters2 {
        let mut r = sr_codec_windows::ring::TextureRing::new(4);
        if let Some(s) = r.acquire_decode() {
            black_box(r.mark_presented(s));
            black_box(r.release_presented(s));
        }
    }
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "texture_ring_cycle     {:8.2} Mops/s",
        iters2 as f64 / elapsed / 1e6
    );
}
