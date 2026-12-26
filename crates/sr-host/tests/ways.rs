//! The way between client and host fails in the middle of a session.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Codec, InputEvent, InputInjector, Resolution, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_viewer::{Knock, Media, Session};

const KEY: &str = "ways-test-key";

struct Recorder(Arc<Mutex<Vec<InputEvent>>>);

impl InputInjector for Recorder {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.0.lock().unwrap().push(event.clone());
        Ok(())
    }
}

/// When each frame came.
#[derive(Clone, Default)]
struct Frames(Arc<Mutex<Vec<Instant>>>);

impl Media for Frames {
    fn start(&mut self, _codec: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _data: &[u8], _pts: u64, _keyframe: bool) -> Result<Option<Resolution>> {
        self.0.lock().unwrap().push(Instant::now());
        Ok(Some(Resolution::new(160, 120)))
    }
}

/// A way to the host, which sees the client at an address of its own there.
struct Relay {
    at: SocketAddr,
    /// Nothing gets through any more, and nobody says so.
    dead: Arc<AtomicBool>,
}

impl Relay {
    fn new(host: SocketAddr, stop: &Arc<AtomicBool>) -> Relay {
        let outside = UdpSocket::bind("127.0.0.1:0").unwrap();
        let inside = UdpSocket::bind("127.0.0.1:0").unwrap();
        inside.connect(host).unwrap();
        let at = outside.local_addr().unwrap();
        let dead = Arc::new(AtomicBool::new(false));
        let client = Arc::new(Mutex::new(None));
        type Send = Box<dyn Fn(&[u8], SocketAddr) + std::marker::Send>;
        let pass = |from: UdpSocket, send: Send| {
            from.set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let (stop, dead) = (Arc::clone(stop), Arc::clone(&dead));
            std::thread::spawn(move || {
                let mut buf = [0; 2048];
                while !stop.load(Ordering::SeqCst) {
                    match from.recv_from(&mut buf) {
                        Ok((n, peer)) if !dead.load(Ordering::SeqCst) => send(&buf[..n], peer),
                        _ => {}
                    }
                }
            });
        };
        let (to_host, to_client) = (inside.try_clone().unwrap(), outside.try_clone().unwrap());
        let known = Arc::clone(&client);
        pass(
            outside,
            Box::new(move |data, from| {
                *known.lock().unwrap() = Some(from);
                let _ = to_host.send(data);
            }),
        );
        pass(
            inside,
            Box::new(move |data, _| {
                if let Some(client) = *client.lock().unwrap() {
                    let _ = to_client.send_to(data, client);
                }
            }),
        );
        Relay { at, dead }
    }
}

#[test]
fn the_picture_goes_on_when_the_cable_is_pulled_out() {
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
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (seen, stop) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || {
                Ok(Box::new(Recorder(Arc::clone(&seen))) as Box<dyn InputInjector>)
            })
        })
    };
    let (cable, wifi) = (Relay::new(host, &stop), Relay::new(host, &stop));
    let session = Session::connect_any(
        cable.at,
        &[wifi.at],
        Codec::H264,
        Some(KEY),
        Knock::default(),
    )
    .unwrap();
    let frames = Frames::default();
    let (input, events) = channel();
    let (waker, remote) = (session.waker(), session.remote());
    let send = |event: InputEvent| {
        input.send(event).unwrap();
        waker.wake();
    };
    // The client leaves before the host does.
    let leave = Arc::new(AtomicBool::new(false));
    let client = {
        let (leave, mut frames) = (Arc::clone(&leave), frames.clone());
        std::thread::spawn(move || session.run(None, &leave, Some(&events), &mut frames))
    };
    let count = || frames.0.lock().unwrap().len();
    let wait_for = |n: usize| {
        let start = Instant::now();
        while count() < n {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "{} of {n} frames",
                count()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(90);
    let asked = remote.health().sent.unwrap().bitrate_kbps;

    // There and back again.
    let mut keys = Vec::new();
    for (key, dying, other) in [(4, &cable, &wifi), (5, &wifi, &cable)] {
        other.dead.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(1500));
        let before = count();
        dying.dead.store(true, Ordering::SeqCst);
        let pulled = Instant::now();
        // It is not known yet that nobody gets this, and the mouse goes on.
        for down in [true, false] {
            send(InputEvent::key(key, down));
            keys.push(InputEvent::key(key, down));
            for dx in 1..=20 {
                send(InputEvent::MouseMoveRel { dx, dy: 0 });
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        wait_for(before + 60);
        let all = frames.0.lock().unwrap();
        let longest = all
            .windows(2)
            .filter(|w| w[1] >= pulled)
            .map(|w| w[1] - w[0])
            .max()
            .unwrap();
        println!("no picture for {longest:?}");
        assert!(
            longest < Duration::from_millis(1000),
            "no picture for {longest:?}"
        );
    }
    // This way is as quick as a cable, so the picture gets better.
    let start = Instant::now();
    let better = || {
        remote
            .health()
            .sent
            .is_some_and(|s| s.bitrate_kbps > 2 * asked)
    };
    while !better() {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "{:?}",
            remote.health()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    wait_for(count() + 60);
    assert!(
        remote.health().fine && remote.health().lost == 0,
        "{:?}",
        remote.health()
    );
    leave.store(true, Ordering::SeqCst);
    let summary = client.join().unwrap().unwrap();
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
    assert!(!summary.ended_by_host);
    let seen = seen.lock().unwrap();
    let pressed = seen.iter().filter(|e| matches!(e, InputEvent::Key { .. }));
    assert_eq!(pressed.cloned().collect::<Vec<_>>(), keys);
}
