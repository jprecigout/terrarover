//! Pre-shared key and Noise primitives (ADR 0015 § 2 and § 3).
//!
//! The pattern is `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`, implemented by
//! `snow`: no cryptography is assembled here, this module only wraps the
//! `snow` states so that the rest of the crate handles byte vectors.
//!
//! ```text
//! NNpsk0:
//!   -> psk, e        client: first handshake message
//!   <- e, ee         rover: second handshake message
//! ```
//!
//! Each session draws fresh ephemeral keys (forward secrecy), mixed with the
//! pre-shared key. The first message can be replayed by an eavesdropper; the
//! rover is only sure to talk to a holder of the key once it decrypts the
//! first **transport** message of the client (see [`crate::session`]).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::codec::MAX_NOISE_MESSAGE;
use crate::error::TrpError;

/// Noise protocol name.
pub const NOISE_PARAMS: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";

/// Length of the pre-shared key in bytes.
pub const PSK_LEN: usize = 32;

/// Pre-shared key of the rover and its clients (one key, decision of the
/// user, ADR 0015).
///
/// Newtype pattern. `Debug` never prints the key, so that it cannot leak into
/// a log by accident; the bytes are erased from memory when the key is
/// dropped (RAII). No `PartialEq`: a naive comparison of secrets would not run
/// in constant time, and nothing needs to compare keys.
#[derive(Clone)]
pub struct Psk([u8; PSK_LEN]);

impl Drop for Psk {
    fn drop(&mut self) {
        // `zeroize` writes through volatile stores: the erase cannot be
        // optimized away as a dead store.
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl Psk {
    /// Wraps raw key bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; PSK_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses the base64 form (standard alphabet, with padding) found in the
    /// key file and typed in the browser; surrounding whitespace is ignored.
    ///
    /// # Errors
    /// [`TrpError::InvalidPsk`] if the text is not base64 or not 32 bytes.
    pub fn from_base64(text: &str) -> Result<Self, TrpError> {
        // `Zeroizing`: the decoded copy is erased too, whatever happens.
        let decoded = zeroize::Zeroizing::new(
            STANDARD
                .decode(text.trim())
                .map_err(|_| TrpError::InvalidPsk("not base64"))?,
        );
        let bytes: [u8; PSK_LEN] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| TrpError::InvalidPsk("not 32 bytes"))?;
        Ok(Self(bytes))
    }

    /// Base64 form (44 characters), erased from memory when dropped.
    #[must_use]
    pub fn to_base64(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(STANDARD.encode(self.0))
    }

    /// Raw key bytes, for the Noise builder.
    const fn as_bytes(&self) -> &[u8; PSK_LEN] {
        &self.0
    }
}

impl std::fmt::Debug for Psk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Psk(<redacted>)")
    }
}

/// Which side of the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// The browser.
    Initiator,
    /// The rover.
    Responder,
}

/// Builds the Noise handshake state of one side.
pub(crate) fn handshake(psk: &Psk, role: Role) -> Result<snow::HandshakeState, TrpError> {
    // Cannot fail: `NOISE_PARAMS` is a valid constant (test `params_are_valid`).
    let params: snow::params::NoiseParams = NOISE_PARAMS.parse()?;
    // `psk0`: the key is mixed in at the very start of the handshake.
    let builder = snow::Builder::new(params).psk(0, psk.as_bytes())?;
    Ok(match role {
        Role::Initiator => builder.build_initiator()?,
        Role::Responder => builder.build_responder()?,
    })
}

/// Writes a handshake message with an empty payload.
pub(crate) fn write_handshake(state: &mut snow::HandshakeState) -> Result<Vec<u8>, TrpError> {
    let mut buffer = vec![0; MAX_NOISE_MESSAGE];
    let len = state.write_message(&[], &mut buffer)?;
    buffer.truncate(len);
    Ok(buffer)
}

/// Reads a handshake message; its payload must be empty.
pub(crate) fn read_handshake(
    state: &mut snow::HandshakeState,
    message: &[u8],
) -> Result<(), TrpError> {
    let mut buffer = vec![0; MAX_NOISE_MESSAGE];
    let len = state.read_message(message, &mut buffer)?;
    if len == 0 {
        Ok(())
    } else {
        Err(TrpError::UnexpectedMessage(
            "payload in a handshake message",
        ))
    }
}

/// Encrypting channel of an established session.
pub(crate) struct Transport(snow::TransportState);

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transport(<noise>)")
    }
}

impl Transport {
    /// Switches a finished handshake to transport mode.
    pub(crate) fn new(state: snow::HandshakeState) -> Result<Self, TrpError> {
        Ok(Self(state.into_transport_mode()?))
    }

    /// Encrypts one message; the nonce counter of `snow` makes every
    /// ciphertext unique and ordered.
    pub(crate) fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, TrpError> {
        let mut buffer = vec![0; plaintext.len() + crate::codec::TAG_LEN];
        let len = self.0.write_message(plaintext, &mut buffer)?;
        buffer.truncate(len);
        Ok(buffer)
    }

    /// Decrypts one message; fails if it was altered, replayed, dropped
    /// (the next one then fails) or reordered.
    pub(crate) fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, TrpError> {
        let mut buffer = vec![0; ciphertext.len()];
        let len = self.0.read_message(ciphertext, &mut buffer)?;
        buffer.truncate(len);
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_are_valid() {
        assert!(NOISE_PARAMS.parse::<snow::params::NoiseParams>().is_ok());
    }

    #[test]
    fn psk_round_trips_through_base64() {
        let psk = Psk::from_bytes([7; PSK_LEN]);
        let text = psk.to_base64();
        assert_eq!(text.len(), 44);
        assert_eq!(
            Psk::from_base64(&format!("  {}\n", text.as_str()))
                .unwrap()
                .to_base64(),
            text
        );
    }

    #[test]
    fn invalid_psk_text_is_refused() {
        assert!(matches!(
            Psk::from_base64("not base64!"),
            Err(TrpError::InvalidPsk("not base64"))
        ));
        assert!(matches!(
            Psk::from_base64(&STANDARD.encode([1_u8; 16])),
            Err(TrpError::InvalidPsk("not 32 bytes"))
        ));
    }

    #[test]
    fn debug_never_shows_the_key() {
        let psk = Psk::from_bytes([0xab; PSK_LEN]);
        let shown = format!("{psk:?}");
        assert_eq!(shown, "Psk(<redacted>)");
        assert!(!shown.contains("ab"));
    }
}
