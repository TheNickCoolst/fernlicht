//! Finds the ways to a host, and the quickest of them.
//!
//! With a VPN into the home network switched on, macOS sends everything for
//! that network through the tunnel, even at home with the PC on the same
//! cable. Wi-Fi next to a cable is no better.

#[cfg(any(target_os = "macos", test))]
use std::net::Ipv4Addr;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use sr_transport::Way;

use crate::fine;

/// The way that the system would take.
pub fn usual(host: SocketAddr) -> Way {
    Way {
        name: "usual way".to_string(),
        interface: None,
        peer: host,
    }
}

/// All ways to `host` at the moment, the usual one last.
pub fn ways(host: SocketAddr) -> Vec<Way> {
    let mut ways = near(host);
    ways.push(usual(host));
    ways
}

/// The ways over the networks that this device shares with `host`.
#[cfg(target_os = "macos")]
fn near(host: SocketAddr) -> Vec<Way> {
    let SocketAddr::V4(v4) = host else {
        return Vec::new();
    };
    let near = macos::interfaces(*v4.ip()).into_iter();
    near.map(|i| Way {
        name: i.name,
        interface: Some(i.index),
        peer: host,
    })
    .collect()
}

/// Only macOS says which networks those are.
#[cfg(not(target_os = "macos"))]
fn near(_: SocketAddr) -> Vec<Way> {
    Vec::new()
}

/// The best way to `host`, and whether it is as quick as a cable. If there is
/// more than one, this takes about a quarter of a second; if not, nobody knows.
///
/// Anybody could answer there, so only the handshake tells whether it is the
/// host.
pub fn quickest(host: SocketAddr) -> (Way, bool) {
    let ways = ways(host);
    if ways.len() < 2 {
        return (usual(host), false);
    }
    let times = measure(&ways);
    let Some(best) = pick(&times) else {
        log::debug!("no answer on any way to the host");
        return (usual(host), false);
    };
    let quick = fine::is_quick(&times[best]);
    for (i, (way, time)) in ways.iter().zip(&times).enumerate() {
        let mark = if best == i { " (taken)" } else { "" };
        log::info!("way to the host: {} {time:?}{mark}", way.name);
    }
    (
        ways.into_iter().nth(best).unwrap_or_else(|| usual(host)),
        quick,
    )
}

/// Questions per way.
const ROUNDS: usize = 11;
/// Time between them, which is also how long each answer may take.
const ROUND: Duration = Duration::from_millis(25);

/// Ask the host on every way a few times and see how long it takes.
fn measure(ways: &[Way]) -> Vec<Vec<Option<u32>>> {
    std::thread::scope(|scope| {
        let ask = |way| scope.spawn(move || ask(way).unwrap_or_default());
        let threads: Vec<_> = ways.iter().map(ask).collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap_or_default())
            .collect()
    })
}

fn ask(way: &Way) -> std::io::Result<Vec<Option<u32>>> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    sr_transport::bind_to_interface(&socket, way.interface)?;
    socket.connect(way.peer)?;
    let mut times = Vec::new();
    let mut buf = [0u8; 128];
    for _ in 0..ROUNDS {
        let asked = Instant::now();
        // The next one may get through.
        let _ = socket.send(&sr_crypto::PROBE_DATAGRAM);
        let mut time = None;
        while let Some(left) = ROUND.checked_sub(asked.elapsed()).filter(|d| !d.is_zero()) {
            socket.set_read_timeout(Some(left))?;
            let answer = socket.recv(&mut buf).ok().map(|n| &buf[..n]);
            if time.is_none() && answer.is_some_and(|a| sr_crypto::parse_probe_reply(a).is_some()) {
                time = Some(asked.elapsed().as_micros() as u32);
            }
        }
        times.push(time);
    }
    Ok(times)
}

/// The way that was the quickest most often. All of them are asked at the same
/// moment, so a host that is slow to answer is slow on each. Entries hold the
/// answers in microseconds, `None` for those that never came.
fn pick(times: &[Vec<Option<u32>>]) -> Option<usize> {
    let rounds = times.iter().map(Vec::len).max()?;
    let mut wins = vec![0; times.len()];
    for round in 0..rounds {
        let answers = times.iter().enumerate();
        let answers = answers.filter_map(|(i, way)| Some((way.get(round).copied()??, i)));
        if let Some((_, i)) = answers.min() {
            wins[i] += 1;
        }
    }
    // The first of equals: the usual way comes last.
    let most = wins.iter().copied().max().filter(|&m| m > 0)?;
    wins.iter().position(|&w| w == most)
}

/// Whether two addresses are in the same network.
#[cfg(any(target_os = "macos", test))]
fn same_network(a: Ipv4Addr, b: Ipv4Addr, mask: Ipv4Addr) -> bool {
    let mask = u32::from(mask);
    mask != 0 && u32::from(a) & mask == u32::from(b) & mask
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{same_network, Ipv4Addr};
    use std::ffi::CStr;
    use std::num::NonZeroU32;

    pub struct Interface {
        pub index: NonZeroU32,
        pub name: String,
    }

    /// Network cards, not tunnels, with an address in the network of `host`.
    pub fn interfaces(host: Ipv4Addr) -> Vec<Interface> {
        let mut found: Vec<Interface> = Vec::new();
        let mut list = std::ptr::null_mut();
        // SAFETY: `list` receives a linked list that is freed below.
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return found;
        }
        let mut next = list;
        // SAFETY: every entry is valid until `freeifaddrs`.
        while let Some(entry) = unsafe { next.as_ref() } {
            next = entry.ifa_next;
            let flags = entry.ifa_flags as i32;
            let tunnel = flags & (libc::IFF_POINTOPOINT | libc::IFF_LOOPBACK) != 0;
            if flags & libc::IFF_UP == 0 || tunnel {
                continue;
            }
            // SAFETY: both point to socket addresses or are null.
            let addresses = unsafe { (ipv4(entry.ifa_addr), ipv4(entry.ifa_netmask)) };
            let (Some(own), Some(mask)) = addresses else {
                continue;
            };
            // SAFETY: the name is NUL-terminated.
            let index = NonZeroU32::new(unsafe { libc::if_nametoindex(entry.ifa_name) });
            let Some(index) = index.filter(|_| same_network(own, host, mask)) else {
                continue;
            };
            if own != host && !found.iter().any(|i| i.index == index) {
                // SAFETY: as above.
                let name = unsafe { CStr::from_ptr(entry.ifa_name) };
                let name = name.to_string_lossy().into_owned();
                found.push(Interface { index, name });
            }
        }
        // SAFETY: from `getifaddrs`, freed once.
        unsafe { libc::freeifaddrs(list) };
        found
    }

    /// # Safety
    /// `address` must be null or point to a socket address.
    unsafe fn ipv4(address: *const libc::sockaddr) -> Option<Ipv4Addr> {
        // SAFETY: valid per the caller; the family says what it really is.
        // Netmasks may come with a family of zero, but then they are not needed.
        unsafe {
            if i32::from(address.as_ref()?.sa_family) != libc::AF_INET {
                return None;
            }
            let v4 = &*address.cast::<libc::sockaddr_in>();
            Some(Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_that_is_quickest_most_often_wins() {
        let ms = |times: &[u32]| times.iter().map(|&t| Some(t)).collect::<Vec<_>>();
        // As measured, while the PC was busy at first.
        let wifi = ms(&[12_092, 10_903, 14_652, 8_807, 6_287, 7_659]);
        let cable = ms(&[5_474, 6_792, 1_303, 4_335, 695, 693]);
        let tunnel = ms(&[4_969, 3_829, 2_770, 5_798, 2_591, 2_768]);
        assert_eq!(
            pick(&[wifi.clone(), cable.clone(), tunnel.clone()]),
            Some(1)
        );
        assert_eq!(pick(&[wifi.clone(), tunnel]), Some(1));

        let dead = vec![None; 6];
        assert_eq!(pick(&[dead.clone(), Vec::new(), wifi]), Some(2));
        assert_eq!(pick(&[dead, Vec::new()]), None);
        assert_eq!(pick(&[cable.clone(), cable]), Some(0));
    }

    #[test]
    fn networks_are_told_apart_by_their_mask() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let mask = ip("255.255.255.0");
        assert!(same_network(ip("192.168.1.154"), ip("192.168.1.189"), mask));
        assert!(!same_network(
            ip("192.168.2.154"),
            ip("192.168.1.189"),
            mask
        ));
        assert!(!same_network(
            ip("10.0.0.1"),
            ip("192.168.1.189"),
            ip("0.0.0.0")
        ));
    }

    #[test]
    fn this_machine_needs_no_way() {
        let here = "127.0.0.1:47989".parse().unwrap();
        assert_eq!(quickest(here), (usual(here), false));
    }
}
