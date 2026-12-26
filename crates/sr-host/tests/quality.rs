//! A client changes the picture of a running session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sr_core::{Codec, InputEvent, InputInjector, Resolution, Result};
use sr_host::config::Config;
#[cfg(unix)]
use sr_host::ffmpeg::{DataRate, Vendor};
use sr_host::session::run_daemon_with;
use sr_viewer::{Knock, Media, Quality, Remote, Session, Summary};

struct NoInput;

impl InputInjector for NoInput {
    fn inject(&mut self, _event: &InputEvent) -> Result<()> {
        Ok(())
    }
}

/// Arrival time of every frame and whether it was a keyframe.
#[derive(Clone, Default)]
struct Frames(Arc<Mutex<Vec<(Instant, bool)>>>, Arc<AtomicBool>);

impl Media for Frames {
    fn start(&mut self, _codec: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _data: &[u8], _pts: u64, keyframe: bool) -> Result<Option<Resolution>> {
        if self.1.swap(false, Ordering::SeqCst) {
            return Err(sr_core::Error::platform("broken on purpose"));
        }
        self.0.lock().unwrap().push((Instant::now(), keyframe));
        Ok(Some(Resolution::new(160, 120)))
    }
}

const KEY: &str = "quality-test-key";

struct Rig {
    remote: Remote,
    frames: Frames,
    stop: Arc<AtomicBool>,
    client: JoinHandle<Result<Summary>>,
    daemon: JoinHandle<Result<()>>,
}

impl Rig {
    fn new(config: Config) -> Rig {
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .and_then(|s| s.local_addr())
            .unwrap();
        let config = Config {
            listen: port.to_string(),
            key: Some(KEY.to_string()),
            audio: false,
            discovery: false,
            ..config
        };
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || loop {
                let result = run_daemon_with(&config, &stop, || {
                    Ok(Box::new(NoInput) as Box<dyn InputInjector>)
                });
                // A program that the other test starts at this very moment may have
                // got hold of the port, until it ends.
                if !result
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("in use"))
                {
                    return result;
                }
                std::thread::sleep(Duration::from_millis(20));
            })
        };
        let session = Session::connect(port, Codec::H264, Some(KEY), Knock::default()).unwrap();
        let remote = session.remote();
        let frames = Frames::default();
        let client = {
            let (stop, mut frames) = (Arc::clone(&stop), frames.clone());
            std::thread::spawn(move || session.run(None, &stop, None, &mut frames))
        };
        Rig {
            remote,
            frames,
            stop,
            client,
            daemon,
        }
    }

    /// Wait until the host says that it sends such a picture.
    fn wait_for(&self, what: &str, ready: impl Fn(Quality) -> bool) {
        let start = Instant::now();
        while !self.remote.health().sent.is_some_and(&ready) {
            let health = self.remote.health();
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "{what}: {health:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn frames_since(&self, start: Instant) -> Vec<(Instant, bool)> {
        let all = self.frames.0.lock().unwrap();
        all.iter().filter(|f| f.0 > start).copied().collect()
    }

    fn end(self) -> Summary {
        self.stop.store(true, Ordering::SeqCst);
        let summary = self.client.join().unwrap().unwrap();
        self.daemon.join().unwrap().unwrap();
        summary
    }
}

#[test]
fn a_client_chooses_rate_and_bitrate_while_the_stream_runs() {
    let rig = Rig::new(Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 40,
        ..Config::default()
    });
    rig.wait_for("the host says what it sends", |q| q.fps == 40);

    rig.remote.set_quality(Quality {
        fps: 20,
        bitrate_kbps: 3000,
        ..Quality::default()
    });
    rig.wait_for("the wish is granted", |q| {
        q.fps == 20 && q.bitrate_kbps == 3000
    });
    let changed = Instant::now();
    std::thread::sleep(Duration::from_millis(2500));
    let after = rig.frames_since(changed).len();
    assert!((35..=60).contains(&after), "{after} frames in 2.5 s");
    let health = rig.remote.health();
    assert_eq!(health.lost, 0, "the change itself loses nothing");
    assert!(health.fps <= 25, "{health:?}");
    let summary = rig.end();
    assert_eq!(summary.decode_errors + summary.skipped, 0);
}

/// The way a Windows host works, with the real ffmpeg and a test picture in
/// place of the desktop.
#[cfg(unix)]
#[test]
fn ffmpeg_follows_the_client_and_repairs_the_picture_at_once() {
    use std::os::unix::fs::PermissionsExt;

    let real = sr_host::ffmpeg::find_program(None);
    if std::process::Command::new(&real)
        .arg("-version")
        .output()
        .is_err()
    {
        return;
    }
    // Turns the capture of the desktop into a moving test picture.
    let script = r#"#!/bin/bash
args=(-re)
for arg in "$@"; do
    arg=${arg//hwdownload,/}
    if [[ $arg == gfxcapture=* ]]; then
        [[ $arg == *1/90* ]] && exit 1
        size=640x360
        [[ $arg =~ :width=([0-9]+):height=([0-9]+), ]] && size=${BASH_REMATCH[1]}x${BASH_REMATCH[2]}
        arg="testsrc2=rate=144:size=$size,${arg#*,}"
    fi
    args+=("$arg")
done
exec ffmpeg "${args[@]}"
"#;
    let program = std::env::temp_dir().join(format!("sr-desktop-{}", std::process::id()));
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();

    let setup = sr_host::ffmpeg::detect(&program, Vendor::Nvidia, 0).unwrap();
    let rate = DataRate {
        kbps: 8000,
        spend: false,
    };
    let args = setup.ffmpeg(Codec::H264, 0, 60, rate, Some((320, 180)), true);
    assert!(args.keyframes, "{args:?}");
    assert!(
        args.args
            .iter()
            .any(|a| a.contains(":width=320:height=180,")),
        "{args:?}"
    );

    let rig = Rig::new(Config {
        ffmpeg: Some(program.display().to_string()),
        ffmpeg_setup: Some(setup),
        ..Config::default()
    });
    rig.wait_for("the stream starts", |q| q.fps == 60);
    let start = Instant::now();
    while rig.frames_since(start).len() < 60 {
        assert!(start.elapsed() < Duration::from_secs(5), "no pictures");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Keyframes come every ten seconds, so one within half a second was asked
    // for by the client.
    for _ in 0..3 {
        let broken = Instant::now();
        rig.frames.1.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(700));
        let repaired = rig.frames_since(broken).into_iter().find(|f| f.1);
        let took = repaired.map(|f| f.0 - broken);
        println!("repaired after {took:?}");
        assert!(
            took.is_some_and(|t| t < Duration::from_millis(500)),
            "{took:?}"
        );
    }

    // A new rate needs a new ffmpeg.
    let asked = Instant::now();
    rig.remote.set_quality(Quality {
        fps: 30,
        bitrate_kbps: 4000,
        ..Quality::default()
    });
    rig.wait_for("the wish is granted", |q| {
        q.fps == 30 && q.bitrate_kbps == 4000
    });
    std::thread::sleep(Duration::from_secs(2));
    let times: Vec<_> = rig.frames_since(asked).iter().map(|f| f.0).collect();
    let gap = times.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    println!("the change stops the picture for {gap:?}");
    assert!(gap < Duration::from_millis(1500), "{gap:?}");
    let last = times.last().copied().unwrap();
    let lately = times
        .iter()
        .filter(|t| last - **t < Duration::from_secs(1))
        .count();
    assert!(
        (25..=35).contains(&lately),
        "{lately} frames in the last second"
    );

    // Pictures that break for another reason than the network do not make the
    // host send less: this client tells it what the network carries.
    std::thread::sleep(Duration::from_secs(1));
    for _ in 0..3 {
        rig.frames.1.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(700));
    }
    let sent = rig.remote.health().sent.unwrap();
    assert_eq!((sent.fps, sent.bitrate_kbps), (30, 4000));

    // This one cannot do 90, so the host goes back to its own settings.
    rig.remote.set_quality(Quality {
        fps: 90,
        ..Quality::default()
    });
    rig.wait_for("the host's own rate", |q| q.fps == 60);
    let start = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    let count = rig.frames_since(start).len();
    assert!(count > 40, "{count} frames in a second");
    assert_eq!(rig.end().lost, 0);
    let _ = std::fs::remove_file(program);
}
