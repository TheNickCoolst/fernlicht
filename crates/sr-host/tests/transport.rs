//! End-to-end streaming test over real UDP with `sr-transport`,
//! `sr-proto` input/control packets and the pattern pipeline.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sr_core::{AudioCapturer, AudioConfig, AudioFrame, InputEvent, InputInjector, Level, Result};
use sr_host::audio::spawn_audio;
use sr_host::config::Config;
use sr_host::session::{run_daemon_with, run_transport_session};
use sr_host::stats::Stats;
use sr_host::transport::{host_stages, host_transport_config, SharedTransport};
use sr_proto::control::{ControlMessage, Thrift};
use sr_proto::input::{InputBatch, InputPacket};
use sr_transport::{AssembledFrame, Stages, Transport, TransportConfig, TransportEvent};

#[derive(Clone, Default)]
struct TestInjector {
    events: Arc<std::sync::Mutex<Vec<InputEvent>>>,
}

impl InputInjector for TestInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }
}

impl TestInjector {
    fn events(&self) -> Vec<InputEvent> {
        self.events.lock().unwrap().clone()
    }
}

fn free_port() -> SocketAddr {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap()
}

fn wait_video(
    client: &Transport,
    timeout: Duration,
    mut pred: impl FnMut(&AssembledFrame) -> bool,
) -> Option<AssembledFrame> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in client.poll_events() {
            if let TransportEvent::VideoFrame(frame) = ev {
                if pred(&frame) {
                    return Some(frame);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

#[test]
fn host_streams_over_udp_and_handles_input_and_control() {
    let host_addr = free_port();
    let client_addr = free_port();

    let cfg = Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 60,
        fps: 60,
        bitrate_kbps: 4000,
        keepalive_ms: 50,
        fec: false,   // plain transport: isolate host wiring from FEC policy
        audio: false, // audio has its own E2E test below
        log_level: log::LevelFilter::Warn,
        ..Config::default()
    };
    sr_host::logger::init(cfg.log_level);

    let host_transport = Transport::bind(
        host_addr,
        client_addr,
        host_transport_config(&cfg),
        host_stages(&cfg),
        None,
    )
    .expect("host transport bind");
    let client_transport = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::with_bitrate(cfg.bitrate_kbps),
        None,
    )
    .expect("client transport bind");

    let recorder = TestInjector::default();
    let recorder_handle = recorder.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_host = Arc::clone(&stop);
    let cfg_host = cfg.clone();
    let host_thread = std::thread::spawn(move || {
        run_transport_session(host_transport, Box::new(recorder), &cfg_host, &stop_host)
    });

    // 1. Video frames arrive and carry the pattern encoder header.
    let first = wait_video(&client_transport, Duration::from_secs(10), |f| f.keyframe)
        .expect("client must receive a keyframe");
    assert!(first.data.len() >= 33, "pattern payload too short");
    assert_eq!(&first.data[0..4], b"SRP1");
    let first_id = first.frame_id;

    // 2. Client input reaches the host injector exactly once (redundancy is
    //    decoded and deduplicated by the host).
    let mut client = client_transport;
    let batch = InputBatch {
        seq: 1,
        events: vec![
            InputEvent::MouseMoveAbs { x: 1234, y: 5678 },
            InputEvent::Key {
                hid_usage: 0x04,
                down: true,
            },
        ],
    };
    let packet = InputPacket {
        batches: vec![batch],
    };
    let mut buf = vec![0u8; packet.encoded_len()];
    let n = packet.encode(&mut buf).unwrap();
    client
        .sender()
        .send_input(0, 1, &[&buf[..n]])
        .expect("send input");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut injected = Vec::new();
    while Instant::now() < deadline {
        injected = recorder_handle.events();
        if injected.len() >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(injected.len(), 2, "host must inject the two input events");
    assert!(matches!(
        injected[0],
        InputEvent::MouseMoveAbs { x: 1234, y: 5678 }
    ));
    assert!(matches!(
        injected[1],
        InputEvent::Key {
            hid_usage: 0x04,
            down: true
        }
    ));
    // Redundant input repeats must not be injected twice.
    client
        .sender()
        .send_input(0, 1, &[&buf[..n]])
        .expect("resend input");
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        recorder_handle.events().len(),
        2,
        "redundant input repeats are deduplicated"
    );

    // 3. A keyframe request from the client forces a new keyframe.
    let mut ctrl = [0u8; 64];
    let n = ControlMessage::KeyframeRequest { stream_id: 0 }
        .encode(&mut ctrl)
        .unwrap();
    client
        .sender()
        .send_control(0, &ctrl[..n])
        .expect("send keyframe request");
    let key = wait_video(&client, Duration::from_secs(2), |f| {
        f.keyframe && f.frame_id > first_id
    })
    .expect("client must receive a forced keyframe");
    assert!(key.keyframe);

    // 4. Session teardown. Send StreamStop, and set the stop flag if the host
    //    has not ended soon after that.
    let n = ControlMessage::StreamStop { reason: 0 }
        .encode(&mut ctrl)
        .unwrap();
    let _ = client.sender().send_control(0, &ctrl[..n]);
    let deadline = Instant::now() + Duration::from_millis(600);
    while !host_thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !host_thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(host_thread.is_finished(), "host must stop");
    let result = host_thread.join().expect("host thread must not panic");
    assert!(result.is_ok(), "host session error: {:?}", result.err());
    client.shutdown();
}

/// The levels the host has told the client since the last call, within `timeout`
/// or until it is `wanted`.
fn wait_level(client: &Transport, timeout: Duration, wanted: Option<(Level, bool)>) -> Vec<Thrift> {
    let mut told = Vec::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in client.poll_events() {
            if let TransportEvent::Control(data) = ev {
                if let Ok(ControlMessage::Thrift(thrift)) = ControlMessage::decode(&data) {
                    told.push(thrift);
                }
            }
        }
        let last = told.last().map(|t| (t.level, t.automatic));
        if last.is_some() && last == wanted {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    told
}

#[test]
fn a_client_that_asks_for_a_level_is_told_what_it_gets() {
    let (host_addr, client_addr) = (free_port(), free_port());
    let cfg = Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 60,
        fps: 60,
        audio: false,
        log_level: log::LevelFilter::Warn,
        ..Config::default()
    };
    sr_host::logger::init(cfg.log_level);
    let host = Transport::bind(
        host_addr,
        client_addr,
        host_transport_config(&cfg),
        host_stages(&cfg),
        None,
    )
    .unwrap();
    let mut client = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::with_bitrate(4000),
        None,
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_host = Arc::clone(&stop);
    let session = std::thread::spawn(move || {
        run_transport_session(host, Box::new(TestInjector::default()), &cfg, &stop_host)
    });

    // Older clients would not know what to do with it.
    wait_video(&client, Duration::from_secs(10), |f| f.keyframe).expect("video");
    let told = wait_level(&client, Duration::from_millis(300), None);
    assert!(told.is_empty(), "{told:?}");

    let ask = |client: &mut Transport, number, level, automatic| {
        let mut buf = [0u8; 64];
        let wish = ControlMessage::Thrift(Thrift {
            number,
            level,
            automatic,
        });
        let n = wish.encode(&mut buf).unwrap();
        client.sender().send_control(0, &buf[..n]).unwrap();
    };
    ask(&mut client, 1, Level::Ultra, true);
    let ultra = (Level::Ultra, true);
    let told = wait_level(&client, Duration::from_secs(2), Some(ultra));
    assert_eq!(told.last().map(|t| (t.level, t.automatic)), Some(ultra));

    ask(&mut client, 2, Level::Extreme, false);
    // One that was overtaken on the way counts no more.
    ask(&mut client, 1, Level::Quality, false);
    let extreme = (Level::Extreme, false);
    let told = wait_level(&client, Duration::from_secs(2), Some(extreme));
    let last = told.last().copied().expect("an answer");
    assert_eq!((last.level, last.automatic), extreme);
    // It is told once more, as messages can overtake each other, and then no more.
    let told = wait_level(&client, Duration::from_millis(2_500), None);
    assert!((1..=2).contains(&told.len()), "{told:?}");
    assert!(told.iter().all(|t| t.level == Level::Extreme));
    assert!(told
        .iter()
        .all(|t| t.number.wrapping_sub(last.number) < 100));

    stop.store(true, Ordering::SeqCst);
    assert!(session.join().unwrap().is_ok());
    client.shutdown();
}

#[test]
fn ping_replies_keep_an_idle_viewer_connected() {
    let (host_addr, client_addr) = (free_port(), free_port());
    let cfg = Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 10,
        audio: false,
        ..Config::default()
    };
    let host = Transport::bind(
        host_addr,
        client_addr,
        host_transport_config(&cfg),
        host_stages(&cfg),
        None,
    )
    .unwrap();
    let client = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::with_bitrate(cfg.bitrate_kbps),
        None,
    )
    .unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let session = scope
            .spawn(|| run_transport_session(host, Box::<TestInjector>::default(), &cfg, &stop));
        // The receive thread answers pings, but no input or control events
        // reach the host for longer than its six-second silence timeout.
        let start = Instant::now();
        let frame = wait_video(&client, Duration::from_secs(8), |_| {
            start.elapsed() >= Duration::from_secs(7)
        });
        // Keep the UDP port open but stop answering. The host should now
        // release the session without a goodbye or a port-unreachable error.
        client.shutdown();
        let _silent = UdpSocket::bind(client_addr).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !session.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let timed_out = session.is_finished();
        stop.store(true, Ordering::SeqCst);
        session.join().unwrap().unwrap();
        assert!(frame.is_some(), "host dropped a responsive viewer");
        assert!(timed_out, "host kept a silent viewer connected");
    });
}

#[test]
fn host_session_stops_on_peer_close_and_stop_flag() {
    let host_addr = free_port();
    let client_addr = free_port();

    let cfg = Config {
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 120,
        fps: 120,
        bitrate_kbps: 2000,
        keepalive_ms: 30,
        audio: false,
        ..Config::default()
    };

    let host_transport = Transport::bind(
        host_addr,
        client_addr,
        host_transport_config(&cfg),
        host_stages(&cfg),
        None,
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_host = Arc::clone(&stop);
    let cfg_host = cfg.clone();
    let recorder = TestInjector::default();
    let host_thread = std::thread::spawn(move || {
        run_transport_session(host_transport, Box::new(recorder), &cfg_host, &stop_host)
    });
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !host_thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(host_thread.is_finished(), "host must stop on stop flag");
    assert!(host_thread.join().unwrap().is_ok());
}

#[test]
fn daemon_accepts_client_and_streams_video_and_input() {
    let host_addr = free_port();
    let client_addr = free_port();
    let cfg = Config {
        listen: host_addr.to_string(),
        test_pattern: true,
        pattern_width: 160,
        pattern_height: 120,
        pattern_fps: 60,
        fps: 60,
        bitrate_kbps: 3000,
        keepalive_ms: 50,
        fec: false,
        audio: false,
        discovery: false,
        log_level: log::LevelFilter::Warn,
        ..Config::default()
    };
    sr_host::logger::init(cfg.log_level);
    let recorder = TestInjector::default();
    let rec = recorder.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_daemon = Arc::clone(&stop);
    let cfg_daemon = cfg.clone();
    let daemon = std::thread::spawn(move || {
        run_daemon_with(&cfg_daemon, &stop_daemon, move || {
            Ok(Box::new(rec.clone()) as Box<dyn InputInjector>)
        })
    });

    let mut client = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::with_bitrate(cfg.bitrate_kbps),
        None,
    )
    .expect("client transport bind");
    let start = Instant::now();
    let now_us = || start.elapsed().as_micros() as u64;
    let encode = |seq: u32, x: u16| {
        let packet = InputPacket {
            batches: vec![InputBatch {
                seq,
                events: vec![InputEvent::MouseMoveAbs { x, y: 7 }],
            }],
        };
        let mut buf = vec![0u8; packet.encoded_len()];
        let n = packet.encode(&mut buf).unwrap();
        buf.truncate(n);
        buf
    };
    // First datagram wakes the daemon and is consumed as the accept trigger.
    // Retransmit so the host receives an input packet over the session.
    // Video starts after the daemon accepted the peer.
    let frame = (0..50)
        .find_map(|_| {
            let _ = client.sender().send_input(now_us(), 1, &[&encode(1, 11)]);
            wait_video(&client, Duration::from_millis(200), |f| f.keyframe)
        })
        .expect("client must receive video after daemon accept");
    assert_eq!(&frame.data[0..4], b"SRP1");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut seq = 2u32;
    while Instant::now() < deadline && recorder.events().is_empty() {
        let _ = client
            .sender()
            .send_input(now_us(), seq, &[&encode(seq, 22u16)]);
        seq = seq.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(20));
    }
    let events = recorder.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, InputEvent::MouseMoveAbs { y: 7, .. })),
        "host must inject input after daemon accept, got {events:?}"
    );
    stop.store(true, Ordering::SeqCst);
    daemon
        .join()
        .expect("daemon thread")
        .expect("daemon result");
    client.shutdown();
}

/// Synthetic audio source: emits `left` 440 Hz chunks, then idles.
struct ToneCapturer {
    left: u32,
    cfg: AudioConfig,
}

impl AudioCapturer for ToneCapturer {
    fn start(&mut self, cfg: &AudioConfig) -> Result<()> {
        self.cfg = cfg.clone();
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<AudioFrame>> {
        if self.left == 0 {
            std::thread::sleep(timeout);
            return Ok(None);
        }
        self.left -= 1;
        let frames = self.cfg.frames_per_chunk();
        let mut pcm = Vec::with_capacity(frames * self.cfg.channels as usize * 2);
        for i in 0..frames {
            let phase = i as f32 * 440.0 / self.cfg.sample_rate as f32 * std::f32::consts::TAU;
            let s = (phase.sin() * 8000.0) as i16;
            for _ in 0..self.cfg.channels {
                pcm.extend_from_slice(&s.to_le_bytes());
            }
        }
        Ok(Some(AudioFrame::new(
            0,
            self.cfg.sample_rate,
            self.cfg.channels,
            pcm.into(),
        )))
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn host_audio_reaches_client_as_opus_over_udp() {
    let host_addr = free_port();
    let client_addr = free_port();
    let acfg = AudioConfig::default();

    let host_transport = Transport::bind(
        host_addr,
        client_addr,
        TransportConfig::default(),
        Stages::with_bitrate(4000),
        None,
    )
    .unwrap();
    let client_transport = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::with_bitrate(4000),
        None,
    )
    .unwrap();

    let shared = SharedTransport::new(host_transport);
    let stats = Arc::new(Stats::new());
    let encoder = sr_audio::OpusEncoder::new(&acfg, 64_000).unwrap();
    let capturer = ToneCapturer {
        left: 8,
        cfg: acfg.clone(),
    };
    let handle = spawn_audio(
        Box::new(capturer),
        encoder,
        shared.clone(),
        acfg.clone(),
        Arc::clone(&stats),
    )
    .unwrap();

    let mut decoder = sr_audio::OpusDecoder::new(&acfg).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut decoded = 0;
    while Instant::now() < deadline && decoded == 0 {
        for ev in client_transport.poll_events() {
            if let TransportEvent::Audio { data, .. } = ev {
                let frame = decoder.decode(&data).expect("opus decode");
                assert_eq!(frame.sample_rate, 48_000);
                assert!(frame.frames() > 0);
                decoded += 1;
            }
        }
        if decoded == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(decoded >= 1, "client must receive decodable Opus audio");
    handle.stop();
    let (packets, bytes) = stats.audio_counts();
    assert!(packets >= 1);
    assert!(bytes > 0);
    shared.shutdown();
    client_transport.shutdown();
}

#[test]
fn sound_comes_in_long_packets_where_data_is_precious() {
    let (host_addr, client_addr) = (free_port(), free_port());
    let bind = |from, to| {
        Transport::bind(
            from,
            to,
            TransportConfig::default(),
            Stages::with_bitrate(4000),
            None,
        )
        .unwrap()
    };
    let shared = SharedTransport::new(bind(host_addr, client_addr));
    let client = bind(client_addr, host_addr);
    shared.bound_sound(32, 40);
    assert_eq!(shared.sound_kbps(128), 32);
    let acfg = AudioConfig::default();
    let stats = Arc::new(Stats::new());
    // The last three chunks are not enough for another packet.
    let handle = spawn_audio(
        Box::new(ToneCapturer {
            left: 11,
            cfg: acfg.clone(),
        }),
        sr_audio::OpusEncoder::new(&acfg, 128_000).unwrap(),
        shared.clone(),
        acfg.clone(),
        Arc::clone(&stats),
    )
    .unwrap();
    let mut decoder = sr_audio::OpusDecoder::new(&acfg).unwrap();
    let mut heard = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && heard.len() < 2 {
        for ev in client.poll_events() {
            if let TransportEvent::Audio { data, .. } = ev {
                heard.push((decoder.decode(&data).unwrap().frames(), data.len()));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(50));
    handle.stop();
    assert_eq!(heard.len(), 2);
    for (frames, bytes) in heard {
        assert_eq!(frames, 40 * 48);
        assert!(bytes <= 240, "{bytes} bytes are more than 32 kbit/s");
    }
    assert_eq!(stats.audio_counts().0, 2);
    shared.shutdown();
    client.shutdown();
}
