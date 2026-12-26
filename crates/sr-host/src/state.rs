//! Session state machine.
//!
//! ```text
//! Idle -> Pairing -> Handshake -> Streaming -> Teardown -> Idle
//!   \______________________________^ (trusted client skips Pairing)
//!   \-> Teardown (pairing/handshake failure, timeout, shutdown)
//! ```
//!
//! `next(state, event)` is a pure function, unit-tested for every state and
//! event. The session driver applies actions and calls `next` again with the
//! follow-up event.

/// State of a streaming session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No client: only control socket + discovery. No capture/encode sessions.
    Idle,
    /// Pairing (PIN-authenticated PAKE) in progress.
    Pairing,
    /// Key handshake / trust check in progress.
    Handshake,
    /// Pipeline threads are alive and media flows.
    Streaming,
    /// Pipeline stopped, resources being released.
    Teardown,
}

impl SessionState {
    /// Stable lowercase name for logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionState::Idle => "idle",
            SessionState::Pairing => "pairing",
            SessionState::Handshake => "handshake",
            SessionState::Streaming => "streaming",
            SessionState::Teardown => "teardown",
        }
    }

    /// True while the pipeline should be running.
    pub fn is_streaming(&self) -> bool {
        matches!(self, SessionState::Streaming)
    }
}

impl std::fmt::Display for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inputs to the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A client wants to pair.
    PairRequest,
    /// Pairing succeeded.
    PairOk,
    /// Pairing failed (wrong PIN / rejected).
    PairFail,
    /// Pairing window expired.
    PairTimeout,
    /// A previously trusted client connects directly.
    TrustedConnect,
    /// Handshake and key confirmation succeeded.
    HandshakeOk,
    /// Handshake failed (bad keys / untrusted).
    HandshakeFail,
    /// Handshake did not finish in time.
    HandshakeTimeout,
    /// The client ended the stream cleanly.
    StreamStop,
    /// Capture, encoder or transport raised a fatal error.
    FatalError,
    /// Process shutdown requested (signal / command).
    Shutdown,
    /// Pipeline threads are joined and resources are released.
    TeardownDone,
}

/// Side effects the session driver performs for a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start the pairing session (PIN display, timer).
    StartPairing,
    /// Derive session keys and enter handshake.
    DeriveKeys,
    /// Spawn capture/encode threads with the negotiated config.
    StartPipeline,
    /// Stop pipeline threads and release capture/encoder resources.
    StopPipeline,
    /// Log state change; no other work.
    Log,
}

/// Pure transition function: returns the next state and action, or `None` when
/// the event is ignored in this state.
pub fn next(state: SessionState, event: Event) -> Option<(SessionState, Action)> {
    use Action::*;
    use Event::*;
    use SessionState::*;
    match (state, event) {
        (Idle, PairRequest) => Some((Pairing, StartPairing)),
        (Idle, TrustedConnect) => Some((Handshake, DeriveKeys)),
        (Idle, Shutdown) => Some((Idle, Log)),

        (Pairing, PairOk) => Some((Handshake, DeriveKeys)),
        (Pairing, PairFail) | (Pairing, PairTimeout) => Some((Teardown, Log)),
        (Pairing, FatalError) | (Pairing, Shutdown) => Some((Teardown, Log)),

        (Handshake, HandshakeOk) => Some((Streaming, StartPipeline)),
        (Handshake, HandshakeFail) | (Handshake, HandshakeTimeout) => Some((Teardown, Log)),
        (Handshake, FatalError) | (Handshake, Shutdown) => Some((Teardown, Log)),

        (Streaming, StreamStop) | (Streaming, FatalError) | (Streaming, Shutdown) => {
            Some((Teardown, StopPipeline))
        }

        (Teardown, TeardownDone) => Some((Idle, Log)),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [SessionState; 5] = [
        SessionState::Idle,
        SessionState::Pairing,
        SessionState::Handshake,
        SessionState::Streaming,
        SessionState::Teardown,
    ];
    const EVENTS: [Event; 12] = [
        Event::PairRequest,
        Event::PairOk,
        Event::PairFail,
        Event::PairTimeout,
        Event::TrustedConnect,
        Event::HandshakeOk,
        Event::HandshakeFail,
        Event::HandshakeTimeout,
        Event::StreamStop,
        Event::FatalError,
        Event::Shutdown,
        Event::TeardownDone,
    ];

    #[test]
    fn full_table_is_deterministic_and_sane() {
        for s in STATES {
            for e in EVENTS {
                let a = next(s, e);
                let b = next(s, e);
                assert_eq!(a, b);
                if let Some((next_state, action)) = a {
                    // A transition never changes state without an action and
                    // never returns to the same streaming/pairing state.
                    if matches!(action, Action::Log) && next_state == s {
                        assert_eq!(s, SessionState::Idle);
                    }
                }
            }
        }
    }

    #[test]
    fn happy_path() {
        assert_eq!(
            next(SessionState::Idle, Event::PairRequest),
            Some((SessionState::Pairing, Action::StartPairing))
        );
        assert_eq!(
            next(SessionState::Pairing, Event::PairOk),
            Some((SessionState::Handshake, Action::DeriveKeys))
        );
        assert_eq!(
            next(SessionState::Handshake, Event::HandshakeOk),
            Some((SessionState::Streaming, Action::StartPipeline))
        );
        assert_eq!(
            next(SessionState::Streaming, Event::StreamStop),
            Some((SessionState::Teardown, Action::StopPipeline))
        );
        assert_eq!(
            next(SessionState::Teardown, Event::TeardownDone),
            Some((SessionState::Idle, Action::Log))
        );
    }

    #[test]
    fn trusted_client_skips_pairing() {
        assert_eq!(
            next(SessionState::Idle, Event::TrustedConnect),
            Some((SessionState::Handshake, Action::DeriveKeys))
        );
    }

    #[test]
    fn failures_always_teardown() {
        for s in [SessionState::Pairing, SessionState::Handshake] {
            for e in [
                Event::PairFail,
                Event::PairTimeout,
                Event::HandshakeFail,
                Event::HandshakeTimeout,
                Event::FatalError,
                Event::Shutdown,
            ] {
                // Only applicable events transition; any that do must go to Teardown.
                if let Some((ns, _)) = next(s, e) {
                    assert_eq!(ns, SessionState::Teardown, "{s:?} + {e:?}");
                }
            }
        }
        assert_eq!(
            next(SessionState::Streaming, Event::FatalError).unwrap().0,
            SessionState::Teardown
        );
        assert_eq!(
            next(SessionState::Streaming, Event::Shutdown).unwrap().0,
            SessionState::Teardown
        );
    }

    #[test]
    fn events_ignored_where_not_applicable() {
        // Idle ignores stream events.
        assert_eq!(next(SessionState::Idle, Event::PairOk), None);
        assert_eq!(next(SessionState::Idle, Event::StreamStop), None);
        // Streaming ignores pairing events.
        assert_eq!(next(SessionState::Streaming, Event::PairRequest), None);
        assert_eq!(next(SessionState::Streaming, Event::HandshakeOk), None);
        // Teardown only accepts TeardownDone.
        assert_eq!(next(SessionState::Teardown, Event::Shutdown), None);
    }

    #[test]
    fn names() {
        assert_eq!(SessionState::Idle.as_str(), "idle");
        assert_eq!(SessionState::Streaming.to_string(), "streaming");
        assert!(SessionState::Streaming.is_streaming());
        assert!(!SessionState::Idle.is_streaming());
    }
}
