//! Hot-path benchmarks for `sr-capture-linux`.

use std::hint::black_box;
use std::time::Instant;

#[cfg(target_os = "linux")]
use smallvec::smallvec;
use sr_capture_linux::cursor::normalize;
use sr_capture_linux::damage::{
    coalesce, coalesce_inplace, is_full_frame, sanitize, sanitize_into, to_local,
};
#[cfg(target_os = "linux")]
use sr_capture_linux::pipewire::PipeWireFrameDescriptor;
#[cfg(target_os = "linux")]
use sr_capture_linux::wayland::select_node;
#[cfg(target_os = "linux")]
use sr_capture_linux::{preferred_fps, select_display};
use sr_core::{Rect, Resolution};

fn time_iters(iters: u64, mut f: impl FnMut()) -> f64 {
    for _ in 0..1_000 {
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
    let bounds = Rect::new(0, 0, 1920, 1080);
    let rects: Vec<Rect> = (0..1000)
        .map(|i| Rect::new((i * 7) as u32 % 1900, (i * 11) as u32 % 1060, 16, 16))
        .collect();

    let mops = time_iters(200_000, || {
        black_box(sanitize(black_box(&rects), &bounds));
    });
    println!("damage_sanitize_1000    {mops:8.2} Mops/s");

    let clustered: Vec<Rect> = (0..256)
        .map(|i| Rect::new((i % 16) * 8, (i / 16) * 8, 12, 12))
        .collect();
    let mops = time_iters(200_000, || {
        black_box(coalesce(black_box(&clustered)));
    });
    println!("damage_coalesce_256     {mops:8.2} Mops/s");

    let r = Rect::new(100, 200, 50, 60);
    let mops = time_iters(2_000_000, || {
        black_box(to_local(black_box(&r), &bounds));
    });
    println!("damage_to_local          {mops:8.2} Mops/s");

    let mops = time_iters(2_000_000, || {
        black_box(normalize(
            black_box(960),
            black_box(540),
            black_box(1920),
            black_box(1080),
        ));
    });
    println!("cursor_normalize         {mops:8.2} Mops/s");

    let mut reusable = Vec::with_capacity(rects.len());
    let mops = time_iters(200_000, || {
        sanitize_into(black_box(&rects), black_box(&bounds), &mut reusable);
        black_box(reusable.len());
    });
    println!("damage_sanitize_into_1000 {mops:8.2} Mops/s");

    let mut coalesce_buf = clustered.clone();
    let mops = time_iters(200_000, || {
        coalesce_buf.clear();
        coalesce_buf.extend_from_slice(black_box(&clustered));
        coalesce_inplace(&mut coalesce_buf);
        black_box(coalesce_buf.len());
    });
    println!("damage_coalesce_inplace_256 {mops:8.2} Mops/s");

    let size = Resolution::new(1920, 1080);
    let full_rects = [Rect::new(0, 0, 1920, 1080)];
    let mops = time_iters(2_000_000, || {
        black_box(is_full_frame(black_box(&full_rects), size));
    });
    println!("damage_is_full_frame     {mops:8.2} Mops/s");

    #[cfg(target_os = "linux")]
    {
        let displays = (0..8)
            .map(|i| sr_capture_linux::DisplayInfo {
                id: i + 1,
                name: "d".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                refresh_hz: if i == 0 { 144 } else { 60 },
                primary: i == 0,
            })
            .collect::<Vec<_>>();
        let mops = time_iters(2_000_000, || {
            black_box(select_display(black_box(&displays), 3));
        });
        println!("select_display_8         {mops:8.2} Mops/s");
        let mops = time_iters(2_000_000, || {
            black_box(preferred_fps(black_box(&displays)));
        });
        println!("preferred_fps_8          {mops:8.2} Mops/s");
    }

    #[cfg(target_os = "linux")]
    {
        let node_ids = vec![1, 2, 3, 4, 5];
        let mops = time_iters(2_000_000, || {
            black_box(select_node(black_box(&node_ids), 3));
        });
        println!("wayland_select_node_5    {mops:8.2} Mops/s");

        let desc = PipeWireFrameDescriptor {
            fds: smallvec![7],
            offsets: smallvec![0],
            strides: smallvec![8],
            modifier: 0,
            width: 1920,
            height: 1080,
        };
        let mops = time_iters(2_000_000, || {
            black_box(desc.validate());
        });
        println!("pipewire_descriptor_validate {mops:8.2} Mops/s");
    }
}
