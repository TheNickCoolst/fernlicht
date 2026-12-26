use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Codec, DecoderConfig, InputEvent, NativeSurface, Resolution, Result, VideoDecoder};
use sr_viewer::{Knock, Media, Quality, Session};

#[link(name = "IOSurface", kind = "framework")]
extern "C" {
    fn IOSurfaceLock(s: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(s: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddressOfPlane(s: *mut std::ffi::c_void, plane: usize) -> *const u8;
    fn IOSurfaceGetBytesPerRowOfPlane(s: *mut std::ffi::c_void, plane: usize) -> usize;
}

/// The two places the pointer goes to, as parts of the picture.
const SPOTS: [(f64, f64); 2] = [(0.40, 0.55), (0.60, 0.55)];
const SIZE: usize = 24;

type Patches = [Vec<u8>; 2];

struct Watch {
    decoder: Box<dyn VideoDecoder>,
    seen: mpsc::Sender<(Instant, Patches)>,
    decode_us: Arc<Mutex<Vec<u64>>>,
}

fn patches(surface: &sr_core::IoSurface) -> Patches {
    let s = surface.as_ptr();
    let (w, h) = (surface.width() as usize, surface.height() as usize);
    // With ten bits a sample has two bytes, and the second one says more.
    let deep = surface.format() == sr_core::PixelFormat::P010;
    // SAFETY: the surface is alive and locked while its luma plane is read.
    unsafe {
        IOSurfaceLock(s, 1, std::ptr::null_mut());
        let (base, stride) = (
            IOSurfaceGetBaseAddressOfPlane(s, 0),
            IOSurfaceGetBytesPerRowOfPlane(s, 0),
        );
        let out = SPOTS.map(|(x, y)| {
            let (x, y) = ((x * w as f64) as usize, (y * h as f64) as usize);
            let at =
                |row: usize, x: usize| *base.add(row * stride + if deep { 2 * x + 1 } else { x });
            (y..y + SIZE)
                .flat_map(|row| (x..x + SIZE).map(move |x| at(row, x)))
                .collect()
        });
        IOSurfaceUnlock(s, 1, std::ptr::null_mut());
        out
    }
}

impl Media for Watch {
    fn start(&mut self, codec: Codec) -> Result<()> {
        // Like the app.
        let pixel_format = sr_core::PixelFormat::Nv12;
        self.decoder.configure(&DecoderConfig {
            codec,
            pixel_format,
            ..DecoderConfig::default()
        })
    }
    fn video(&mut self, data: &[u8], pts_us: u64, _: bool) -> Result<Option<Resolution>> {
        let start = Instant::now();
        let Some(frame) = self.decoder.decode(data, pts_us)? else {
            return Ok(None);
        };
        self.decode_us
            .lock()
            .unwrap()
            .push(start.elapsed().as_micros() as u64);
        if let NativeSurface::IoSurface(s) = &frame.surface {
            let _ = self.seen.send((Instant::now(), patches(s)));
        }
        Ok(Some(frame.size))
    }
}

fn difference(a: &[u8], b: &[u8]) -> u64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum::<u64>()
        / a.len() as u64
}

pub fn run() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize, or: u32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let host = args[1].parse().expect("ip:port");
    let key = std::env::var("SR_KEY").ok();
    let codec = match std::env::var("CODEC").as_deref() {
        Ok("h264") => Codec::H264,
        Ok("hevc") => Codec::Hevc,
        _ => Codec::Av1,
    };
    let session = Session::connect(host, codec, key.as_deref(), Knock::default()).expect("connect");
    let height = number(4, 0) as u16;
    session.remote().set_quality(Quality {
        width: if height > 0 { 7680 } else { 0 },
        height,
        fps: number(2, 0) as u8,
        bitrate_kbps: number(3, 0),
        ..Quality::default()
    });
    let (waker, remote) = (session.waker(), session.remote());
    let (tx, input) = mpsc::channel();
    let (seen_tx, seen) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let decode_us = Arc::new(Mutex::new(Vec::new()));
    let net = {
        let (stop, decode_us) = (Arc::clone(&stop), Arc::clone(&decode_us));
        std::thread::spawn(move || {
            let mut watch = Watch {
                decoder: sr_codec_apple::default_decoder(),
                seen: seen_tx,
                decode_us,
            };
            session.run(None, &stop, Some(&input), &mut watch)
        })
    };
    let go = |spot: usize| {
        let (x, y) = SPOTS[spot];
        let part = |v: f64| (v * 65535.0) as u16;
        let _ = tx.send(InputEvent::mouse_abs(part(x), part(y)));
        waker.wake();
        Instant::now()
    };
    go(0);
    std::thread::sleep(Duration::from_millis(2500));
    let end = Instant::now() + Duration::from_secs(u64::from(number(5, 20)));
    let (mut took, mut missed, mut spot) = (Vec::new(), 0, 0);
    while Instant::now() < end {
        let before = std::iter::from_fn(|| seen.try_recv().ok()).last();
        let Some((_, old)) = before.or_else(|| seen.recv_timeout(Duration::from_secs(1)).ok())
        else {
            continue;
        };
        spot = 1 - spot;
        let sent = go(spot);
        let hit = loop {
            let left = Duration::from_millis(400).saturating_sub(sent.elapsed());
            match seen.recv_timeout(left) {
                Ok((at, new)) if difference(&old[spot], &new[spot]) >= 5 => break Some(at),
                Ok(_) => {}
                Err(_) => break None,
            }
        };
        match hit {
            Some(at) => took.push((at - sent).as_micros() as u64),
            None => missed += 1,
        }
        // Not in step with the pictures.
        std::thread::sleep(Duration::from_millis(83 + took.len() as u64 * 7 % 40));
    }
    let health = remote.health();
    stop.store(true, Ordering::Release);
    let summary = net.join().unwrap();
    let line = |name: &str, v: &mut Vec<u64>| {
        v.sort_unstable();
        let at = |p: f64| {
            v.get(((v.len().max(1) - 1) as f64 * p) as usize)
                .map_or(0.0, |&n| n as f64 / 1000.0)
        };
        println!(
            "{name}: n={} median {:.1} 95% {:.1} max {:.1} ms",
            v.len(),
            at(0.5),
            at(0.95),
            at(1.0)
        );
    };
    line("input to picture", &mut took);
    line("decode", &mut decode_us.lock().unwrap());
    println!("missed={missed} {health:?}");
    if let Ok(s) = summary {
        println!(
            "frames={} lost={} keyframes={} {}x{} rtt_us={}",
            s.frames, s.lost, s.keyframes, s.width, s.height, s.rtt_us
        );
    }
}
