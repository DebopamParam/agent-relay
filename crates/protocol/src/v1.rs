//! The legacy v1 request signature (`signature_base` and `Relay.verify` in server.py, `sign`
//! in consumer.py). Kept until M8 so old consumers keep working against the Rust gateway.

use hmac::{Hmac, Mac};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;

/// Seconds a stamp may be early or late (`SIGNATURE_SKEW`).
pub const SIGNATURE_SKEW: f64 = 300.0;

/// `"\n".join((method, path, stamp, nonce, sha256(body).hexdigest()))`.
pub fn signature_base(method: &str, path: &str, stamp: &str, nonce: &str, body: &[u8]) -> Vec<u8> {
    let digest = crate::hex(&Sha256::digest(body));
    [method, path, stamp, nonce, &digest]
        .join("\n")
        .into_bytes()
}

/// HMAC-SHA256 of the base with the device secret, lowercase hex.
pub fn sign(
    secret: &str,
    method: &str,
    path: &str,
    stamp: &str,
    nonce: &str,
    body: &[u8],
) -> String {
    let mut mac =
        <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(&signature_base(method, path, stamp, nonce, body));
    crate::hex(&mac.finalize().into_bytes())
}

/// The four `X-Relay-*` headers of a signed request.
#[derive(Clone, Copy, Debug, Default)]
pub struct Signed<'a> {
    pub device: &'a str,
    pub time: &'a str,
    pub nonce: &'a str,
    pub signature: &'a str,
}

/// Why a signed request is refused, in the order server.py checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Unsigned,
    UnknownDevice,
    BadSignature,
    Stale,
    Replay,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Unsigned => "unsigned",
            Refusal::UnknownDevice => "unknown_device",
            Refusal::BadSignature => "bad_signature",
            Refusal::Stale => "stale",
            Refusal::Replay => "replay",
        }
    }
}

/// Python's `int(text)` for a stamp: surrounding whitespace, an optional sign, ASCII digits
/// with single underscores between them. `Err(())` where Python raises ValueError; a valid
/// number too large for i128 is `Ok(None)` (always stale).
fn py_int(text: &str) -> Result<Option<i128>, ()> {
    let t = text.trim_matches(|c: char| c.is_whitespace());
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let b = digits.as_bytes();
    if b.is_empty() || b[0] == b'_' || b[b.len() - 1] == b'_' || digits.contains("__") {
        return Err(());
    }
    if !b.iter().all(|c| c.is_ascii_digit() || *c == b'_') {
        return Err(()); // Python also takes other Unicode digits; no client sends them
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    Ok(clean.parse::<i128>().ok().map(|v| if neg { -v } else { v }))
}

/// Seen nonces per device, so a captured request cannot be replayed within the skew window.
#[derive(Debug, Default)]
pub struct NonceCache {
    /// `device:nonce` -> expiry.
    seen: HashMap<String, f64>,
}

impl NonceCache {
    pub fn new() -> NonceCache {
        NonceCache::default()
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// True if the nonce is fresh (and now recorded), false for a replay.
    pub fn check(&mut self, device: &str, nonce: &str, t: f64) -> bool {
        if self.seen.len() > 10000 || self.seen.len() % 256 == 0 {
            self.seen.retain(|_, expiry| *expiry > t);
        }
        let key = format!("{device}:{nonce}");
        if self.seen.get(&key).copied().unwrap_or(0.0) > t {
            return false;
        }
        self.seen.insert(key, t + 2.0 * SIGNATURE_SKEW);
        true
    }
}

/// `Relay.verify` without the consumer table: `secret_of` gives the secret of a bound device
/// id (compared in constant time by the caller). Checks in server.py's order: all headers
/// present, known device, signature, stamp within the skew, nonce not seen.
pub fn verify(
    headers: &Signed<'_>,
    secret_of: impl FnOnce(&str) -> Option<String>,
    method: &str,
    path: &str,
    body: &[u8],
    t: f64,
    nonces: &mut NonceCache,
) -> Result<(), Refusal> {
    let h = headers;
    if h.device.is_empty() || h.time.is_empty() || h.nonce.is_empty() || h.signature.is_empty() {
        return Err(Refusal::Unsigned);
    }
    let secret = secret_of(h.device).ok_or(Refusal::UnknownDevice)?;
    let expected = sign(&secret, method, path, h.time, h.nonce, body);
    if !crate::ct_eq(expected.as_bytes(), h.signature.as_bytes()) {
        return Err(Refusal::BadSignature);
    }
    let stamp = py_int(h.time).map_err(|_| Refusal::BadSignature)?;
    let fresh = stamp.is_some_and(|s| (t - s as f64).abs() <= SIGNATURE_SKEW);
    if !fresh {
        return Err(Refusal::Stale);
    }
    if !nonces.check(h.device, h.nonce, t) {
        return Err(Refusal::Replay);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_parse_like_python_int() {
        assert_eq!(py_int(" 123 "), Ok(Some(123)));
        assert_eq!(py_int("+1_000"), Ok(Some(1000)));
        assert_eq!(py_int("-5"), Ok(Some(-5)));
        assert_eq!(py_int("9".repeat(60).as_str()), Ok(None));
        for bad in ["", "1.5", "_1", "1_", "1__0", "0x10", "1e3", "- 1"] {
            assert_eq!(py_int(bad), Err(()), "{bad}");
        }
    }
}
