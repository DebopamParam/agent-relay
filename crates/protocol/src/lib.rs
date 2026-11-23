//! Agent Relay v2 wire protocol (build plan section 3), and the legacy v1 request signature.
//!
//! - [`messages`]: the JSON control messages of the WebSocket, with size checks.
//! - [`frame`]: binary frames (16-byte request id + chunk, at most 256 KiB) and body assembly.
//! - [`handshake`]: Ed25519 device keys, the join proof, and the challenge/hello signature.
//! - [`version`]: app versions and the minimum-version rule (close code 4426).
//! - [`v1`]: the HMAC signature of legacy HTTP requests (`signature_base`), until M8.
//!
//! Nothing here reads the clock: times are parameters (Unix seconds).

pub mod frame;
pub mod handshake;
pub mod messages;
pub mod v1;
pub mod version;

pub use frame::{BodyAssembler, FrameError, RequestId, MAX_CHUNK, MAX_FRAME, WINDOW};
pub use handshake::{DeviceKey, HandshakeError, MAX_SKEW_SECONDS};
pub use messages::{Control, MessageError};
pub use version::{MinVersion, Verdict, Version, UPGRADE_CLOSE_CODE};

/// WebSocket close codes the gateway uses (besides the standard ones).
pub mod close {
    /// `refused`: the hello did not check out (unknown device, signature, clock).
    pub const REFUSED: u16 = 4403;
    /// Another socket of the same device took over sharing.
    pub const REPLACED: u16 = 4409;
    /// A malformed or out-of-order message.
    pub const PROTOCOL: u16 = 4400;
    /// The app is below the minimum version ([`crate::UPGRADE_CLOSE_CODE`]).
    pub const UPGRADE: u16 = crate::version::UPGRADE_CLOSE_CODE;
    /// The device was removed by the admin.
    pub const REVOKED: u16 = 4401;
}

use base64::Engine as _;
use rand::RngCore as _;

/// Random URL-safe text from `n` random bytes, as Python's `secrets.token_urlsafe(n)`:
/// base64url without padding (`n = 32` gives 43 characters). From the OS generator.
pub fn token_urlsafe(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Random lowercase hex from `n` random bytes, as Python's `secrets.token_hex(n)`.
pub fn token_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex(&bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None, // lowercase only: one spelling per value
    };
    text.as_bytes()
        .chunks(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// The header that carries a request's trace id between the parts (`X-Relay-Request-Id`).
pub const REQUEST_ID_HEADER: &str = "x-relay-request-id";

/// A new trace id for one request: `req_` and 16 hex digits. Made by the app's local proxy
/// (or the gateway, for a v1 client), it names the request in every log line on every side.
pub fn new_request_id() -> String {
    format!("req_{}", token_hex(8))
}

/// A trace id another part sent: `req_` and 8 to 32 lowercase hex digits.
pub fn valid_request_id(id: &str) -> bool {
    id.strip_prefix("req_").is_some_and(|h| {
        (8..=32).contains(&h.len())
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Compares in time that depends only on the lengths, as `hmac.compare_digest`.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_python_lengths() {
        assert_eq!(token_urlsafe(32).len(), 43);
        assert_eq!(token_hex(16).len(), 32);
        assert_ne!(token_urlsafe(32), token_urlsafe(32));
        assert!(token_urlsafe(32)
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
    }

    #[test]
    fn request_ids() {
        let id = new_request_id();
        assert!(valid_request_id(&id), "{id}");
        assert_eq!(id.len(), 20);
        assert!(!valid_request_id("req_ABCDEF0123"));
        assert!(!valid_request_id("req_abc"));
        assert!(!valid_request_id("job_0123456789abcdef"));
        assert!(!valid_request_id(&format!("req_{}", "a".repeat(33))));
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(
            unhex(&hex(&[0, 1, 0xab, 0xff])),
            Some(vec![0, 1, 0xab, 0xff])
        );
        assert_eq!(unhex("AB"), None);
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
    }
}
