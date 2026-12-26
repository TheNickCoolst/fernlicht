//! UDP socket setup and the `DatagramSocket` abstraction used by tests.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, SockRef, Socket, Type};
use sr_core::Result;

use crate::config::TransportConfig;
use crate::lane::Lane;

/// Minimal datagram endpoint. The real implementation wraps a connected UDP
/// socket; tests use in-memory lossy endpoints.
pub trait DatagramSocket: Send + Sync {
    /// Send one datagram to the configured peer.
    fn send(&self, buf: &[u8]) -> io::Result<usize>;
    /// Receive one datagram, blocking up to the configured read timeout.
    ///
    /// On timeout returns an error of kind `WouldBlock` or `TimedOut`. Zero means
    /// that something came in which is not for this session.
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize>;
    /// Local address, if the endpoint has one.
    fn local_addr(&self) -> Option<SocketAddr> {
        None
    }
    /// Send one datagram to where the last one came from. That may be another
    /// place than the one the peer is at.
    fn reply(&self, buf: &[u8]) -> io::Result<usize> {
        self.send(buf)
    }
    /// The last datagram received was sent by the peer after all the others, so
    /// it is there now.
    fn follow(&self) {}
}

struct UdpIo {
    sock: UdpSocket,
    local: SocketAddr,
}

impl DatagramSocket for UdpIo {
    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.sock.send(buf)
    }
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.sock.recv(buf)
    }
    fn local_addr(&self) -> Option<SocketAddr> {
        Some(self.local)
    }
}

/// Told where the peer has gone, see [`MovingPeer`].
pub type OnMove = Box<dyn Fn(SocketAddr) + Send + Sync>;

/// Is shown what comes in from anywhere else than the peer, and the socket to answer
/// it. Returns whether that is all there is to do about it, see [`MovingPeer::door`].
pub type OnStranger = Box<dyn Fn(&UdpSocket, &[u8], SocketAddr) -> bool + Send + Sync>;

/// A socket for a peer that may go on from another address in the middle of a
/// session, because its cable was pulled out and it is on Wi-Fi now.
///
/// It takes in what anybody sends, so it is only for sessions in which genuine
/// packets can be told from others.
pub struct MovingPeer {
    // Before the socket, which it needs.
    lane: Option<Lane>,
    sock: UdpSocket,
    /// Where the peer is, and where the last datagram came from.
    ends: Mutex<(SocketAddr, SocketAddr)>,
    moved: OnMove,
    door: Option<OnStranger>,
    /// When somebody else was at the door last.
    stranger: Mutex<Option<Instant>>,
}

/// For this long, the network may still come back with an answer to a stranger.
const STRANGER_GONE: Duration = Duration::from_secs(3);

impl MovingPeer {
    /// `sock` must not be connected. It needs a read timeout.
    pub fn new(sock: UdpSocket, peer: SocketAddr, moved: OnMove) -> MovingPeer {
        let (ends, stranger) = (Mutex::new((peer, peer)), Mutex::new(None));
        MovingPeer {
            lane: None,
            sock,
            ends,
            moved,
            door: None,
            stranger,
        }
    }

    /// Keep the peer on this lane wherever it goes. It has to be one for `sock`.
    pub fn lane(mut self, lane: Lane) -> MovingPeer {
        self.lane = Some(lane);
        self
    }

    /// Have somebody talk to those who are not the peer. What `door` has not dealt
    /// with may still be from the peer, at another place.
    pub fn door(mut self, door: OnStranger) -> MovingPeer {
        self.door = Some(door);
        self
    }

    fn ends(&self) -> MutexGuard<'_, (SocketAddr, SocketAddr)> {
        self.ends.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stranger(&self) -> MutexGuard<'_, Option<Instant>> {
        self.stranger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn had_stranger(&self) -> bool {
        self.stranger()
            .is_some_and(|at| at.elapsed() < STRANGER_GONE)
    }
}

impl DatagramSocket for MovingPeer {
    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        let to = self.ends().0;
        self.sock.send_to(buf, to)
    }
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let (n, from) = match self.sock.recv_from(buf) {
            Ok(received) => received,
            // Windows: somebody is no longer there, but not who. It need not be the peer.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset && self.had_stranger() => {
                return Ok(0);
            }
            Err(e) => return Err(e),
        };
        let peer = self.ends().0;
        if from != peer
            && self
                .door
                .as_ref()
                .is_some_and(|door| door(&self.sock, &buf[..n], from))
        {
            *self.stranger() = Some(Instant::now());
            return Ok(0);
        }
        self.ends().1 = from;
        Ok(n)
    }
    fn local_addr(&self) -> Option<SocketAddr> {
        self.sock.local_addr().ok()
    }
    fn reply(&self, buf: &[u8]) -> io::Result<usize> {
        let to = self.ends().1;
        self.sock.send_to(buf, to)
    }
    fn follow(&self) {
        let to = {
            let mut ends = self.ends();
            if ends.0 == ends.1 {
                return;
            }
            ends.0 = ends.1;
            ends.0
        };
        if let Some(lane) = &self.lane {
            let _ = lane.follow(to);
        }
        (self.moved)(to);
    }
}

/// Bind a UDP socket to `local`, connect it to `peer`, and apply buffer sizes,
/// DSCP marking, do-not-fragment and the read timeout.
pub fn bind_udp(
    local: SocketAddr,
    peer: SocketAddr,
    cfg: &TransportConfig,
) -> Result<Arc<dyn DatagramSocket>> {
    bind_udp_on(local, peer, cfg, None)
}

/// Send and receive IPv4 through this network interface only, whatever the
/// routing table says. `None` changes nothing. macOS only.
pub fn bind_to_interface(socket: &UdpSocket, interface: Option<NonZeroU32>) -> io::Result<()> {
    set_interface(&SockRef::from(socket), interface)
}

fn set_interface(socket: &Socket, interface: Option<NonZeroU32>) -> io::Result<()> {
    match interface {
        None => Ok(()),
        #[cfg(target_os = "macos")]
        some => socket.bind_device_by_index_v4(some),
        #[cfg(not(target_os = "macos"))]
        Some(_) => {
            let _ = socket;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// Like [`bind_udp`], but through one network interface, see
/// [`bind_to_interface`].
pub fn bind_udp_on(
    local: SocketAddr,
    peer: SocketAddr,
    cfg: &TransportConfig,
    interface: Option<NonZeroU32>,
) -> Result<Arc<dyn DatagramSocket>> {
    let sock = open_udp(local, peer, cfg, interface)?;
    let local = sock.local_addr().unwrap_or(local);
    Ok(Arc::new(UdpIo { sock, local }))
}

pub(crate) fn open_udp(
    local: SocketAddr,
    peer: SocketAddr,
    cfg: &TransportConfig,
    interface: Option<NonZeroU32>,
) -> Result<UdpSocket> {
    if local.is_ipv4() != peer.is_ipv4() {
        return Err(sr_core::Error::invalid_argument(
            "local and peer address families differ",
        ));
    }
    let domain = if local.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = socket.set_recv_buffer_size(cfg.recv_buf_bytes);
    let _ = socket.set_send_buffer_size(cfg.send_buf_bytes);
    let _ = mark(&socket, cfg.tos);
    socket.set_read_timeout(Some(Duration::from_millis(cfg.recv_timeout_ms)))?;
    set_interface(&socket, interface)?;
    socket.bind(&local.into())?;
    socket.connect(&peer.into())?;
    set_dont_fragment(&socket);
    Ok(socket.into())
}

/// Mark everything this socket sends, see [`Lane`]. Zero leaves it alone. On Windows, this
/// has no effect.
pub(crate) fn mark(socket: &Socket, tos: u8) -> io::Result<()> {
    if tos == 0 {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    set_service_type(socket);
    socket.set_tos(tos.into())
}

/// What the packets are about. Wi-Fi goes by that on a Mac, not by the TOS byte.
#[cfg(target_os = "macos")]
fn set_service_type(socket: &Socket) {
    use std::os::unix::io::AsRawFd;
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    /// "Responsive multimedia, low delay tolerant", such as screen sharing.
    const NET_SERVICE_TYPE_RV: libc::c_int = 5;
    let val = NET_SERVICE_TYPE_RV;
    // SAFETY: valid fd, valid option value pointer and length.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            SO_NET_SERVICE_TYPE,
            &val as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(target_os = "linux")]
fn set_dont_fragment(socket: &Socket) {
    use std::os::unix::io::AsRawFd;
    // IP_MTU_DISCOVER = 10, IP_PMTUDISC_DO = 2 on Linux.
    const IP_MTU_DISCOVER: libc::c_int = 10;
    const IP_PMTUDISC_DO: libc::c_int = 2;
    let val: libc::c_int = IP_PMTUDISC_DO;
    // SAFETY: valid fd, valid option value pointer and length.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            IP_MTU_DISCOVER,
            &val as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(target_os = "macos")]
fn set_dont_fragment(socket: &Socket) {
    use std::os::unix::io::AsRawFd;
    // IP_DONTFRAG = 28 on macOS.
    const IP_DONTFRAG: libc::c_int = 28;
    let val: libc::c_int = 1;
    // SAFETY: valid fd, valid option value pointer and length.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            IP_DONTFRAG,
            &val as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn set_dont_fragment(_socket: &Socket) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_mismatch_rejected() {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let peer: SocketAddr = "[::1]:9".parse().unwrap();
        let cfg = TransportConfig::default();
        assert!(bind_udp(local, peer, &cfg).is_err());
    }

    #[test]
    fn bind_localhost_works() {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let cfg = TransportConfig::default();
        let sock = bind_udp(local, peer, &cfg).unwrap();
        assert!(sock.local_addr().is_some());
        // send to closed port may fail or succeed; just exercise
        let _ = sock.send(b"hi");
    }

    #[cfg(unix)]
    #[test]
    fn packets_on_the_lane_are_marked() {
        let (host, client) = (
            UdpSocket::bind("127.0.0.1:0"),
            UdpSocket::bind("127.0.0.1:0"),
        );
        let (host, client) = (host.unwrap(), client.unwrap());
        let peer = client.local_addr().unwrap();
        let tos = |socket: &UdpSocket| SockRef::from(socket).tos().unwrap();
        assert_eq!(tos(&host), 0);
        Lane::prepare();
        let lane = Lane::open(&host, peer, 46 << 2).unwrap();
        let socket = MovingPeer::new(host, peer, Box::new(|_| {})).lane(lane);
        assert_eq!(tos(&socket.sock), 46 << 2);
        socket.send(b"picture").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(client.recv(&mut [0; 16]).unwrap(), 7);
    }

    #[test]
    fn a_stranger_at_the_door_does_not_get_in_the_way() {
        let bind = || {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            (socket.local_addr().unwrap(), socket)
        };
        let ((at, host), (peer, client), (_, other)) = (bind(), bind(), bind());
        let knock = |socket: &UdpSocket, data: &[u8], from| {
            data == b"knock" && socket.send_to(b"busy", from).is_ok()
        };
        let socket = MovingPeer::new(host, peer, Box::new(|_| {})).door(Box::new(knock));
        let mut buf = [0u8; 16];
        other.send_to(b"knock", at).unwrap();
        assert_eq!(socket.recv(&mut buf).unwrap(), 0);
        assert_eq!(other.recv(&mut buf).unwrap(), 4);
        // What it does not know may be from the peer, on another way.
        other.send_to(b"packet", at).unwrap();
        assert_eq!(socket.recv(&mut buf).unwrap(), 6);
        socket.reply(b"here").unwrap();
        assert_eq!(other.recv(&mut buf).unwrap(), 4);
        // The peer itself does not have to knock.
        client.send_to(b"knock", at).unwrap();
        assert_eq!(socket.recv(&mut buf).unwrap(), 5);
        socket.send(b"stream").unwrap();
        assert_eq!(client.recv(&mut buf).unwrap(), 6);
    }

    #[test]
    fn default_local_addr_none_for_trait() {
        struct S;
        impl DatagramSocket for S {
            fn send(&self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn recv(&self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "x"))
            }
        }
        let s = S;
        assert!(s.local_addr().is_none());
    }
}
