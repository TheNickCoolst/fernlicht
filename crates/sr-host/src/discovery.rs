//! mDNS discovery responder wiring (`sr-discovery`).
//!
//! While the host is idle it advertises `_superremote._udp.local` with its
//! name, stream port, codec list and device fingerprint so clients can find
//! it without typing an address. The advertiser runs its own event loop
//! thread; dropping the [`Advertiser`] stops it and sends a goodbye.

use std::net::{IpAddr, SocketAddr, UdpSocket};

use sr_discovery::mdns::{AdvertiseInfo, Advertiser, MdnsConfig};

use crate::config::Config;

/// Advertised addresses for a listen address. A specific address is
/// advertised as-is; an unspecified one (`0.0.0.0` / `::`) resolves the
/// outbound local address (no packet is sent) with a loopback fallback.
pub fn advertised_addresses(listen: SocketAddr) -> Vec<IpAddr> {
    if !listen.ip().is_unspecified() {
        return vec![listen.ip()];
    }
    let fallback = if listen.is_ipv6() {
        IpAddr::from([0u16, 0, 0, 0, 0, 0, 0, 1])
    } else {
        IpAddr::from([127, 0, 0, 1])
    };
    let target = if listen.is_ipv6() {
        "[2001:db8::1]:9"
    } else {
        "192.0.2.1:9"
    };
    match UdpSocket::bind(if listen.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })
    .and_then(|s| {
        s.connect(target)?;
        s.local_addr()
    }) {
        Ok(addr) if !addr.ip().is_unspecified() => vec![addr.ip()],
        _ => vec![fallback],
    }
}

/// Build the mDNS advertisement for the host config.
pub fn advertise_info(config: &Config, fingerprint: &str) -> Option<AdvertiseInfo> {
    let listen: SocketAddr = config.listen.parse().ok()?;
    Some(AdvertiseInfo::from_settings(
        config.host_name.clone(),
        listen.port(),
        fingerprint.to_string(),
        vec![config.codec],
        true,
        advertised_addresses(listen),
    ))
}

/// Device fingerprint for the TXT record. The identity lives in `sr-crypto`,
/// which is wired together with the pairing/handshake session; until then the
/// field is empty and clients pair by PIN.
pub fn host_fingerprint() -> String {
    String::new()
}

/// Start the mDNS advertiser with the default multicast config. Returns
/// `None` when discovery is disabled or the socket cannot be opened (for
/// example port 5353 is in use); the host still runs without discovery.
pub fn start_advertiser(config: &Config) -> Option<Advertiser> {
    if !config.discovery {
        return None;
    }
    let info = advertise_info(config, &host_fingerprint())?;
    match Advertiser::start(info, MdnsConfig::default()) {
        Ok(adv) => {
            log::info!(
                "advertising _superremote._udp.local as '{}'",
                config.host_name
            );
            Some(adv)
        }
        Err(e) => {
            log::warn!("discovery disabled: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::Codec;

    #[test]
    fn specific_listen_address_is_advertised_as_is() {
        let listen: SocketAddr = "10.0.0.5:47989".parse().unwrap();
        assert_eq!(
            advertised_addresses(listen),
            vec![IpAddr::from([10, 0, 0, 5])]
        );
    }

    #[test]
    fn unspecified_listen_address_yields_at_least_one_address() {
        for s in ["0.0.0.0:47989", "[::]:47989"] {
            let addrs = advertised_addresses(s.parse().unwrap());
            assert_eq!(addrs.len(), 1);
            assert!(!addrs[0].is_unspecified());
        }
    }

    #[test]
    fn advertise_info_carries_config_fields() {
        let cfg = Config {
            listen: "127.0.0.1:5000".into(),
            host_name: "Test Host".into(),
            codec: Codec::Hevc,
            ..Config::default()
        };
        let info = advertise_info(&cfg, "AB:CD").unwrap();
        assert_eq!(info.instance, "Test Host");
        assert_eq!(info.host_name, "Test Host.local");
        assert_eq!(info.port, 5000);
        assert_eq!(info.fingerprint, "AB:CD");
        assert_eq!(info.codecs, vec![Codec::Hevc]);
        assert!(info.pairing_required);
        assert_eq!(info.addresses, vec![IpAddr::from([127, 0, 0, 1])]);
    }

    #[test]
    fn invalid_listen_yields_no_advertise_info() {
        let cfg = Config {
            listen: "not an address".into(),
            ..Config::default()
        };
        assert!(advertise_info(&cfg, "").is_none());
    }

    #[test]
    fn ipv6_specific_and_unspecified_addresses() {
        let v6: SocketAddr = "[fe80::1]:47989".parse().unwrap();
        assert_eq!(
            advertised_addresses(v6),
            vec!["fe80::1".parse::<IpAddr>().unwrap()]
        );
        let any: SocketAddr = "[::]:47989".parse().unwrap();
        let addrs = advertised_addresses(any);
        assert_eq!(addrs.len(), 1);
        assert!(!addrs[0].is_unspecified());
    }

    #[test]
    fn fingerprint_is_empty_until_handshake_wiring() {
        assert_eq!(host_fingerprint(), "");
    }

    #[test]
    fn discovery_flag_disables_advertiser() {
        let cfg = Config {
            discovery: false,
            ..Config::default()
        };
        assert!(start_advertiser(&cfg).is_none());
    }
}
