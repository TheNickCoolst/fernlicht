//! Client input over an encrypted session reaches the host's injector.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{InputEvent, InputInjector, Result};
use sr_host::config::Config;
use sr_host::session::run_daemon_with;
use sr_proto::input::{InputBatch, InputPacket};
use sr_transport::{bind_udp, Stages, Transport, TransportConfig, TransportEvent};

const KEY: &str = "test-key-1234";

struct Recorder(Arc<Mutex<Vec<InputEvent>>>);

impl InputInjector for Recorder {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.0.lock().expect("lock").push(event.clone());
        Ok(())
    }
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .expect("port")
        .port()
}

#[test]
fn input_arrives_once_and_in_order_with_the_right_key_only() {
    let config = Config {
        listen: format!("127.0.0.1:{}", free_port()),
        key: Some(KEY.to_string()),
        test_pattern: true,
        audio: false,
        discovery: false,
        pattern_width: 160,
        pattern_height: 120,
        ..Config::default()
    };
    let host = config.listen.parse().expect("address");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (seen, stop) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, move || {
                Ok(Box::new(Recorder(Arc::clone(&seen))) as Box<dyn InputInjector>)
            })
        })
    };
    let socket = || {
        let local = "127.0.0.1:0".parse().expect("address");
        bind_udp(local, host, &TransportConfig::default()).expect("socket")
    };

    // A wrong key is refused and starts nothing.
    let wrong =
        sr_crypto::client_handshake(&*socket(), "not-the-key", false, Duration::from_secs(3));
    assert!(wrong.err().is_some_and(|e| e.is_permission_denied()));

    let socket = socket();
    let keys =
        sr_crypto::client_handshake(&*socket, KEY, false, Duration::from_secs(3)).expect("keys");
    let mut stages = Stages::with_bitrate(20_000);
    keys.install(&mut stages);
    let mut client = Transport::from_socket(socket, TransportConfig::default(), stages, None)
        .expect("transport");

    let events = [
        InputEvent::mouse_abs(100, 200),
        InputEvent::key(4, true),
        InputEvent::key(4, false),
    ];
    let mut batches = Vec::new();
    for (i, event) in events.iter().enumerate() {
        let seq = i as u32 + 1;
        batches.push(InputBatch {
            seq,
            events: vec![event.clone()],
        });
        let packet = InputPacket {
            batches: batches.clone(),
        };
        let mut buf = vec![0u8; packet.encoded_len()];
        let n = packet.encode(&mut buf).expect("encode");
        client
            .sender()
            .send_input(0, seq, &[&buf[..n]])
            .expect("send");
        std::thread::sleep(Duration::from_millis(20));
    }

    let start = Instant::now();
    while seen.lock().expect("lock").len() < events.len() && start.elapsed().as_secs() < 3 {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    // Every packet repeats the previous ones; each event must apply only once.
    assert_eq!(*seen.lock().expect("lock"), events);

    client.shutdown();
    stop.store(true, Ordering::SeqCst);
    daemon.join().expect("daemon thread").expect("daemon");
}

#[test]
fn a_session_without_video_is_ended_and_the_host_stays_up() {
    let config = Config {
        listen: format!("127.0.0.1:{}", free_port()),
        key: Some(KEY.to_string()),
        ffmpeg: Some("/no/such/ffmpeg".to_string()),
        ffmpeg_args: Some("-i nothing".to_string()),
        audio: false,
        discovery: false,
        ..Config::default()
    };
    let host = config.listen.parse().expect("address");
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            run_daemon_with(&config, &stop, || {
                Ok(Box::new(Recorder(Arc::default())) as Box<dyn InputInjector>)
            })
        })
    };
    // The second round only works if the first one freed the port.
    for round in 0..2 {
        let local = "127.0.0.1:0".parse().expect("address");
        let socket = bind_udp(local, host, &TransportConfig::default()).expect("socket");
        let keys = sr_crypto::client_handshake(&*socket, KEY, false, Duration::from_secs(5))
            .expect("keys");
        let mut stages = Stages::with_bitrate(20_000);
        keys.install(&mut stages);
        let mut client = Transport::from_socket(socket, TransportConfig::default(), stages, None)
            .expect("transport");
        client.sender().send_control(0, &[]).expect("first packet");
        let start = Instant::now();
        let mut told = false;
        while !told && start.elapsed().as_secs() < 15 {
            told = client
                .wait_events(Duration::from_millis(50))
                .iter()
                .any(|e| matches!(e, TransportEvent::Control(_)));
        }
        assert!(told, "round {round}: the client was not told");
    }
    stop.store(true, Ordering::SeqCst);
    daemon.join().expect("daemon thread").expect("daemon");
}
