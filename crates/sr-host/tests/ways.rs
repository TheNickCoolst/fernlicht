//! The way between client and host fails in the middle of a session.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Codec, InputEvent, InputInjector, Resolution, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_viewer::{Cost, Knock, Media, Session};

const KEY: &str = "ways-test-key";

struct Recorder(Arc<Mutex<Vec<InputEvent>>>);

impl InputInjector for Recorder {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.0.lock().unwrap().push(event.clone());
        Ok(())
    }
}

/// When each frame came, and whether it was a keyframe.
#[derive(Clone, Default)]
struct Frames(Arc<Mutex<Vec<(Instant, bool)>>>);

impl Frames {
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn wait_for(&self, n: usize) {
        let start = Instant::now();
        while self.count() < n {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "{} of {n} frames",
                self.count()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Media for Frames {
    fn start(&mut self, _codec: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _data: &[u8], _pts: u64, keyframe: bool) -> Result<Option<Resolution>> {
        self.0.lock().unwrap().push((Instant::now(), keyframe));
        Ok(Some(Resolution::new(160, 120)))
    }
}

/// A way to the host, which sees the client at an address of its own there.
struct Relay {
    at: SocketAddr,
    /// Nothing gets through any more, and nobody says so.
    dead: Arc<AtomicBool>,
    /// So many packets were sent all the same, in either direction.
    in_vain: Arc<AtomicUsize>,
}

impl Relay {
    fn new(host: SocketAddr, stop: &Arc<AtomicBool>) -> Relay {
        let outside = UdpSocket::bind("127.0.0.1:0").unwrap();
        let inside = UdpSocket::bind("127.0.0.1:0").unwrap();
        inside.connect(host).unwrap();
        let at = outside.local_addr().unwrap();
        let dead = Arc::new(AtomicBool::new(false));
        let in_vain = Arc::new(AtomicUsize::new(0));
        let client = Arc::new(Mutex::new(None));
        type Send = Box<dyn Fn(&[u8], SocketAddr) + std::marker::Send>;
        let pass = |from: UdpSocket, send: Send| {
            from.set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let (stop, dead) = (Arc::clone(stop), Arc::clone(&dead));
            let in_vain = Arc::clone(&in_vain);
            std::thread::spawn(move || {
                let mut buf = [0; 2048];
                while !stop.load(Ordering::SeqCst) {
                    match from.recv_from(&mut buf) {
                        Ok((n, peer)) if !dead.load(Ordering::SeqCst) => send(&buf[..n], peer),
                        Ok(_) => _ = in_vain.fetch_add(1, Ordering::SeqCst),
                        Err(_) => {}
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
        Relay { at, dead, in_vain }
    }
}

type Daemon = std::thread::JoinHandle<Result<()>>;

/// A host with a test picture, which writes down what it hears in `seen`.
fn start_host(seen: &Arc<Mutex<Vec<InputEvent>>>, stop: &Arc<AtomicBool>) -> (SocketAddr, Daemon) {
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
    let (seen, stop) = (Arc::clone(seen), Arc::clone(stop));
    let daemon = std::thread::spawn(move || {
        run_daemon_with(&config, &stop, || {
            Ok(Box::new(Recorder(Arc::clone(&seen))) as Box<dyn InputInjector>)
        })
    });
    (host, daemon)
}

/// On the road: for some seconds nothing gets through at all.
#[test]
fn in_a_hole_nothing_is_sent_and_after_it_there_is_a_fresh_picture() {
    let stop = Arc::new(AtomicBool::new(false));
    let (host, daemon) = start_host(&Arc::default(), &stop);
    let way = Relay::new(host, &stop);
    let session = Session::connect(way.at, Codec::H264, Some(KEY), Knock::default()).unwrap();
    let frames = Frames::default();
    let leave = Arc::new(AtomicBool::new(false));
    let client = {
        let (leave, mut frames) = (Arc::clone(&leave), frames.clone());
        std::thread::spawn(move || session.run(None, &leave, None, &mut frames))
    };
    frames.wait_for(60);

    way.dead.store(true, Ordering::SeqCst);
    // It takes the host a second to be sure.
    std::thread::sleep(Duration::from_millis(1_300));
    let (before, sent) = (frames.count(), way.in_vain.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(1_000));
    let sent = way.in_vain.load(Ordering::SeqCst) - sent;
    assert!(sent < 45, "{sent} packets, and 60 pictures a second");

    way.dead.store(false, Ordering::SeqCst);
    let back = Instant::now();
    frames.wait_for(before + 60);
    let all = frames.0.lock().unwrap().clone();
    let (at, keyframe) = all[before];
    println!("a picture after {:?}, {sent} packets in vain", at - back);
    assert!(keyframe && at - back < Duration::from_millis(600));

    leave.store(true, Ordering::SeqCst);
    client.join().unwrap().unwrap();
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
}

#[test]
fn the_picture_goes_on_when_the_cable_is_pulled_out() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (host, daemon) = start_host(&seen, &stop);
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
    // The device goes online with a phone. For all it knows that is the way to the host.
    remote.set_cost(Cost::Counted);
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
    frames.wait_for(90);
    let asked = remote.health().sent.unwrap().bitrate_kbps;

    // There and back again.
    let mut keys = Vec::new();
    for (key, dying, other) in [(4, &cable, &wifi), (5, &wifi, &cable)] {
        other.dead.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(1500));
        let before = frames.count();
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
        frames.wait_for(before + 60);
        let all = frames.0.lock().unwrap();
        let longest = all
            .windows(2)
            .filter(|w| w[1].0 >= pulled)
            .map(|w| w[1].0 - w[0].0)
            .max()
            .unwrap();
        println!("no picture for {longest:?}");
        assert!(
            longest < Duration::from_millis(1000),
            "no picture for {longest:?}"
        );
    }
    // This way is as quick as a cable, so the picture gets better, whatever data costs
    // elsewhere.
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
    frames.wait_for(frames.count() + 60);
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
