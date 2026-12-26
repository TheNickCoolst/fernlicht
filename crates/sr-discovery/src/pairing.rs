//! Pairing UX helpers on top of `sr-crypto`'s SPAKE2 PAKE.

#![cfg(feature = "pairing")]

use crate::error::{DiscoveryError, Result};
use crate::PairingStatus;
use sr_crypto::{DeviceIdentity, PairedPeer, PairingInitiator, PairingResponder};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A 6-digit PIN code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinCode(String);

impl PinCode {
    /// Parse a 6-digit PIN from user input.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use sr_discovery::pairing::PinCode;
    /// let p = PinCode::new("123 456").unwrap();
    /// assert_eq!(p.as_str(), "123456");
    /// ```
    pub fn new(raw: &str) -> Result<Self> {
        let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() != 6 {
            return Err(DiscoveryError::InvalidArgument(
                "PIN must be 6 digits".into(),
            ));
        }
        Ok(PinCode(digits))
    }

    pub fn generate() -> Result<Self> {
        let mut digits = String::with_capacity(6);
        for _ in 0..6 {
            loop {
                let mut b = [0u8; 1];
                getrandom::fill(&mut b).map_err(|e| DiscoveryError::Platform(e.to_string()))?;
                if b[0] < 250 {
                    digits.push(char::from(b'0' + (b[0] % 10)));
                    break;
                }
            }
        }
        Ok(PinCode(digits))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn display(&self) -> String {
        format!("{} {}", &self.0[..3], &self.0[3..])
    }
}

impl std::fmt::Display for PinCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display())
    }
}

impl std::str::FromStr for PinCode {
    type Err = DiscoveryError;
    fn from_str(s: &str) -> Result<Self> {
        PinCode::new(s)
    }
}

/// PIN policy.
#[derive(Debug, Clone)]
pub struct PinPolicy {
    pub ttl: Duration,
    pub max_attempts: u32,
    pub digits: u8,
}

impl Default for PinPolicy {
    fn default() -> Self {
        PinPolicy {
            ttl: Duration::from_secs(120),
            max_attempts: 3,
            digits: 6,
        }
    }
}

/// Pairing state for client flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingState {
    EnterPin,
    AwaitHost,
    Confirm,
    Paired,
    Failed(String),
    Expired,
}

/// Host-side pairing session.
pub struct HostPairing {
    _host_name: String,
    pin: PinCode,
    _policy: PinPolicy,
    responder: PairingResponder,
    attempts_left: u32,
    expires_at: Instant,
    cancelled: bool,
    paired: Option<PairedPeer>,
}

impl HostPairing {
    pub fn with_pin(
        host_name: &str,
        identity: &DeviceIdentity,
        pin: &PinCode,
        policy: PinPolicy,
    ) -> Result<Self> {
        let responder = PairingResponder::start(pin.as_str(), host_name, identity)
            .map_err(|e| DiscoveryError::Other(e.to_string()))?;
        Ok(HostPairing {
            _host_name: host_name.to_string(),
            pin: pin.clone(),
            _policy: policy.clone(),
            responder,
            attempts_left: policy.max_attempts,
            expires_at: Instant::now() + policy.ttl,
            cancelled: false,
            paired: None,
        })
    }

    pub fn start(
        host_name: &str,
        identity: &DeviceIdentity,
        pin: &PinCode,
        policy: PinPolicy,
    ) -> Result<(Self, PinCode)> {
        let hp = Self::with_pin(host_name, identity, pin, policy)?;
        let p = hp.pin.clone();
        Ok((hp, p))
    }

    pub fn start_new(
        host_name: &str,
        identity: &DeviceIdentity,
        policy: PinPolicy,
    ) -> Result<(Self, PinCode)> {
        let pin = PinCode::generate()?;
        let hp = Self::with_pin(host_name, identity, &pin, policy)?;
        Ok((hp, pin))
    }

    pub fn pin(&self) -> &PinCode {
        &self.pin
    }

    pub fn pin_display(&self) -> String {
        self.pin.display()
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at || self.cancelled
    }

    pub fn attempts_left(&self) -> u32 {
        self.attempts_left
    }

    pub fn handle_hello(&mut self, hello: &[u8]) -> Result<Vec<u8>> {
        if self.cancelled {
            return Err(DiscoveryError::InvalidState("cancelled".into()));
        }
        if Instant::now() >= self.expires_at {
            return Err(DiscoveryError::InvalidState("expired".into()));
        }
        if self.attempts_left == 0 {
            return Err(DiscoveryError::InvalidState("no attempts left".into()));
        }
        match self.responder.handle_hello(hello) {
            Ok(out) => Ok(out),
            Err(e) => {
                self.attempts_left = self.attempts_left.saturating_sub(1);
                Err(DiscoveryError::Other(e.to_string()))
            }
        }
    }

    pub fn finish(&mut self, client_confirm: &[u8]) -> Result<PairedPeer> {
        if self.cancelled {
            return Err(DiscoveryError::InvalidState("cancelled".into()));
        }
        if Instant::now() >= self.expires_at {
            return Err(DiscoveryError::InvalidState("expired".into()));
        }
        if self.attempts_left == 0 {
            return Err(DiscoveryError::InvalidState("no attempts left".into()));
        }
        match self.responder.finish(client_confirm) {
            Ok(peer) => {
                self.paired = Some(peer.clone());
                Ok(peer)
            }
            Err(e) => {
                self.attempts_left = self.attempts_left.saturating_sub(1);
                Err(DiscoveryError::Other(e.to_string()))
            }
        }
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn paired(&self) -> Option<&PairedPeer> {
        self.paired.as_ref()
    }
}

/// Client-side pairing flow.
pub struct ClientPairingFlow {
    initiator: PairingInitiator,
    state: PairingState,
    host_info: Option<PairedPeer>,
    _client_name: String,
}

impl ClientPairingFlow {
    pub fn start(
        pin_input: &str,
        client_name: &str,
        identity: &DeviceIdentity,
    ) -> Result<(Self, Vec<u8>)> {
        let pin = PinCode::new(pin_input)?;
        let (initiator, hello) = PairingInitiator::start(pin.as_str(), client_name, identity)
            .map_err(|e| DiscoveryError::Other(e.to_string()))?;
        let flow = ClientPairingFlow {
            initiator,
            state: PairingState::AwaitHost,
            host_info: None,
            _client_name: client_name.to_string(),
        };
        Ok((flow, hello))
    }

    pub fn on_host_message(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        if self.state != PairingState::AwaitHost && self.state != PairingState::EnterPin {
            // allow
        }
        match self.initiator.on_host_message(msg) {
            Ok((peer, confirm)) => {
                self.host_info = Some(peer);
                self.state = PairingState::Confirm;
                // send confirm; transition to Paired after finish called by caller? We'll set Paired on finish.
                Ok(confirm)
            }
            Err(e) => {
                self.state = PairingState::Failed(e.to_string());
                Err(DiscoveryError::Other(e.to_string()))
            }
        }
    }

    pub fn finish(&mut self, _host_confirm: &[u8]) -> Result<PairedPeer> {
        if let Some(peer) = self.host_info.clone() {
            self.state = PairingState::Paired;
            Ok(peer)
        } else {
            self.state = PairingState::Failed("no host info".into());
            Err(DiscoveryError::InvalidState("not paired".into()))
        }
    }

    pub fn state(&self) -> PairingState {
        self.state.clone()
    }

    pub fn host_info(&self) -> Option<&PairedPeer> {
        self.host_info.as_ref()
    }
}

pub fn render_pin_banner(pin: &PinCode, host_name: &str, ttl: Duration) -> String {
    format!(
        "Pairing PIN for {}: {} (expires in {}s)",
        host_name,
        pin.display(),
        ttl.as_secs()
    )
}

/// Thread-safe bridge for web UI / host CLI.
pub struct PairingBroker {
    host_name: String,
    identity: std::sync::Mutex<DeviceIdentity>,
    inner: Arc<Mutex<BrokerState>>,
}

struct BrokerState {
    pin: Option<PinCode>,
    paired: Option<PairedPeer>,
    failed: Option<String>,
    policy: PinPolicy,
    expires_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct PinOffer {
    pub pin: PinCode,
    pub expires_at: Instant,
}

impl PairingBroker {
    pub fn new(host_name: &str, identity: DeviceIdentity) -> Self {
        PairingBroker {
            host_name: host_name.to_string(),
            identity: std::sync::Mutex::new(identity),
            inner: Arc::new(Mutex::new(BrokerState {
                pin: None,
                paired: None,
                failed: None,
                policy: PinPolicy::default(),
                expires_at: None,
            })),
        }
    }

    pub fn begin(&self, policy: PinPolicy) -> Result<PinOffer> {
        let id = self.identity.lock().unwrap_or_else(|e| e.into_inner());
        let (hp, pin) = HostPairing::start_new(&self.host_name, &id, policy.clone())?;
        let expires_at = Instant::now() + policy.ttl;
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _ = hp;
        st.pin = Some(pin.clone());
        st.paired = None;
        st.failed = None;
        st.policy = policy;
        st.expires_at = Some(expires_at);
        Ok(PinOffer { pin, expires_at })
    }

    pub fn take_offer(&self) -> Option<PinOffer> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.pin.clone().map(|pin| PinOffer {
            pin,
            expires_at: st.expires_at.unwrap_or_else(Instant::now),
        })
    }

    pub fn mark_paired(&self, peer: &PairedPeer) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.paired = Some(peer.clone());
        st.pin = None;
        st.failed = None;
    }

    pub fn mark_failed(&self, reason: String) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.failed = Some(reason);
        st.pin = None;
    }

    pub fn status(&self) -> PairingStatus {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(peer) = &st.paired {
            return PairingStatus::Paired {
                name: peer.name.clone(),
            };
        }
        if let Some(reason) = &st.failed {
            return PairingStatus::Failed {
                reason: reason.clone(),
            };
        }
        if let Some(pin) = &st.pin {
            let now = Instant::now();
            if let Some(exp) = st.expires_at {
                if now >= exp {
                    return PairingStatus::Expired;
                }
                let remaining = exp.duration_since(now);
                return PairingStatus::Waiting {
                    pin: pin.as_str().to_string(),
                    expires_in_secs: remaining.as_secs(),
                };
            }
            return PairingStatus::Waiting {
                pin: pin.as_str().to_string(),
                expires_in_secs: st.policy.ttl.as_secs(),
            };
        }
        PairingStatus::Idle
    }
}

/// Convenience helper for `sr-host`: start host pairing with a fresh PIN.
pub fn host_pairing_new(
    host_name: &str,
    identity: &DeviceIdentity,
    policy: PinPolicy,
) -> Result<(HostPairing, PinCode)> {
    HostPairing::start_new(host_name, identity, policy)
}

/// Convenience helper for `sr-client`: start a client pairing flow and return the
/// hello bytes to send to the host.
pub fn client_pairing_hello(
    pin_input: &str,
    client_name: &str,
    identity: &DeviceIdentity,
) -> Result<(ClientPairingFlow, Vec<u8>)> {
    ClientPairingFlow::start(pin_input, client_name, identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_crypto::DeviceIdentity;

    #[test]
    fn pin_format_parse() {
        let pin = PinCode::generate().unwrap();
        assert_eq!(pin.as_str().len(), 6);
        assert!(pin.as_str().chars().all(|c| c.is_ascii_digit()));
        let parsed: PinCode = pin.to_string().parse().unwrap();
        assert_eq!(parsed, pin);
        // parse with spaces/dashes
        let s = format!("{}-{}", &pin.as_str()[..3], &pin.as_str()[3..]);
        assert_eq!(PinCode::new(&s).unwrap(), pin);
    }

    #[test]
    fn pin_invalid_lengths() {
        assert!(PinCode::new("").is_err());
        assert!(PinCode::new("12345").is_err());
        assert!(PinCode::new("1234567").is_err());
        assert!(PinCode::new("abcdef").is_err());
        assert!(PinCode::new("12 34 56").unwrap().as_str() == "123456");
    }

    #[test]
    fn render_banner() {
        let p = PinCode::new("123456").unwrap();
        let b = render_pin_banner(&p, "Host", Duration::from_secs(120));
        assert!(b.contains("123 456"));
        assert!(b.contains("Host"));
    }

    #[test]
    fn broker_failed_and_take_offer() {
        let id = DeviceIdentity::generate();
        let broker = PairingBroker::new("Host", id);
        let offer = broker.begin(PinPolicy::default()).unwrap();
        assert!(broker.take_offer().is_some());
        broker.mark_failed("nope".into());
        assert!(matches!(broker.status(), PairingStatus::Failed { .. }));
        assert!(broker.take_offer().is_none());
        let _ = offer;
    }

    #[test]
    fn host_pairing_cancel() {
        let id = DeviceIdentity::generate();
        let (mut host, _) = HostPairing::start_new("Host", &id, PinPolicy::default()).unwrap();
        host.cancel();
        assert!(host.is_expired(Instant::now()));
        let client_id = DeviceIdentity::generate();
        let (client, hello) =
            ClientPairingFlow::start(host.pin().as_str(), "c", &client_id).unwrap();
        assert!(host.handle_hello(&hello).is_err());
        drop(client);
    }

    #[test]
    fn pin_display() {
        let p = PinCode::new("123456").unwrap();
        assert_eq!(p.display(), "123 456");
        assert_eq!(p.to_string(), "123 456");
    }

    #[test]
    fn full_spake2_flow() {
        let client_id = DeviceIdentity::generate();
        let host_id = DeviceIdentity::generate();
        let (mut host, _pin) =
            HostPairing::start_new("Host", &host_id, PinPolicy::default()).unwrap();
        let pin_str = host.pin().as_str().to_string();
        let (mut client, hello) = ClientPairingFlow::start(&pin_str, "Client", &client_id).unwrap();
        assert_eq!(client.state(), PairingState::AwaitHost);
        let host_msg = host.handle_hello(&hello).unwrap();
        let confirm = client.on_host_message(&host_msg).unwrap();
        assert_eq!(client.state(), PairingState::Confirm);
        let host_peer = host.finish(&confirm).unwrap();
        let client_peer = client.finish(&[]).unwrap();
        assert_eq!(host_peer.public, client_id.public());
        assert_eq!(client_peer.public, host_id.public());
        assert_eq!(client.host_info().unwrap().name, "Host");
    }

    #[test]
    fn wrong_pin_fails() {
        let client_id = DeviceIdentity::generate();
        let host_id = DeviceIdentity::generate();
        let (host, _) = HostPairing::start_new("Host", &host_id, PinPolicy::default()).unwrap();
        let (client, hello) = ClientPairingFlow::start("000000", "Client", &client_id).unwrap();
        // use wrong pin by generating host with different pin; redo properly:
        let _ = (host, client, hello);
        // Simpler: host pin 111111, client uses 222222
        let (mut host, _) = HostPairing::start(
            "Host",
            &host_id,
            &PinCode::new("111111").unwrap(),
            PinPolicy::default(),
        )
        .unwrap();
        let (mut client, hello) = ClientPairingFlow::start("222222", "Client", &client_id).unwrap();
        let host_msg = host.handle_hello(&hello).unwrap();
        assert!(client.on_host_message(&host_msg).is_err());
    }

    #[test]
    fn broker_status_transitions() {
        let id = DeviceIdentity::generate();
        let broker = PairingBroker::new("Host", id);
        assert_eq!(broker.status(), PairingStatus::Idle);
        let offer = broker.begin(PinPolicy::default()).unwrap();
        match broker.status() {
            PairingStatus::Waiting { pin, .. } => assert_eq!(pin, offer.pin.as_str()),
            _ => panic!("expected waiting"),
        }
        let peer = sr_crypto::PairedPeer {
            public: sr_crypto::DeviceIdentity::generate().public(),
            name: "x".into(),
            fingerprint: [0u8; 32],
            transcript_hash: [0u8; 32],
        };
        broker.mark_paired(&peer);
        assert!(matches!(broker.status(), PairingStatus::Paired { .. }));
    }

    #[test]
    fn expired_host_pairing() {
        let id = DeviceIdentity::generate();
        let policy = PinPolicy {
            ttl: Duration::from_millis(1),
            ..PinPolicy::default()
        };
        let (host, _) = HostPairing::start_new("Host", &id, policy).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(host.is_expired(std::time::Instant::now()));
    }
}
