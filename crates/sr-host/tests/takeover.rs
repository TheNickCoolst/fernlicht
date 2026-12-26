//! Two devices and one host: the second one is told that the host is busy, and may
//! take over if it knows the key.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sr_core::{Codec, Error, InputEvent, InputInjector, Resolution, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_viewer::discover::scan;
use sr_viewer::{Knock, Media, Session, Summary};

const KEY: &str = "test-key-1234";

struct Nobody;

impl InputInjector for Nobody {
    fn inject(&mut self, _: &InputEvent) -> Result<()> {
        Ok(())
    }
}

struct Counter(Arc<AtomicU64>);

impl Media for Counter {
    fn start(&mut self, _: Codec) -> Result<()> {
        Ok(())
    }

    fn video(&mut self, _: &[u8], _: u64, _: bool) -> Result<Option<Resolution>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }
}

/// Somebody who watches the host's screen.
struct Device {
    pictures: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<Summary>>,
}

impl Device {
    fn watch(session: Session) -> Device {
        let (pictures, stop) = (Arc::<AtomicU64>::default(), Arc::<AtomicBool>::default());
        let thread = {
            let (mut media, stop) = (Counter(Arc::clone(&pictures)), Arc::clone(&stop));
            std::thread::spawn(move || session.run(None, &stop, None, &mut media))
        };
        Device {
            pictures,
            stop,
            thread,
        }
    }

    /// Wait for so many more pictures and return how long that took.
    fn sees(&self, more: u64) -> Duration {
        let (start, goal) = (Instant::now(), self.pictures.load(Ordering::Relaxed) + more);
        while self.pictures.load(Ordering::Relaxed) < goal {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no more pictures"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        start.elapsed()
    }

    fn ends(self) -> Summary {
        let start = Instant::now();
        while !self.thread.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(3), "it still goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.thread.join().expect("thread").expect("a proper end")
    }

    fn leave(self) -> Summary {
        self.stop.store(true, Ordering::Release);
        self.ends()
    }
}

fn busy(host: SocketAddr) -> bool {
    let found = scan(&[host], Duration::from_millis(200));
    assert_eq!(found.len(), 1, "it always says something");
    found[0].busy
}

#[test]
fn a_second_device_is_told_and_may_take_over() {
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = Config {
        listen: format!("127.0.0.1:{port}"),
        key: Some(KEY.to_string()),
        test_pattern: true,
        audio: false,
        discovery: false,
        pattern_width: 160,
        pattern_height: 120,
        ..Config::default()
    };
    let host: SocketAddr = config.listen.parse().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || {
                Ok(Box::new(Nobody) as Box<dyn InputInjector>)
            })
        })
    };
    let connect = |key, take| {
        let knock = Knock {
            take,
            timeout: Duration::from_secs(3),
        };
        Session::connect(host, Codec::H264, Some(key), knock)
    };

    let tablet = Device::watch(connect(KEY, false).expect("the first one"));
    tablet.sees(20);
    assert!(busy(host));

    // It does not have to wait to learn that somebody else is there.
    let start = Instant::now();
    assert!(matches!(connect(KEY, false), Err(Error::Busy)));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    // Without the key there is no taking over.
    assert!(connect("not-the-key", true).is_err_and(|e| e.is_permission_denied()));
    // Nor does it do any harm to know it and then say nothing more.
    drop(connect(KEY, true).expect("the host's answer"));
    tablet.sees(20);

    let start = Instant::now();
    let mac = Device::watch(connect(KEY, true).expect("the second one"));
    mac.sees(5);
    println!("taken over within {:?}", start.elapsed());
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    let summary = tablet.ends();
    assert!(summary.ended_by_host && summary.taken_over);

    // And back again.
    assert!(busy(host));
    let tablet = Device::watch(connect(KEY, true).expect("the first one again"));
    tablet.sees(5);
    assert!(mac.ends().taken_over);

    // Once it leaves by itself, anybody may come as usual.
    let summary = tablet.leave();
    assert!(!summary.ended_by_host && !summary.taken_over);
    let start = Instant::now();
    while busy(host) {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "the host does not get free"
        );
    }
    let mac = Device::watch(connect(KEY, false).expect("the next one"));
    mac.sees(5);
    mac.leave();

    stop.store(true, Ordering::Release);
    daemon.join().expect("thread").expect("daemon");
}
