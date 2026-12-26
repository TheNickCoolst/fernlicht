//! A client that draws the mouse pointer itself learns what it looks like and where
//! it is.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sr_core::{Codec, InputEvent, InputInjector, Resolution, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_viewer::{Knock, Media, Pointer, Quality, Session};

const KEY: &str = "test-key-1234";
const DISPLAY: (u16, u16) = (160, 120);

struct Ignore;

impl InputInjector for Ignore {
    fn inject(&mut self, _event: &InputEvent) -> Result<()> {
        Ok(())
    }
}

/// When the window heard of the pointer for the first time. All other times count from
/// then, for on a busy machine a host needs a while to begin.
type Began = Arc<OnceLock<Instant>>;

/// What a window would be told, and when.
struct Window {
    began: Began,
    told: Vec<(Duration, Option<Pointer>)>,
}

impl Media for Window {
    fn start(&mut self, _codec: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _data: &[u8], _pts_us: u64, _keyframe: bool) -> Result<Option<Resolution>> {
        Ok(None)
    }

    fn pointer(&mut self, pointer: Option<Pointer>) {
        let began = self.began.get_or_init(Instant::now);
        self.told.push((began.elapsed(), pointer));
    }
}

/// The way to `host`, on which nothing gets through for a while. Times in milliseconds.
fn way(
    host: SocketAddr,
    gap: std::ops::Range<u64>,
    began: &Began,
    stop: &Arc<AtomicBool>,
) -> SocketAddr {
    let socket = || {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("port");
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("timeout");
        Arc::new(socket)
    };
    let (outside, inside) = (socket(), socket());
    let at = outside.local_addr().expect("address");
    let client = Arc::new(Mutex::new(None));
    for out in [true, false] {
        let (from, to) = if out {
            (&inside, &outside)
        } else {
            (&outside, &inside)
        };
        let (from, to, client) = (Arc::clone(from), Arc::clone(to), Arc::clone(&client));
        let (gap, began, stop) = (gap.clone(), Arc::clone(began), Arc::clone(stop));
        std::thread::spawn(move || {
            let mut buf = [0; 2048];
            while !stop.load(Ordering::SeqCst) {
                let Ok((n, peer)) = from.recv_from(&mut buf) else {
                    continue;
                };
                let mut client = client.lock().unwrap();
                if !out {
                    *client = Some(peer);
                }
                let to_whom = if out { *client } else { Some(host) };
                let now = began
                    .get()
                    .map_or(0, |began| began.elapsed().as_millis() as u64);
                if !gap.contains(&now) {
                    let _ = to_whom.map(|whom| to.send_to(&buf[..n], whom));
                }
            }
        });
    }
    at
}

/// Watches a host for a while and moves its mouse at these times, in milliseconds.
fn watch(
    host: Config,
    own_pointer: bool,
    time: u64,
    moves: &[(u64, InputEvent)],
    gap: Option<std::ops::Range<u64>>,
) -> Vec<(Duration, Option<Pointer>)> {
    let port = UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .expect("port");
    let config = Config {
        listen: port.to_string(),
        key: Some(KEY.to_string()),
        test_pattern: true,
        audio: false,
        discovery: false,
        // No such display, so that it is as large as the test picture.
        display: u32::MAX,
        pattern_width: DISPLAY.0.into(),
        pattern_height: DISPLAY.1.into(),
        ..host
    };
    let address = config.listen.parse().expect("address");
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || {
                Ok(Box::new(Ignore) as Box<dyn InputInjector>)
            })
        })
    };
    let began = Began::default();
    let address = gap.map_or(address, |gap| way(address, gap, &began, &stop));
    let session =
        Session::connect(address, Codec::H264, Some(KEY), Knock::default()).expect("connect");
    session.remote().set_quality(Quality {
        own_pointer,
        ..Quality::default()
    });
    let (tx, rx) = channel();
    let mut window = Window {
        began: Arc::clone(&began),
        told: Vec::new(),
    };
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (waker, over) = (session.waker(), &over);
        scope.spawn(move || {
            let connected = Instant::now();
            while began.get().is_none() && connected.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let start = began.get().copied().unwrap_or(connected);
            for (at, event) in moves {
                std::thread::sleep(Duration::from_millis(*at).saturating_sub(start.elapsed()));
                tx.send(event.clone()).expect("send");
                waker.wake();
            }
            // Nothing more comes, but the session goes on.
            std::thread::sleep(Duration::from_millis(time).saturating_sub(start.elapsed()));
            over.store(true, Ordering::SeqCst);
        });
        session
            .run(None, over, Some(&rx), &mut window)
            .expect("session");
    });
    stop.store(true, Ordering::SeqCst);
    daemon.join().expect("daemon thread").expect("daemon");
    window.told
}

#[test]
fn the_client_can_draw_the_pointer() {
    let host = Config {
        pointer_test: true,
        ..Config::default()
    };
    let moves = [
        (100, InputEvent::mouse_abs(10_000, 20_000)),
        (900, InputEvent::MouseMoveRel { dx: 16, dy: -12 }),
        (1000, InputEvent::MouseMoveRel { dx: 16, dy: 0 }),
        (1500, InputEvent::mouse_abs(30_000, 40_000)),
    ];
    let told = watch(host, true, 3300, &moves, None);
    let pointers: Vec<(u64, Pointer)> = told
        .into_iter()
        .map(|(at, pointer)| {
            (
                at.as_millis() as u64,
                pointer.expect("never in the picture"),
            )
        })
        .collect();
    assert!(pointers.iter().all(|(_, p)| p.display == DISPLAY));

    // Each shape for a while, among them one that takes many messages.
    let mut shapes: Vec<_> = pointers
        .iter()
        .map(|(_, p)| p.shape.as_ref().map(|s| (s.width, s.hotspot_x)))
        .collect();
    shapes.dedup();
    let expected = [
        None,
        Some((32, 0)),
        Some((32, 16)),
        Some((48, 24)),
        Some((128, 0)),
        None,
    ];
    assert_eq!(shapes, expected);

    // Where it is only comes along while the client cannot know it.
    let at = |from: u64, to: u64| {
        let shown = pointers.iter().filter(|(_, p)| p.shape.is_some());
        shown
            .filter(|(ms, _)| (from..to).contains(ms))
            .map(|(_, p)| p.at)
            .collect::<Vec<_>>()
    };
    let moved = |x: u32, y: i32| {
        let y = 20_000 + y * 65_536 / i32::from(DISPLAY.1);
        Some((
            10_000 + (x * 65_536 / u32::from(DISPLAY.0)) as u16,
            y as u16,
        ))
    };
    assert!(
        at(500, 900).iter().all(Option::is_none),
        "{:?}",
        at(500, 900)
    );
    assert_eq!(at(900, 1000), [moved(16, -12)]);
    assert!(
        at(1000, 1500).iter().all(|&at| at == moved(32, -12)),
        "{:?}",
        at(1000, 1500)
    );
    assert!(
        at(1500, 3300).iter().all(Option::is_none),
        "{:?}",
        at(1500, 3300)
    );
    assert!(at(1500, 3300).len() >= 3);
}

#[test]
fn a_shape_that_got_lost_comes_again() {
    let host = Config {
        pointer_test: true,
        ..Config::default()
    };
    // The text cursor and the disc are new during that time.
    let told = watch(host, true, 5200, &[], Some(1000..2400));
    let shown = |from: u64, to: u64| {
        let during = told
            .iter()
            .filter(|(at, _)| (from..to).contains(&(at.as_millis() as u64)));
        let shape = |p: &Pointer| p.shape.as_ref().map(|s| (s.width, s.hotspot_x));
        let mut shapes: Vec<_> = during.map(|(_, p)| p.as_ref().and_then(shape)).collect();
        shapes.dedup();
        shapes
    };
    assert_eq!(shown(1100, 2300), [], "nothing gets through");
    let expected = [None, Some((32, 0)), Some((32, 16)), Some((48, 24))];
    let later = shown(2900, 5200);
    assert!(
        later.windows(4).any(|shapes| shapes == expected),
        "{later:?}"
    );
}

#[test]
fn a_pointer_that_the_host_draws_needs_no_words() {
    // Because the client wants it that way, or because the host knows no other.
    for (pointer_test, own_pointer) in [(true, false), (false, true)] {
        let host = Config {
            pointer_test,
            ..Config::default()
        };
        let told = watch(
            host,
            own_pointer,
            700,
            &[(100, InputEvent::mouse_abs(1, 2))],
            None,
        );
        assert!(!told.is_empty());
        assert!(told.iter().all(|(_, pointer)| pointer.is_none()));
    }
}
