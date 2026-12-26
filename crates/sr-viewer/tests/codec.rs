//! A device cannot show the format that it was to show, or its user wants another one.

use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sr_core::{Codec, Error, Resolution, Result};
use sr_proto::control::ControlMessage;
use sr_transport::{DatagramSocket, Stages, Transport, TransportConfig, TransportEvent};
use sr_viewer::{Knock, Media, Session};

/// The host's end: whoever sends something first is the client.
struct Door(UdpSocket);

impl DatagramSocket for Door {
    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.peer_addr().and_then(|_| self.0.send(buf))
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let (n, from) = self.0.recv_from(buf)?;
        self.0.connect(from)?;
        Ok(n)
    }
}

/// Sends the format it was asked for last. Returns all of them, and how often a keyframe
/// was wanted.
fn host(socket: UdpSocket, stop: &AtomicBool) -> (Vec<Codec>, u32) {
    socket
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let (config, stages) = (TransportConfig::default(), Stages::with_bitrate(20_000));
    let mut transport =
        Transport::from_socket(Arc::new(Door(socket)), config, stages, None).unwrap();
    let (mut asked, mut wanted, mut keyframe, mut number) = (Vec::new(), 0, true, 0);
    while !stop.load(Ordering::Relaxed) {
        for event in transport.wait_events(Duration::from_millis(5)) {
            let TransportEvent::Control(data) = event else {
                continue;
            };
            match ControlMessage::decode(&data) {
                Ok(ControlMessage::StreamStart(wish)) => {
                    asked.push([Codec::H264, Codec::Hevc, Codec::Av1][usize::from(wish.codec)]);
                    keyframe = true;
                }
                Ok(ControlMessage::KeyframeRequest { .. } | ControlMessage::FrameLost { .. }) => {
                    wanted += 1;
                    keyframe = true;
                }
                _ => {}
            }
        }
        let Some(codec) = asked.last() else { continue };
        let first: &[u8] = match (codec, keyframe) {
            (Codec::H264, true) => &[0, 0, 0, 1, 0x67, 0x64],
            (Codec::H264, false) => &[0, 0, 0, 1, 0x41, 0x9A],
            (Codec::Hevc, true) => &[0, 0, 0, 1, 0x40, 1],
            (Codec::Hevc, false) => &[0, 0, 0, 1, 2, 1],
            (Codec::Av1, true) => &[0x0A, 0x0F],
            (Codec::Av1, false) => &[0x32, 0x7F],
        };
        let data = [first, &[7; 200]].concat();
        let now = transport.now_us();
        transport
            .sender()
            .send_video_frame(0, number, now, keyframe, &data)
            .unwrap();
        (number, keyframe) = (number + 1, false);
        std::thread::sleep(Duration::from_millis(5));
    }
    (asked, wanted)
}

/// Shows what is not `beyond` it. It only notices when it tries.
struct Screen {
    beyond: &'static [Codec],
    started: Arc<Mutex<Vec<Codec>>>,
    tried: u32,
    pictures: Arc<AtomicU64>,
}

impl Media for Screen {
    fn start(&mut self, codec: Codec) -> Result<()> {
        self.started.lock().unwrap().push(codec);
        Ok(())
    }

    fn video(&mut self, _: &[u8], _: u64, _: bool) -> Result<Option<Resolution>> {
        if self
            .started
            .lock()
            .unwrap()
            .last()
            .is_some_and(|c| self.beyond.contains(c))
        {
            self.tried += 1;
            return Err(Error::unsupported(
                "there is a decoder, but it does not work",
            ));
        }
        self.pictures.fetch_add(1, Ordering::Relaxed);
        Ok(Some(Resolution::new(160, 120)))
    }
}

/// Watches the host with a screen like that, does `then` after some pictures and waits for
/// so many `formats`. Returns those that were started, those that the host was asked for,
/// how often the screen tried in vain and how many keyframes were wanted.
fn watch(
    codec: Codec,
    beyond: &'static [Codec],
    formats: usize,
    then: impl FnOnce(&sr_viewer::Remote),
) -> (Vec<Codec>, Vec<Codec>, u32, u32) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pc = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || host(socket, &stop))
    };
    let session = Session::connect(address, codec, None, Knock::default()).unwrap();
    let remote = session.remote();
    let mut screen = Screen {
        beyond,
        started: Arc::default(),
        tried: 0,
        pictures: Arc::default(),
    };
    let (started, pictures) = (Arc::clone(&screen.started), Arc::clone(&screen.pictures));
    let over = Arc::new(AtomicBool::new(false));
    let client = {
        let over = Arc::clone(&over);
        std::thread::spawn(move || (session.run(None, &over, None, &mut screen), screen.tried))
    };
    let see = |formats: usize| {
        let start = Instant::now();
        while started.lock().unwrap().len() < formats {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{:?}",
                started.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let goal = pictures.load(Ordering::Relaxed) + 20;
        while pictures.load(Ordering::Relaxed) < goal {
            assert!(start.elapsed() < Duration::from_secs(5), "no pictures");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    see(1);
    then(&remote);
    see(formats);
    assert_eq!(remote.health().refused, beyond.last().copied());
    over.store(true, Ordering::Relaxed);
    let (summary, tried) = client.join().unwrap();
    assert_eq!(summary.unwrap().decode_errors, 0);
    stop.store(true, Ordering::Relaxed);
    let (asked, wanted) = pc.join().unwrap();
    let started = started.lock().unwrap().clone();
    (started, asked, tried, wanted)
}

#[test]
fn what_cannot_be_shown_comes_in_a_simpler_format() {
    let (started, asked, tried, wanted) = watch(Codec::Av1, &[Codec::Av1], 2, |_| ());
    assert_eq!(started, [Codec::Av1, Codec::Hevc]);
    assert_eq!(asked, [Codec::Av1, Codec::Hevc]);
    assert_eq!(tried, 1, "what comes until the host knows is left alone");
    assert!(wanted <= 2, "{wanted} keyframes wanted");
}

#[test]
fn the_simplest_one_is_h264() {
    let (started, asked, tried, _) = watch(Codec::Av1, &[Codec::Av1, Codec::Hevc], 3, |_| ());
    assert_eq!(started, [Codec::Av1, Codec::Hevc, Codec::H264]);
    assert_eq!(asked, started);
    assert_eq!(tried, 2);
}

#[test]
fn the_user_may_change_the_format() {
    let (started, asked, tried, _) = watch(Codec::H264, &[], 2, |remote| {
        // Nothing new, so nothing happens.
        remote.set_codec(Codec::H264);
        remote.set_codec(Codec::Hevc);
    });
    assert_eq!(started, [Codec::H264, Codec::Hevc]);
    assert_eq!(asked, [Codec::H264, Codec::Hevc]);
    assert_eq!(tried, 0);
}
