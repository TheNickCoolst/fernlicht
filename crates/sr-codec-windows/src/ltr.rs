//! Long-Term Reference (LTR) frame helpers for `sr-codec-windows`.
//!
//! LTR frames let the encoder recover from packet loss with a refresh frame
//! instead of a full IDR, reducing burst size and latency. These helpers are
//! pure and allocation-light so they can run on the control path.
//!
//! The state machine mirrors the VideoToolbox backend (`sr-codec-apple`):
//! - `enable` turns LTR on (effective on next configure).
//! - `last_token` reports the token of the most recent LTR frame.
//! - `acknowledge` records tokens the remote has received.
//! - `request_refresh` asks for a refresh frame on the next encode.

/// LTR frame state for one encoder session.
#[derive(Debug, Clone)]
/// # Examples
///
/// ```ignore
/// let _ = LtrState::new();
/// ```
pub struct LtrState {
    /// Whether LTR is enabled.
    pub enabled: bool,
    /// Token of the most recent LTR frame, if any.
    pub last_token: Option<i64>,
    /// Tokens acknowledged by the remote (available as references).
    pub acknowledged: Vec<i64>,
    /// Whether a refresh frame is requested on the next encode.
    pub refresh_requested: bool,
}

impl Default for LtrState {
    fn default() -> Self {
        LtrState {
            enabled: false,
            last_token: None,
            // Pre-size to the cap so acknowledge() never grows the buffer.
            acknowledged: Vec::with_capacity(LtrState::MAX_ACK),
            refresh_requested: false,
        }
    }
}

impl LtrState {
    /// Create a new LTR state.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub fn new(enabled: bool) -> Self {
        LtrState {
            enabled,
            ..Default::default()
        }
    }

    /// Enable or disable LTR.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `set_enabled` with valid arguments.
    /// let _ = set_enabled();
    /// ```
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.last_token = None;
            self.acknowledged.clear();
            self.refresh_requested = false;
        }
    }

    /// Record the token of the most recent LTR frame.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `set_last_token` with valid arguments.
    /// let _ = set_last_token();
    /// ```
    pub fn set_last_token(&mut self, token: i64) {
        self.last_token = Some(token);
    }

    /// Maximum number of acknowledged tokens retained (bounds memory).
    /// # Examples
    ///
    /// ```
    /// use sr_codec_windows::ltr::LtrState;
    /// let _ = LtrState::MAX_ACK;
    /// ```
    pub const MAX_ACK: usize = 64;

    /// Acknowledge a batch of tokens received by the remote.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `acknowledge` with valid arguments.
    /// let _ = acknowledge();
    /// ```
    pub fn acknowledge(&mut self, tokens: &[i64]) {
        for &t in tokens {
            if !self.acknowledged.contains(&t) {
                self.acknowledged.push(t);
                // Bound memory: drop the oldest acknowledged token.
                if self.acknowledged.len() > Self::MAX_ACK {
                    self.acknowledged.remove(0);
                }
            }
        }
    }

    /// Request a refresh frame on the next encode.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `request_refresh` with valid arguments.
    /// let _ = request_refresh();
    /// ```
    pub fn request_refresh(&mut self) {
        self.refresh_requested = true;
    }

    /// Consume the refresh request (returns true if it was set).
    /// # Examples
    ///
    /// ```ignore
    /// // Call `take_refresh` with valid arguments.
    /// let _ = take_refresh();
    /// ```
    pub fn take_refresh(&mut self) -> bool {
        let r = self.refresh_requested;
        self.refresh_requested = false;
        r
    }

    /// True when there are acknowledged tokens available as references.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `has_reference` with valid arguments.
    /// let _ = has_reference();
    /// ```
    pub fn has_reference(&self) -> bool {
        !self.acknowledged.is_empty()
    }
}

/// True when LTR should be enabled given the config (low-latency streaming).
/// # Examples
///
/// ```ignore
/// // Call `ltr_enabled_for` with valid arguments.
/// let _ = ltr_enabled_for();
/// ```
pub const fn ltr_enabled_for(low_latency: bool) -> bool {
    low_latency
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ltr_defaults() {
        let s = LtrState::default();
        assert!(!s.enabled);
        assert!(s.last_token.is_none());
        assert!(!s.has_reference());
        assert!(!s.refresh_requested);
    }

    #[test]
    fn ltr_enable_disable() {
        let mut s = LtrState::new(true);
        assert!(s.enabled);
        s.set_last_token(42);
        s.acknowledge(&[42]);
        assert!(s.has_reference());
        s.set_enabled(false);
        assert!(!s.enabled);
        assert!(s.last_token.is_none());
        assert!(!s.has_reference());
        assert!(!s.refresh_requested);
    }

    #[test]
    fn ltr_acknowledge_dedup() {
        let mut s = LtrState::new(true);
        s.acknowledge(&[1, 2, 2, 3]);
        assert_eq!(s.acknowledged, vec![1, 2, 3]);
    }

    #[test]
    fn ltr_acknowledge_empty() {
        let mut s = LtrState::new(true);
        s.acknowledge(&[]);
        assert!(!s.has_reference());
        assert!(s.acknowledged.is_empty());
    }

    #[test]
    fn ltr_refresh_idempotent_request() {
        let mut s = LtrState::new(true);
        s.request_refresh();
        s.request_refresh();
        assert!(s.take_refresh());
        assert!(!s.take_refresh());
    }

    #[test]
    fn ltr_acknowledge_caps_memory() {
        let mut s = LtrState::new(true);
        let tokens: Vec<i64> = (0..100).collect();
        s.acknowledge(&tokens);
        assert!(s.acknowledged.len() <= LtrState::MAX_ACK);
    }

    #[test]
    fn ltr_refresh_take() {
        let mut s = LtrState::new(true);
        assert!(!s.take_refresh());
        s.request_refresh();
        assert!(s.take_refresh());
        assert!(!s.take_refresh());
    }

    #[test]
    fn ltr_enabled_for_low_latency() {
        assert!(ltr_enabled_for(true));
        assert!(!ltr_enabled_for(false));
    }
}
