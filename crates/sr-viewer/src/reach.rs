//! Whether a PC that does not answer is switched on at all.
//!
//! Every computer tells the others in its network which network card has its address,
//! whatever runs on it and whatever its firewall keeps out. macOS remembers that, and
//! asks again every few minutes for as long as anything is sent there.

use std::net::SocketAddr;

/// `None` if nobody knows: it is in another network, nobody has asked for a while, or
/// this is not a Mac.
pub fn is_on(host: SocketAddr) -> Option<bool> {
    #[cfg(target_os = "macos")]
    if let SocketAddr::V4(host) = host {
        let neighbours = macos::neighbours()?;
        let neighbour = neighbours.iter().find(|n| n.address == *host.ip())?;
        return neighbour.is_on();
    }
    let _ = host;
    None
}

/// What the system knows about somebody in the same network.
#[cfg(target_os = "macos")]
struct Neighbour {
    address: std::net::Ipv4Addr,
    /// Whether anybody has said that this is their address...
    found: bool,
    /// ...and how many seconds ago that was. `None` if it does not have to be asked.
    age_s: Option<i64>,
}

#[cfg(target_os = "macos")]
impl Neighbour {
    fn is_on(&self) -> Option<bool> {
        /// By then it would have been asked again.
        const FRESH_S: i64 = 200;
        if !self.found {
            return Some(false);
        }
        self.age_s.filter(|age| *age <= FRESH_S).map(|_| true)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::mem::size_of;
    use std::net::Ipv4Addr;
    use std::ptr::{null_mut, read_unaligned};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::Neighbour;

    /// The system's table, as `arp -an` shows it.
    pub fn neighbours() -> Option<Vec<Neighbour>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
        let kept = number(c"net.link.ether.inet.max_age")?;
        Some(parse(&table()?, now, kept))
    }

    fn number(name: &std::ffi::CStr) -> Option<i64> {
        let (mut value, mut size) = (0 as libc::c_int, size_of::<libc::c_int>());
        // SAFETY: `value` has room for `size` bytes.
        let done = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &mut size,
                null_mut(),
                0,
            )
        };
        (done == 0).then_some(value.into())
    }

    fn table() -> Option<Vec<u8>> {
        let mut what = [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            libc::AF_INET,
            libc::NET_RT_FLAGS,
            libc::RTF_LLINFO,
        ];
        let mut size = 0;
        let count = what.len() as libc::c_uint;
        // SAFETY: asks for the size only.
        if unsafe {
            libc::sysctl(
                what.as_mut_ptr(),
                count,
                null_mut(),
                &mut size,
                null_mut(),
                0,
            )
        } != 0
        {
            return None;
        }
        // It may grow in between.
        let mut table = vec![0u8; size + 4096];
        size = table.len();
        let place = table.as_mut_ptr().cast();
        // SAFETY: `table` has room for `size` bytes.
        if unsafe { libc::sysctl(what.as_mut_ptr(), count, place, &mut size, null_mut(), 0) } != 0 {
            return None;
        }
        table.truncate(size);
        Some(table)
    }

    /// Each entry is a header, an address, and a network card. `kept` seconds after
    /// it was last heard of, the system forgets it.
    fn parse(mut table: &[u8], now: i64, kept: i64) -> Vec<Neighbour> {
        const HEAD: usize = size_of::<libc::rt_msghdr>();
        let mut found = Vec::new();
        while table.len() >= HEAD {
            // SAFETY: there are as many bytes, and any will do.
            let head = unsafe { read_unaligned(table.as_ptr().cast::<libc::rt_msghdr>()) };
            let long = usize::from(head.rtm_msglen);
            if long < HEAD || long > table.len() {
                break;
            }
            let (entry, rest) = table.split_at(long);
            table = rest;
            // An address begins with its length and takes up a multiple of four bytes.
            let address = &entry[HEAD..];
            let end = address
                .first()
                .map_or(0, |&n| usize::from(n).next_multiple_of(4));
            let (Some(ip), Some(card)) = (address.get(4..8), address.get(end..)) else {
                continue;
            };
            let until = i64::from(head.rtm_rmx.rmx_expire);
            found.push(Neighbour {
                address: Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]),
                // How long the card's own address is.
                found: card.get(6).is_some_and(|&n| n > 0),
                age_s: (until > 0).then_some(now - (until - kept)),
            });
        }
        found
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn entry(last: u8, card: u8, until: i32) -> Vec<u8> {
            let mut address = vec![16, 2, 0, 0, 10, 0, 0, last];
            address.resize(16, 0);
            let mut link = vec![20, 18, 4, 0, 6, 0, card, 0];
            link.resize(20, 0);
            let mut entry = vec![0; size_of::<libc::rt_msghdr>()];
            let long = (entry.len() + address.len() + link.len()) as u16;
            entry[..2].copy_from_slice(&long.to_ne_bytes());
            let at = std::mem::offset_of!(libc::rt_msghdr, rtm_rmx)
                + std::mem::offset_of!(libc::rt_metrics, rmx_expire);
            entry[at..at + 4].copy_from_slice(&until.to_ne_bytes());
            [entry, address, link].concat()
        }

        #[test]
        fn the_age_of_an_entry_says_whether_the_pc_is_on() {
            let (now, kept) = (1_000_000, 1200);
            let table = [
                entry(1, 6, 1_001_170), // heard of half a minute ago
                entry(2, 6, 1_000_100), // 1100 seconds ago
                entry(3, 0, 1_000_010), // asked for in vain
                entry(4, 6, 0),         // this Mac
            ];
            let found = parse(&table.concat(), now, kept);
            let is_on: Vec<_> = found
                .iter()
                .map(|n| (n.address.octets()[3], n.is_on()))
                .collect();
            assert_eq!(
                is_on,
                [(1, Some(true)), (2, None), (3, Some(false)), (4, None)]
            );
            // Half an entry is none.
            let all = table.concat();
            assert_eq!(parse(&all[..all.len() - 1], now, kept).len(), 3);
        }

        #[test]
        fn the_system_has_such_a_table() {
            assert!(neighbours().is_some());
        }
    }
}
