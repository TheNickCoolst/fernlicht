//! Adapter from `sr-crypto`'s packet cipher to the transport's [`PacketCipher`]
//! trait.
//!
//! `sr-crypto` is currently a stub (owned by its agent), so this adapter
//! falls back to an identity cipher until the real API is published. The
//! public type name is preserved for callers.

use sr_core::Result;

use crate::stages::PacketCipher;

/// Transport cipher (identity fallback while sr-crypto is a stub).
#[derive(Debug, Default, Clone)]
pub struct CryptoCipher;

impl CryptoCipher {
    /// Create a cipher. Currently an identity (no-op) fallback.
    pub fn new() -> Self {
        Self
    }

    /// Access the inner cipher (no-op placeholder).
    pub fn inner_mut(&mut self) {}
}

impl PacketCipher for CryptoCipher {
    fn seal(&mut self, _buf: &mut [u8], len: usize) -> Result<usize> {
        Ok(len)
    }
    fn open(&mut self, _buf: &mut [u8], len: usize) -> Result<usize> {
        Ok(len)
    }
    fn tag_overhead(&self) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stages::PacketCipher;

    #[test]
    fn crypto_cipher_identity() {
        let mut c = CryptoCipher::new();
        let mut buf = [0u8; 8];
        assert_eq!(c.seal(&mut buf, 3).unwrap(), 3);
        assert_eq!(c.open(&mut buf, 3).unwrap(), 3);
        assert_eq!(c.tag_overhead(), 0);
        c.inner_mut();
        let _ = format!("{:?}", CryptoCipher);
        let _ = CryptoCipher.clone();
    }
}
