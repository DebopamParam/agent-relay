//! Device keys and the two signatures of the v2 handshake:
//!
//! - join: the app proves it holds the private key of the public key it enrolls, bound to the
//!   invite it redeems: Ed25519 over `"relay-v2-join" ‖ sha256(invite) ‖ public key`;
//! - hello: on every connect the app signs the gateway's fresh challenge:
//!   Ed25519 over `"relay-v2-hello" ‖ nonce (32 bytes) ‖ device_id ‖ time (i64, big-endian)`.
//!   The id is the only variable-length part and sits between fixed-width ones, so the
//!   message reads one way only.
//!
//! Verification uses `verify_strict` (no small-order keys, no malleable signatures).

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use sha2::{Digest as _, Sha256};
use std::fmt;
use thiserror::Error;

/// Seconds a hello's time may differ from the gateway's (`SIGNATURE_SKEW`).
pub const MAX_SKEW_SECONDS: i64 = 300;
/// Bytes of a challenge nonce.
pub const NONCE_LEN: usize = 32;

const HELLO_DOMAIN: &[u8] = b"relay-v2-hello";
const JOIN_DOMAIN: &[u8] = b"relay-v2-join";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HandshakeError {
    #[error("malformed public key")]
    BadKey,
    #[error("malformed signature")]
    MalformedSignature,
    #[error("signature does not verify")]
    BadSignature,
    #[error("clock differs by {0} s")]
    Skew(i64),
    #[error("malformed nonce")]
    BadNonce,
}

/// A device's Ed25519 key pair. Debug never prints the private half.
pub struct DeviceKey(SigningKey);

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKey(public {})", self.public_b64())
    }
}

impl DeviceKey {
    pub fn generate() -> DeviceKey {
        DeviceKey(SigningKey::generate(&mut rand::rngs::OsRng))
    }

    /// From the 32 secret bytes kept in the OS keystore.
    pub fn from_bytes(secret: &[u8; 32]) -> DeviceKey {
        DeviceKey(SigningKey::from_bytes(secret))
    }

    /// The 32 secret bytes, for the OS keystore. Call sites that use this are the ones to review.
    pub fn secret_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    /// Domain-separated deterministic capability. Only its digest goes on the socket.
    pub fn hosted_owner_key(&self, nonce: &str) -> String {
        let signature = self
            .0
            .sign(format!("relay-v2-hosted-owner/{nonce}").as_bytes());
        format!("hown_{:x}", Sha256::digest(signature.to_bytes()))
    }

    pub fn public(&self) -> VerifyingKey {
        self.0.verifying_key()
    }

    /// The public key as standard base64 (44 characters), as sent in `POST /v2/join`.
    pub fn public_b64(&self) -> String {
        STANDARD.encode(self.public().as_bytes())
    }

    /// The join proof for this key and invite, base64.
    pub fn sign_join(&self, invite: &str) -> String {
        let sig = self.0.sign(&join_message(invite, self.public().as_bytes()));
        STANDARD.encode(sig.to_bytes())
    }

    /// The hello signature for a challenge, base64.
    pub fn sign_hello(&self, nonce: &[u8; NONCE_LEN], device_id: &str, time: i64) -> String {
        let sig = self.0.sign(&hello_message(nonce, device_id, time));
        STANDARD.encode(sig.to_bytes())
    }
}

/// A public key from its base64 form.
pub fn parse_public(b64: &str) -> Result<VerifyingKey, HandshakeError> {
    let bytes = STANDARD.decode(b64).map_err(|_| HandshakeError::BadKey)?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| HandshakeError::BadKey)?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_| HandshakeError::BadKey)?;
    if key.is_weak() {
        return Err(HandshakeError::BadKey);
    }
    Ok(key)
}

fn parse_signature(b64: &str) -> Result<Signature, HandshakeError> {
    let bytes = STANDARD
        .decode(b64)
        .map_err(|_| HandshakeError::MalformedSignature)?;
    let bytes: [u8; 64] = bytes
        .try_into()
        .map_err(|_| HandshakeError::MalformedSignature)?;
    Ok(Signature::from_bytes(&bytes))
}

/// `"relay-v2-join" ‖ sha256(invite) ‖ public key`.
pub fn join_message(invite: &str, public: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(JOIN_DOMAIN.len() + 64);
    m.extend_from_slice(JOIN_DOMAIN);
    m.extend_from_slice(&Sha256::digest(invite.as_bytes()));
    m.extend_from_slice(public);
    m
}

/// `"relay-v2-hello" ‖ nonce ‖ device_id ‖ time (big-endian i64)`.
pub fn hello_message(nonce: &[u8; NONCE_LEN], device_id: &str, time: i64) -> Vec<u8> {
    let mut m = Vec::with_capacity(HELLO_DOMAIN.len() + NONCE_LEN + device_id.len() + 8);
    m.extend_from_slice(HELLO_DOMAIN);
    m.extend_from_slice(nonce);
    m.extend_from_slice(device_id.as_bytes());
    m.extend_from_slice(&time.to_be_bytes());
    m
}

/// Checks a join request's proof. Returns the key to enroll.
pub fn verify_join(
    invite: &str,
    public_b64: &str,
    proof_b64: &str,
) -> Result<VerifyingKey, HandshakeError> {
    let key = parse_public(public_b64)?;
    let sig = parse_signature(proof_b64)?;
    key.verify_strict(&join_message(invite, key.as_bytes()), &sig)
        .map_err(|_| HandshakeError::BadSignature)?;
    Ok(key)
}

/// Checks a hello against the challenge this socket was sent. The signature is checked
/// before the time, so a wrong key never learns about the clock.
pub fn verify_hello(
    key: &VerifyingKey,
    nonce: &[u8; NONCE_LEN],
    device_id: &str,
    time: i64,
    signature_b64: &str,
    now: i64,
) -> Result<(), HandshakeError> {
    let sig = parse_signature(signature_b64)?;
    key.verify_strict(&hello_message(nonce, device_id, time), &sig)
        .map_err(|_| HandshakeError::BadSignature)?;
    let skew = now.saturating_sub(time).saturating_abs();
    if skew > MAX_SKEW_SECONDS {
        return Err(HandshakeError::Skew(skew));
    }
    Ok(())
}

/// A fresh challenge nonce from the OS generator.
pub fn new_nonce() -> [u8; NONCE_LEN] {
    use rand::RngCore as _;
    let mut n = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut n);
    n
}

/// A nonce from its base64 form in a `challenge`.
pub fn parse_nonce(b64: &str) -> Result<[u8; NONCE_LEN], HandshakeError> {
    STANDARD
        .decode(b64)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or(HandshakeError::BadNonce)
}

pub fn nonce_b64(nonce: &[u8; NONCE_LEN]) -> String {
    STANDARD.encode(nonce)
}
