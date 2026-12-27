//! Session traffic in both directions. The VPN test includes pictures and tunnel overhead.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Codec, InputEvent, InputInjector, Level, Resolution, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_transport::wire::{Header, Kind};
use sr_viewer::{Knock, Media, Quality, Session};

const KEY: &str = "traffic-test-key";

struct Nobody;

impl InputInjector for Nobody {
    fn inject(&mut self, _: &InputEvent) -> Result<()> {
        Ok(())
    }
}

struct Blind;

impl Media for Blind {
    fn start(&mut self, _: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _: &[u8], _: u64, _: bool) -> Result<Option<Resolution>> {
        Ok(Some(Resolution::new(160, 120)))
    }
}

/// Bytes on the wire. The tunnel test includes pictures and VPN headers.
#[derive(Clone, Default)]
struct Meter {
    bytes: Arc<AtomicUsize>,
    sound: Arc<AtomicUsize>,
}

impl Meter {
    fn count(&self, packet: &[u8], vpn: bool) {
        let kind = Header::decode(packet).map(|h| h.kind);
        if vpn || !matches!(kind, Some(Kind::Video | Kind::VideoParity)) {
            let bytes = packet.len() + if vpn { 88 } else { 28 };
            self.bytes.fetch_add(bytes, Ordering::SeqCst);
            if kind == Some(Kind::Audio) {
                self.sound.fetch_add(bytes, Ordering::SeqCst);
            }
        }
    }

    /// The kbit/s that `during` takes.
    fn kbps(&self, during: impl FnOnce()) -> f64 {
        let (start, before) = (Instant::now(), self.bytes.load(Ordering::SeqCst));
        during();
        let bytes = self.bytes.load(Ordering::SeqCst) - before;
        bytes as f64 / 125.0 / start.elapsed().as_secs_f64()
    }
}

/// A way that takes `ms` in each direction, and counts.
fn way(
    host: SocketAddr,
    ms: u64,
    vpn: bool,
    stop: &Arc<AtomicBool>,
) -> (SocketAddr, Meter, Meter, Arc<AtomicBool>) {
    let outside = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let inside = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    inside.connect(host).unwrap();
    let at = outside.local_addr().unwrap();
    let client = Arc::new(Mutex::new(None));
    let blocked = Arc::new(AtomicBool::new(false));
    let (up, down) = (Meter::default(), Meter::default());
    for (from, to, meter, upward) in [
        (&outside, &inside, &up, true),
        (&inside, &outside, &down, false),
    ] {
        let (from, to) = (Arc::clone(from), Arc::clone(to));
        let (client, meter, stop) = (Arc::clone(&client), meter.clone(), Arc::clone(stop));
        let blocked = Arc::clone(&blocked);
        if vpn {
            from.set_nonblocking(true).unwrap();
        } else {
            from.set_read_timeout(Some(Duration::from_millis(1)))
                .unwrap();
        }
        std::thread::spawn(move || {
            let mut queue = std::collections::VecDeque::new();
            let mut free = Instant::now();
            let mut buf = [0; 2048];
            while !stop.load(Ordering::SeqCst) {
                if let Ok((n, peer)) = from.recv_from(&mut buf) {
                    if upward {
                        *client.lock().unwrap() = Some(peer);
                    }
                    meter.count(&buf[..n], vpn);
                    free = free.max(Instant::now());
                    if vpn {
                        // 2 Mbit/s in each direction, including 28 bytes of
                        // IP/UDP and an estimated 60 bytes of tunnel overhead.
                        free += Duration::from_micros(4 * (n as u64 + 88));
                    }
                    queue.push_back((free + Duration::from_millis(ms), buf[..n].to_vec()));
                } else if vpn {
                    std::thread::sleep(Duration::from_micros(150));
                }
                while queue.front().is_some_and(|p| p.0 <= Instant::now()) {
                    let (_, packet) = queue.pop_front().unwrap();
                    if blocked.load(Ordering::SeqCst) {
                        continue;
                    }
                    let peer = *client.lock().unwrap();
                    let _ = match peer.filter(|_| !upward) {
                        Some(peer) => to.send_to(&packet, peer),
                        None => to.send(&packet),
                    };
                }
            }
        });
    }
    (at, up, down, blocked)
}

/// What it takes at `level` in kbit/s: to and from the host while nothing happens, and
/// to it while a gaming mouse moves.
fn measure(level: Level, delay_ms: u64, outage: Duration) -> [f64; 3] {
    let stop = Arc::new(AtomicBool::new(false));
    let host = UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .unwrap();
    let config = Config {
        listen: host.to_string(),
        key: Some(KEY.to_string()),
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 60,
        audio: false,
        discovery: false,
        ..Config::default()
    };
    let daemon = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || {
                Ok(Box::new(Nobody) as Box<dyn InputInjector>)
            })
        })
    };
    let (at, up, down, blocked) = way(host, delay_ms, false, &stop);
    let session = Session::connect(at, Codec::H264, Some(KEY), Knock::default()).unwrap();
    let (waker, remote) = (session.waker(), session.remote());
    remote.set_quality(Quality {
        level: Some(level),
        ..Quality::default()
    });
    let (input, events) = channel();
    let leave = Arc::new(AtomicBool::new(false));
    let client = {
        let leave = Arc::clone(&leave);
        std::thread::spawn(move || session.run(None, &leave, Some(&events), &mut Blind))
    };
    // At first there is more to find out.
    std::thread::sleep(Duration::from_millis(2_500));
    let mut from_host = 0.0;
    let to_host = up.kbps(|| {
        from_host = down.kbps(|| std::thread::sleep(Duration::from_secs(2)));
    });
    let mouse = up.kbps(|| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            input
                .send(InputEvent::MouseMoveRel { dx: 1, dy: 0 })
                .unwrap();
            waker.wake();
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    if !outage.is_zero() {
        // Drop everything both ways for longer than the ordinary host and
        // viewer timeouts. This session has no reconnect loop.
        blocked.store(true, Ordering::SeqCst);
        std::thread::sleep(outage);
        let stalled = remote.health();
        blocked.store(false, Ordering::SeqCst);
        assert_eq!(stalled.fps, 0);
        assert!(stalled.silent > Duration::from_secs(6));
        let deadline = Instant::now() + Duration::from_secs(3);
        while remote.health().fps == 0 && !client.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(remote.health().fps > 0, "no picture after the outage");
    }
    leave.store(true, Ordering::SeqCst);
    client.join().unwrap().unwrap();
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
    println!("{level}, {delay_ms} ms each way: {to_host:.0} up, {from_host:.0} down, {mouse:.0} with a mouse");
    [to_host, from_host, mouse]
}

#[test]
fn all_but_the_picture_takes_little_where_data_is_scarce() {
    let levels = [Level::Balanced, Level::Saving, Level::Ultra, Level::Extreme];
    let threads =
        levels.map(|level| std::thread::spawn(move || measure(level, 25, Duration::ZERO)));
    let [balanced, saving, ultra, extreme] = threads.map(|t| t.join().unwrap());
    for [up, down, _] in [balanced, saving, ultra, extreme] {
        assert!(up < 10.0 && down < 10.0, "{up:.0} up, {down:.0} down");
    }
    // Without a pace every movement is a packet of its own.
    assert!(saving[2] < 330.0 && saving[2] < balanced[2] * 0.8);
    assert!(ultra[2] < 100.0 && extreme[2] < 50.0);
}

#[test]
fn a_hundred_ms_path_batches_movement_and_survives_a_tunnel_outage() {
    let mouse = measure(Level::Balanced, 50, Duration::from_millis(8_500))[2];
    assert!(mouse > 0.0 && mouse < 75.0, "{mouse} kbit/s");
}

#[cfg(unix)]
struct Recording {
    sound: sr_viewer::Sound,
    frames: Vec<(Instant, bool, Vec<u8>)>,
}

#[cfg(unix)]
impl Media for Recording {
    fn start(&mut self, codec: Codec) -> Result<()> {
        assert_eq!(codec, Codec::H264);
        Ok(())
    }

    fn video(&mut self, data: &[u8], _: u64, keyframe: bool) -> Result<Option<Resolution>> {
        self.frames.push((Instant::now(), keyframe, data.to_vec()));
        Ok(None) // Decode off the network thread after measuring both modes.
    }

    fn sound(&mut self) -> Option<&mut sr_viewer::Sound> {
        Some(&mut self.sound)
    }
}

#[cfg(unix)]
impl Recording {
    fn check_video(&self, start: Instant, end: Instant, saver: bool) {
        use std::io::Write;
        use std::process::{Command, Stdio};

        // Decode from the preceding keyframe, counting only the measurement window.
        let first = self.frames.partition_point(|f| f.0 < start);
        let last = self.frames.partition_point(|f| f.0 < end);
        let mut previous = start;
        let mut gap = Duration::ZERO;
        for (arrival, _, _) in &self.frames[first..last] {
            gap = gap.max(*arrival - previous);
            previous = *arrival;
        }
        gap = gap.max(end - previous);
        let key = self.frames[..first].iter().rposition(|f| f.1).unwrap();
        let mut child = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-xerror",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "framecrc",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let output = std::thread::scope(|scope| {
            scope.spawn(move || {
                for (_, _, frame) in &self.frames[key..last] {
                    input.write_all(frame).unwrap();
                }
            });
            child.wait_with_output().unwrap()
        });
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = String::from_utf8(output.stdout).unwrap();
        let size = report
            .lines()
            .find_map(|s| s.strip_prefix("#dimensions 0: "))
            .unwrap();
        let (width, height) = size.split_once('x').unwrap();
        let (width, height) = (
            width.parse::<u32>().unwrap(),
            height.parse::<u32>().unwrap(),
        );
        let frames: Vec<_> = report.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(frames.len(), last - key, "missing decoded frames");
        let measured = &frames[first - key..];
        let changes = measured
            .windows(2)
            .filter(|pair| {
                pair[0].rsplit_once(',').unwrap().1 != pair[1].rsplit_once(',').unwrap().1
            })
            .count();
        let fps = measured.len() as f64 / (end - start).as_secs_f64();
        println!(
            "{size}, {:.1} decoded fps, {changes} changing pictures, longest gap {gap:?}",
            fps
        );
        assert!(gap < Duration::from_millis(500), "stalled video: {gap:?}");
        assert!(changes > measured.len() / 2, "frozen video");
        if saver {
            assert!(width <= 640 && height <= 360 && (5.0..=9.0).contains(&fps));
        } else {
            assert!(width <= 1280 && height <= 720 && (width == 1280 || height == 720));
            assert!((20.0..=30.0).contains(&fps));
        }
    }
}

/// Real H.264 and Opus over encrypted UDP. Substitute a moving picture for
/// Windows desktop capture, keeping the host's actual encoder settings.
#[cfg(unix)]
#[test]
#[ignore = "requires FFmpeg with libx264 and real-time scheduling"]
fn traffic_over_a_two_megabit_vpn() {
    use sr_host::ffmpeg::{detect, Vendor};
    use std::os::unix::fs::PermissionsExt;

    // v0.9.2 on this workload: 82.5 kbit/s up plus 383.7 down.
    const V0_9_2_VPN_KBPS: f64 = 466.2;

    struct Mouse(Arc<AtomicUsize>);
    impl InputInjector for Mouse {
        fn inject(&mut self, event: &InputEvent) -> Result<()> {
            if matches!(event, InputEvent::MouseMoveRel { dx, .. } if *dx > 0) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
    }

    let script = r#"#!/bin/bash
args=()
for arg in "$@"; do
    arg=${arg//hwdownload,/}
    if [[ $arg == gfxcapture=* ]]; then
        scale=
        [[ $arg =~ :width=([0-9]+):height=([0-9]+), ]] && scale="scale=${BASH_REMATCH[1]}:${BASH_REMATCH[2]},"
        arg="testsrc2=rate=60:size=1280x720,$scale${arg#*,},realtime"
    fi
    args+=("$arg")
done
exec ffmpeg "${args[@]}"
"#;
    let dir = std::env::temp_dir().join(format!("sr-vpn-test-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let program = dir.join("capture");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
    let setup = detect(&program, Vendor::Nvidia, 0).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let host = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let config = Config {
        listen: host.to_string(),
        key: Some(KEY.to_string()),
        ffmpeg: Some(program.display().to_string()),
        ffmpeg_setup: Some(setup),
        audio_tone: true,
        discovery: false,
        ..Config::default()
    };
    let movements = Arc::new(AtomicUsize::new(0));
    let daemon = {
        let stop = Arc::clone(&stop);
        let movements = Arc::clone(&movements);
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || Ok(Box::new(Mouse(movements.clone()))))
        })
    };
    let (at, up, down, _) = way(host, 50, true, &stop);
    let session = Session::connect(at, Codec::H264, Some(KEY), Knock::default()).unwrap();
    let (waker, remote) = (session.waker(), session.remote());
    let (input, events) = channel();
    let leave = Arc::new(AtomicBool::new(false));
    let mut recording = Recording {
        sound: sr_viewer::Sound::new(true),
        frames: Vec::new(),
    };
    let pcm = recording.sound.queue();
    let client = {
        let leave = Arc::clone(&leave);
        std::thread::spawn(move || {
            let summary = session
                .run(None, &leave, Some(&events), &mut recording)
                .unwrap();
            (summary, recording)
        })
    };
    let mut windows = Vec::new();
    for choice in [0, -6] {
        remote.set_quality(Quality::default().taking(choice));
        std::thread::sleep(Duration::from_secs(5));
        let audio = down.sound.load(Ordering::SeqCst);
        let before = movements.load(Ordering::Relaxed);
        let mut received = 0.0;
        let mut audible = 0;
        let start = Instant::now();
        let sent = up.kbps(|| {
            received = down.kbps(|| {
                let mut next = start;
                while start.elapsed() < Duration::from_secs(10) {
                    input
                        .send(InputEvent::MouseMoveRel { dx: 1, dy: 0 })
                        .unwrap();
                    waker.wake();
                    // Consume 10 ms of real decoded stereo PCM like the output device.
                    while Instant::now() >= next {
                        let mut samples = [0; 960];
                        let ready = pcm.fill(&mut samples);
                        if samples[..ready].iter().any(|s| s.unsigned_abs() > 100) {
                            audible += 1;
                        }
                        next += Duration::from_millis(10);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
        });
        let end = Instant::now();
        let seconds = (end - start).as_secs_f64();
        let sound = (down.sound.load(Ordering::SeqCst) - audio) as f64 / 125.0 / seconds;
        let moves = (movements.load(Ordering::Relaxed) - before) as f64 / seconds;
        let total = sent + received;
        let health = remote.health();
        println!("{choice}: {total:.1} kbit/s total, {sent:.1} up, {received:.1} down including {sound:.1} audio, {moves:.1} moves/s at host, {audible} audible blocks, {health:?}");
        windows.push((start, end, choice == -6, total, moves, audible));
    }
    leave.store(true, Ordering::SeqCst);
    let (summary, recording) = client.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
    std::fs::remove_file(program).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert!(summary.audio_packets > 0 && !summary.ended_by_host);
    for (start, end, saver, total, moves, audible) in windows {
        recording.check_video(start, end, saver);
        assert!(audible >= 950, "too little decoded audio: {audible} blocks");
        assert!(moves >= if saver { 8.0 } else { 35.0 }, "{moves} moves/s");
        // Only the explicit saver trades resolution and frame rate for 80% savings.
        let budget = if saver {
            V0_9_2_VPN_KBPS * 0.2
        } else {
            1_800.0
        };
        assert!(total <= budget, "{total:.1} kbit/s exceeds {budget:.1}");
    }
}
