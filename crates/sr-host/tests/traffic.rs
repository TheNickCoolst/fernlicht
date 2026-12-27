//! What a session takes besides the pictures, in either direction. On the road that
//! counts as well.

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

/// Bytes on the wire, with the headers of IP and UDP, and without the pictures.
#[derive(Clone, Default)]
struct Meter(Arc<AtomicUsize>);

impl Meter {
    fn count(&self, packet: &[u8]) {
        let kind = Header::decode(packet).map(|h| h.kind);
        if !matches!(kind, Some(Kind::Video | Kind::VideoParity)) {
            self.0.fetch_add(packet.len() + 28, Ordering::SeqCst);
        }
    }

    /// The kbit/s that `during` takes.
    fn kbps(&self, during: impl FnOnce()) -> f64 {
        let (start, before) = (Instant::now(), self.0.load(Ordering::SeqCst));
        during();
        let bytes = self.0.load(Ordering::SeqCst) - before;
        bytes as f64 / 125.0 / start.elapsed().as_secs_f64()
    }
}

/// A way that takes `ms` in each direction, and counts.
fn way(
    host: SocketAddr,
    ms: u64,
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
        from.set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();
        std::thread::spawn(move || {
            let mut queue = std::collections::VecDeque::new();
            let mut buf = [0; 2048];
            while !stop.load(Ordering::SeqCst) {
                if let Ok((n, peer)) = from.recv_from(&mut buf) {
                    if upward {
                        *client.lock().unwrap() = Some(peer);
                    }
                    meter.count(&buf[..n]);
                    queue.push_back((
                        Instant::now() + Duration::from_millis(ms),
                        buf[..n].to_vec(),
                    ));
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
    let (at, up, down, blocked) = way(host, delay_ms, &stop);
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
