//! Find hosts on the local network and see which known ones answer.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 47989;

/// A host that has answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub at: SocketAddr,
    pub name: String,
    /// Another client is connected to it.
    pub busy: bool,
}

/// Where to shout: everyone, and everyone in this machine's /24.
pub fn broadcast_targets() -> Vec<SocketAddr> {
    let mut targets = vec![SocketAddr::from((Ipv4Addr::BROADCAST, DEFAULT_PORT))];
    // Connecting a UDP socket only picks the route; nothing is sent.
    let lan = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:9")?;
            s.local_addr()
        })
        .ok();
    if let Some(SocketAddr::V4(local)) = lan {
        let [a, b, c, _] = local.ip().octets();
        targets.push(SocketAddr::from(([a, b, c, 255], DEFAULT_PORT)));
    }
    targets
}

/// Probe `targets` and collect everyone who answers within `wait`.
pub fn scan(targets: &[SocketAddr], wait: Duration) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return found;
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(50)));
    for target in targets {
        // A route may be missing (no Wi-Fi); the other targets still count.
        let _ = sock.send_to(&sr_crypto::PROBE_DATAGRAM, target);
    }
    let start = Instant::now();
    let mut buf = [0u8; 128];
    while start.elapsed() < wait {
        let Ok((n, at)) = sock.recv_from(&mut buf) else {
            continue;
        };
        if let Some(sr_crypto::Here { name, busy }) = sr_crypto::parse_probe_reply(&buf[..n]) {
            if !found.iter().any(|f| f.at == at) {
                found.push(Found { at, name, busy });
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_answers_is_found_once() {
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = host.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (n, peer) = host.recv_from(&mut buf).unwrap();
            assert!(sr_crypto::is_probe(&buf[..n]));
            let reply = sr_crypto::probe_reply("PC", true);
            host.send_to(&reply, peer).unwrap();
            host.send_to(&reply, peer).unwrap();
        });
        let found = scan(&[addr], Duration::from_millis(300));
        thread.join().unwrap();
        assert_eq!(
            found,
            [Found {
                at: addr,
                name: "PC".to_string(),
                busy: true
            }]
        );
    }
}
