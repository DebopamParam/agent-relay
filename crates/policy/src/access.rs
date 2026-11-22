//! Admin logins, failed attempts, setup keys and invites (`AdminSessions`, `Attempts` and the
//! key checks of server.py). Random ids come from the caller; times are parameters.

use crate::consts::*;
use crate::request::digest;
use std::collections::HashMap;

/// Compares two byte strings in time that depends only on their lengths, as `hmac.compare_digest`.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Admin logins: a random id per login, kept hashed. Logging out ends one; a restart ends all.
#[derive(Debug, Default)]
pub struct AdminSessions {
    /// Digest of the session id -> when it ends.
    ends: HashMap<String, f64>,
}

impl AdminSessions {
    pub fn new() -> AdminSessions {
        AdminSessions::default()
    }

    /// Starts a login with the caller's random id (`token_urlsafe(32)`).
    pub fn start(&mut self, sid: &str, t: f64) {
        self.ends.retain(|_, end| *end > t);
        self.ends.insert(digest(sid), t + ADMIN_SESSION_SECONDS);
    }

    pub fn valid(&self, sid: &str, t: f64) -> bool {
        !sid.is_empty() && self.ends.get(&digest(sid)).copied().unwrap_or(0.0) > t
    }

    pub fn end(&mut self, sid: &str) {
        self.ends.remove(&digest(sid));
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
}

/// Failed admin logins, setup keys and invites per client address.
#[derive(Debug, Default)]
pub struct Attempts {
    failures: HashMap<String, Vec<f64>>,
}

impl Attempts {
    pub fn new() -> Attempts {
        Attempts::default()
    }

    pub fn blocked(&mut self, ip: &str, t: f64) -> bool {
        let recent: Vec<f64> = self.failures.get(ip).map_or_else(Vec::new, |v| {
            v.iter()
                .copied()
                .filter(|x| *x > t - FAILED_WINDOW_SECONDS)
                .collect()
        });
        let n = recent.len();
        if recent.is_empty() {
            self.failures.remove(ip);
        } else {
            self.failures.insert(ip.to_string(), recent);
        }
        n >= MAX_FAILED_ATTEMPTS
    }

    pub fn fail(&mut self, ip: &str, t: f64) {
        if self.failures.len() > 10000 {
            self.failures.clear(); // a flood from many addresses: start over rather than grow
        }
        self.failures.entry(ip.to_string()).or_default().push(t);
    }
}

/// A v2 invite (join link): single use, and only until it expires.
#[derive(Clone, Debug, PartialEq)]
pub struct Invite {
    /// Digest of the invite secret.
    pub sha: String,
    pub expires_at: f64,
    pub used: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteCheck {
    Ok,
    Used,
    Expired,
}

impl Invite {
    pub fn new(sha: impl Into<String>, t: f64) -> Invite {
        Invite {
            sha: sha.into(),
            expires_at: t + INVITE_SECONDS,
            used: false,
        }
    }

    /// Checks the invite and, when it is good, uses it up.
    pub fn redeem(&mut self, t: f64) -> InviteCheck {
        if self.used {
            return InviteCheck::Used;
        }
        if t > self.expires_at {
            return InviteCheck::Expired;
        }
        self.used = true;
        InviteCheck::Ok
    }
}

/// Is a setup key (or invite) that expires at `expires` (None or 0: never) expired at `t`?
pub fn key_expired(expires: Option<f64>, t: f64) -> bool {
    expires.is_some_and(|e| e != 0.0 && t > e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
        assert!(ct_eq(b"", b""));
    }

    #[test]
    fn an_invite_works_once_and_expires() {
        let mut i = Invite::new("sha", 0.0);
        assert_eq!(i.redeem(1.0), InviteCheck::Ok);
        assert_eq!(i.redeem(2.0), InviteCheck::Used);
        let mut j = Invite::new("sha", 0.0);
        assert_eq!(j.redeem(INVITE_SECONDS + 1.0), InviteCheck::Expired);
        assert!(!j.used);
        assert!(key_expired(Some(10.0), 11.0));
        assert!(!key_expired(None, 1e12));
        assert!(!key_expired(Some(0.0), 1e12));
    }
}
