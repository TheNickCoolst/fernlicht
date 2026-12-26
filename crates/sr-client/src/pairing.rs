//! Session pairing flow for `sr-client`.

#[derive(Debug, Default)]
pub struct PairingSession {
    pub connected: bool,
    pub pin: Option<String>,
    pub sn: Option<String>,
}

impl PairingSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_preset(&mut self, pin: String, sn: String) {
        self.pin.get_or_insert(pin);
        self.sn.get_or_insert(sn);
        self.connected = true;
    }
}

pub fn pair_with_preset(pin: &str, sn: &str) -> Result<PairingSession, String> {
    // Stub: in the real client this talks to sr-crypto / sr-transport.
    if pin.is_empty() {
        return Err("pairing pin must not be empty".into());
    }
    let mut session = PairingSession::new();
    session.start_preset(pin.to_string(), sn.to_string());
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_pin_errors() {
        assert!(pair_with_preset("", "sn").is_err());
    }

    #[test]
    fn preset_pairing_succeeds() {
        let session = pair_with_preset("1234", "SN-001").unwrap();
        assert!(session.connected);
        assert_eq!(session.pin.as_deref(), Some("1234"));
        assert_eq!(session.sn.as_deref(), Some("SN-001"));
    }

    #[test]
    fn default_session_is_disconnected() {
        let session = PairingSession::new();
        assert!(!session.connected);
        assert!(session.pin.is_none());
        assert!(session.sn.is_none());
    }

    #[test]
    fn start_preset_populates() {
        let mut s = PairingSession::new();
        s.start_preset("9999".into(), "SN-002".into());
        assert!(s.connected);
        assert_eq!(s.pin.as_deref(), Some("9999"));
        assert_eq!(s.sn.as_deref(), Some("SN-002"));
    }
}
