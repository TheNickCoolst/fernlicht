//! mDNS discovery, pairing UX and host config UI for SuperRemote.
//!
//! Modules:
//! * [`dns`] — hand-rolled DNS wire format for mDNS.
//! * [`mdns`] — `_superremote._udp.local` advertiser and browser.
//! * [`config`] — host settings file.
//! * [`json`] — tiny JSON writer for the web UI.
//! * `webui` module (feature `webui`): loopback-only HTTP config UI.
//! * `pairing` module (feature `pairing`): PIN UX on top of `sr-crypto`.

pub mod config;
/// DNS wire encode/decode helpers.
pub mod dns;
/// Error type and result alias.
pub mod error;
/// Tiny JSON writer/parser.
pub mod json;
/// mDNS advertiser and browser.
pub mod mdns;

#[cfg(feature = "pairing")]
/// Pairing UX helpers.
pub mod pairing;
#[cfg(feature = "webui")]
/// Loopback web UI.
pub mod webui;

pub use error::{DiscoveryError, Result};

/// DNS-SD service type of SuperRemote.
/// mDNS service type for SuperRemote.
///
/// # Examples
///
/// ```rust
/// use sr_discovery::SERVICE_TYPE;
/// assert!(SERVICE_TYPE.starts_with("_superremote"));
/// ```
pub const SERVICE_TYPE: &str = "_superremote._udp.local";
/// DNS-SD service type enumeration name.
pub const SERVICE_ENUM: &str = "_services._dns-sd._udp.local";
/// mDNS UDP port.
pub const MDNS_PORT: u16 = 5353;
/// Default mDNS IPv4 multicast group.
pub const MDNS_GROUP_V4: [u8; 4] = [224, 0, 0, 251];
/// mDNS IPv6 multicast group string.
pub const MDNS_GROUP_V6: &str = "ff02::fb";
/// Protocol version advertised in TXT records and the web UI status.
pub const PROTOCOL_VERSION: &str = "1";
/// TXT record TTL for host records (seconds).
pub const TTL_HOST: u32 = 120;
/// TXT record TTL for shared records (PTR/TXT, seconds).
pub const TTL_OTHER: u32 = 4500;
/// Maximum mDNS packet size.
pub const MAX_PACKET: usize = 9000;

/// Pairing status reported by the host and the web UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingStatus {
    Idle,
    Waiting { pin: String, expires_in_secs: u64 },
    Paired { name: String },
    Failed { reason: String },
    Expired,
}
