use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use sr_core::{
    CaptureConfig, Capturer, Codec, DecoderConfig, EncoderConfig, PixelFormat, VideoDecoder,
    VideoEncoder,
};
use sr_testkit::fakes::{FakeCapturer, FakeDecoder, FakeEncoder, ManualClock};
use sr_testkit::netsim::ImpairmentConfig;
use sr_transport::{Stages, Transport, TransportConfig, TransportEvent};

fn free_port() -> SocketAddr {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap()
}

#[test]
fn fake_frame_survives_transport_roundtrip() {
    let host_addr = free_port();
    let client_addr = free_port();

    let mut host = Transport::bind(
        host_addr,
        client_addr,
        TransportConfig::default(),
        Stages::default(),
        None,
    )
    .unwrap();
    let client = Transport::bind(
        client_addr,
        host_addr,
        TransportConfig::default(),
        Stages::default(),
        None,
    )
    .unwrap();

    // Build one fake encoded frame.
    let cfg = CaptureConfig {
        width: 32,
        height: 24,
        fps: 60,
        ..Default::default()
    };
    let clock = std::sync::Arc::new(ManualClock::new(0));
    let mut cap = FakeCapturer::new_manual(cfg.clone(), clock);
    cap.start(&cfg).unwrap();
    let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();

    let mut enc = FakeEncoder::new();
    let mut ecfg = EncoderConfig::new(Codec::H264, 32, 24, 60, 1000);
    ecfg.pixel_format = PixelFormat::Bgra8;
    enc.configure(&ecfg).unwrap();
    let encoded = enc.encode(&frame, true).unwrap().unwrap();

    // Send over transport.
    host.sender()
        .send_video_frame(
            0,
            encoded.frame_id,
            encoded.pts_us,
            encoded.keyframe,
            &encoded.data,
        )
        .unwrap();

    // Wait for reassembled frame on client.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got: Option<sr_transport::AssembledFrame> = None;
    while Instant::now() < deadline {
        for ev in client.poll_events() {
            if let TransportEvent::VideoFrame(f) = ev {
                got = Some(f);
                break;
            }
        }
        if got.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let assembled = got.expect("client must receive a frame");
    assert_eq!(assembled.frame_id, encoded.frame_id);

    // Decode and compare pixels.
    let mut dec = FakeDecoder::new();
    dec.configure(&DecoderConfig::new(Codec::H264, 32, 24, 60))
        .unwrap();
    let decoded = dec
        .decode(&assembled.data, assembled.pts_us)
        .unwrap()
        .unwrap();
    let orig = frame.surface.as_cpu().unwrap().planes[0].data.clone();
    let got_px = decoded.surface.as_cpu().unwrap().planes[0].data.clone();
    // Transport reassembly trims trailing zeros; compare prefix.
    let n = orig.len().min(got_px.len());
    assert_eq!(&orig[..n], &got_px[..n]);

    host.shutdown();
    client.shutdown();
}

#[test]
fn loopback_pair_carries_bytes() {
    let (a, b) = sr_testkit::netsim::loopback_pair(4);
    a.send(b"hello").unwrap();
    let got = b.recv_timeout(Duration::from_millis(10)).unwrap().unwrap();
    assert_eq!(got, b"hello");
    let _ = ImpairmentConfig::default();
}

#[test]
fn impaired_transport_delivers_frame() {
    use sr_testkit::netsim::{ImpairmentConfig, NetsimSocket};
    use sr_transport::DatagramSocket;
    use std::io;
    use std::sync::Arc;

    struct ImpairedSock {
        sock: NetsimSocket,
        peer: SocketAddr,
    }
    impl DatagramSocket for ImpairedSock {
        fn send(&self, buf: &[u8]) -> io::Result<usize> {
            self.sock.send_to(buf, self.peer)
        }
        fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
            match self.sock.recv_timeout(buf, Duration::from_millis(20)) {
                Ok(Some((n, _))) => Ok(n),
                Ok(None) => Err(io::Error::new(io::ErrorKind::TimedOut, "timeout")),
                Err(e) => Err(e),
            }
        }
    }

    let imp = ImpairmentConfig {
        delay_ms: 5.0,
        jitter_ms: 2.0,
        ..Default::default()
    };
    let host_socket = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), imp.clone(), 1).unwrap();
    let client_socket = NetsimSocket::bind("127.0.0.1:0".parse().unwrap(), imp.clone(), 2).unwrap();
    let host_addr = host_socket.local_addr().unwrap();
    let client_addr = client_socket.local_addr().unwrap();

    let mut host = Transport::from_socket(
        Arc::new(ImpairedSock {
            sock: host_socket,
            peer: client_addr,
        }),
        TransportConfig::default(),
        Stages::default(),
        None,
    )
    .unwrap();
    let client = Transport::from_socket(
        Arc::new(ImpairedSock {
            sock: client_socket,
            peer: host_addr,
        }),
        TransportConfig::default(),
        Stages::default(),
        None,
    )
    .unwrap();

    let cfg = CaptureConfig {
        width: 16,
        height: 12,
        fps: 60,
        ..Default::default()
    };
    let clock = std::sync::Arc::new(ManualClock::new(0));
    let mut cap = FakeCapturer::new_manual(cfg.clone(), clock);
    cap.start(&cfg).unwrap();
    let frame = cap.next_frame(Duration::from_millis(1)).unwrap().unwrap();

    let mut enc = FakeEncoder::new();
    let mut ecfg = EncoderConfig::new(Codec::H264, 16, 12, 60, 1000);
    ecfg.pixel_format = PixelFormat::Bgra8;
    enc.configure(&ecfg).unwrap();
    let encoded = enc.encode(&frame, true).unwrap().unwrap();

    host.sender()
        .send_video_frame(
            0,
            encoded.frame_id,
            encoded.pts_us,
            encoded.keyframe,
            &encoded.data,
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got: Option<sr_transport::AssembledFrame> = None;
    while Instant::now() < deadline {
        for ev in client.poll_events() {
            if let TransportEvent::VideoFrame(f) = ev {
                got = Some(f);
                break;
            }
        }
        if got.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let assembled = got.expect("client must receive a frame under impairment");
    assert_eq!(assembled.frame_id, encoded.frame_id);

    host.shutdown();
    client.shutdown();
}
