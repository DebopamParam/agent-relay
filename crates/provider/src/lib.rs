//! Provider stream handling shared by the gateway and the app.
//!
//! Ported from `gateway/server.py` (`PROVIDERS[..]["quota"]`, `quota_from_meta`, `UsageScanner`)
//! and `donor/donor.py` (`META_PREFIX`, `WEEKLY`, error-body redaction). Pure functions, no I/O.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub mod antigravity;
mod scanner;
pub mod scrub;
pub use scanner::UsageScanner;
pub use scrub::{scrub_text, scrub_text_with};

/// The two agents the relay serves. The route decides the provider, never the model name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Codex,
    Claude,
    Antigravity,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Codex, Provider::Claude, Provider::Antigravity];

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Codex => "codex",
            Provider::Claude => "claude",
            Provider::Antigravity => "antigravity",
        }
    }

    /// `"codex"` or `"claude"`; anything else is not a provider.
    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "codex" => Some(Provider::Codex),
            "claude" => Some(Provider::Claude),
            "antigravity" => Some(Provider::Antigravity),
            _ => None,
        }
    }

    /// Display name, as `PROVIDERS[p]["name"]`.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Codex => "Codex",
            Provider::Claude => "Claude Code",
            Provider::Antigravity => "Antigravity",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The two rolling usage windows a provider reports (`WINDOWS` in server.py).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Window {
    #[serde(rename = "5h")]
    FiveHour,
    #[serde(rename = "week")]
    Week,
}

impl Window {
    /// In the order server.py iterates them.
    pub const ALL: [Window; 2] = [Window::FiveHour, Window::Week];

    pub fn as_str(self) -> &'static str {
        match self {
            Window::FiveHour => "5h",
            Window::Week => "week",
        }
    }

    pub fn parse(name: &str) -> Option<Window> {
        match name {
            "5h" => Some(Window::FiveHour),
            "week" => Some(Window::Week),
            _ => None,
        }
    }

    /// The quota key prefix: `primary` for 5h, `secondary` for the week.
    pub fn quota_key(self) -> &'static str {
        match self {
            Window::FiveHour => "primary",
            Window::Week => "secondary",
        }
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Provider response metadata as the donor passes it on: lower-case header name to value.
/// Rate-limit headers, `content-type`, and the donor's own `relay-reason`.
pub type Meta = BTreeMap<String, String>;

/// Converts the JSON object of a legacy `X-Upstream-Meta` header into [`Meta`].
///
/// Python keeps the raw JSON values; this keeps strings as they are and turns other values
/// into text with the same meaning for every reader of meta: numbers as their JSON text,
/// `null` as an empty string (present but unparseable), booleans as `1`/`0` (Python's
/// `float(True)` is 1.0), arrays and objects as their JSON text. Keys are lower-cased.
/// Returns None when the value is not an object.
pub fn meta_from_json(value: &serde_json::Value) -> Option<Meta> {
    let object = value.as_object()?;
    let mut meta = Meta::new();
    for (key, v) in object {
        let text = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null => String::new(),
            serde_json::Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            other => other.to_string(),
        };
        meta.insert(key.to_lowercase(), text);
    }
    Some(meta)
}

/// Codex always streams. Claude also has unary Messages and count_tokens responses.
/// Gemini uses distinct streaming paths on the two sides of the donor adapter.
pub fn streams(provider: Provider, path: &str, content_type: &str) -> bool {
    match provider {
        Provider::Codex => true,
        Provider::Antigravity => path.contains(":streamGenerateContent"),
        Provider::Claude => content_type
            .split(';')
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream")),
    }
}

/// Response header prefixes the donor passes back (`META_PREFIX` in donor.py).
pub fn meta_prefixes(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Codex => &["x-codex-", "retry-after"],
        Provider::Claude => &["anthropic-ratelimit-unified-", "retry-after"],
        Provider::Antigravity => &["retry-after"],
    }
}

/// The meta a donor sends with its first result part: the provider's rate-limit headers and
/// `content-type`, as `donor.py` builds it. Header names are matched case-insensitively.
pub fn meta_from_headers<'a, I>(provider: Provider, headers: I) -> Meta
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut meta = Meta::new();
    let mut content_type = String::new();
    let mut have_content_type = false;
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        // Only a trailing hyphen denotes a prefix. Opaque turn data is account-bound.
        if meta_prefixes(provider).iter().any(|p| {
            if p.ends_with('-') {
                lower.starts_with(p)
            } else {
                lower == *p
            }
        }) && !matches!(
            lower.as_str(),
            "x-codex-turn-state" | "x-codex-turn-metadata"
        ) {
            meta.insert(lower.clone(), value.to_string());
        }
        if lower == "content-type" && !have_content_type {
            content_type = value.to_string();
            have_content_type = true;
        }
    }
    meta.insert("content-type".to_string(), content_type);
    meta
}

/// quota field -> (response header, multiplier to percent), as `PROVIDERS[p]["quota"]`.
pub fn quota_headers(provider: Provider) -> &'static [(QuotaField, &'static str, f64)] {
    match provider {
        Provider::Codex => &[
            (QuotaField::PrimaryPct, "x-codex-primary-used-percent", 1.0),
            (
                QuotaField::SecondaryPct,
                "x-codex-secondary-used-percent",
                1.0,
            ),
            (QuotaField::PrimaryResetAt, "x-codex-primary-reset-at", 1.0),
            (
                QuotaField::SecondaryResetAt,
                "x-codex-secondary-reset-at",
                1.0,
            ),
        ],
        Provider::Claude => &[
            (
                QuotaField::PrimaryPct,
                "anthropic-ratelimit-unified-5h-utilization",
                100.0,
            ),
            (
                QuotaField::SecondaryPct,
                "anthropic-ratelimit-unified-7d-utilization",
                100.0,
            ),
            (
                QuotaField::PrimaryResetAt,
                "anthropic-ratelimit-unified-5h-reset",
                1.0,
            ),
            (
                QuotaField::SecondaryResetAt,
                "anthropic-ratelimit-unified-7d-reset",
                1.0,
            ),
        ],
        Provider::Antigravity => &[],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaField {
    PrimaryPct,
    SecondaryPct,
    PrimaryResetAt,
    SecondaryResetAt,
}

/// A provider's usage reading: percent used and reset time of each window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    pub primary_pct: Option<f64>,
    pub secondary_pct: Option<f64>,
    pub primary_reset_at: Option<f64>,
    pub secondary_reset_at: Option<f64>,
}

/// Minimum time between passive Codex usage requests, including retries.
pub const CODEX_USAGE_INTERVAL: u64 = 180;
/// A reading can stop sharing for one polling interval plus time for a retry/check.
pub const CODEX_USAGE_FRESH_SECONDS: f64 = 240.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodexUsageReading {
    pub read_at: f64,
    pub quota: Quota,
    pub limit_reached: bool,
}

impl CodexUsageReading {
    pub fn valid(&self) -> bool {
        self.read_at.is_finite()
            && self.read_at > 0.0
            && Window::ALL.iter().any(|&w| self.quota.pct(w).is_some())
            && Window::ALL
                .iter()
                .all(|&w| match (self.quota.pct(w), self.quota.reset_at(w)) {
                    (Some(pct), Some(reset)) => {
                        (0.0..=100.0).contains(&pct) && reset.is_finite() && reset > 0.0
                    }
                    (None, None) => true,
                    _ => false,
                })
    }
}

impl Quota {
    pub fn pct(&self, window: Window) -> Option<f64> {
        match window {
            Window::FiveHour => self.primary_pct,
            Window::Week => self.secondary_pct,
        }
    }

    pub fn reset_at(&self, window: Window) -> Option<f64> {
        match window {
            Window::FiveHour => self.primary_reset_at,
            Window::Week => self.secondary_reset_at,
        }
    }

    fn set(&mut self, field: QuotaField, value: Option<f64>) {
        match field {
            QuotaField::PrimaryPct => self.primary_pct = value,
            QuotaField::SecondaryPct => self.secondary_pct = value,
            QuotaField::PrimaryResetAt => self.primary_reset_at = value,
            QuotaField::SecondaryResetAt => self.secondary_reset_at = value,
        }
    }

    fn any(&self) -> bool {
        self.primary_pct.is_some()
            || self.secondary_pct.is_some()
            || self.primary_reset_at.is_some()
            || self.secondary_reset_at.is_some()
    }
}

/// Python's `float(text)` for header values, finite results only.
///
/// Accepts surrounding whitespace, a sign, `.5`, `5.`, exponents. Non-finite values
/// (`nan`, `inf`) give None: Python would keep them, and a NaN percent would make every
/// comparison false downstream. Underscore digit separators, which Python accepts, are refused.
pub fn py_float(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() || t.contains('_') {
        return None;
    }
    let v: f64 = t.parse().ok()?;
    v.is_finite().then_some(v)
}

/// Python's `round(x, ndigits)` for finite x: correctly rounded, ties to even on the exact
/// binary value. Rust's fixed-precision formatting rounds the same way.
pub fn py_round(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{:.*}", ndigits, x).parse().unwrap_or(x)
}

/// `quota_from_meta` in server.py: the provider's usage reading from its response headers,
/// or None when it sent none of them.
pub fn quota_from_meta(provider: Provider, meta: &Meta) -> Option<Quota> {
    let mut quota = Quota::default();
    for &(field, header, scale) in quota_headers(provider) {
        let value = meta
            .get(header)
            .and_then(|v| py_float(v))
            .map(|v| py_round(v * scale, 2))
            .filter(|v| v.is_finite());
        quota.set(field, value);
    }
    quota.any().then_some(quota)
}

/// The weekly usage percent, as the donor reads it for `--stop-at` (`WEEKLY` in donor.py).
/// Not rounded.
pub fn weekly_pct(provider: Provider, meta: &Meta) -> Option<f64> {
    let (header, scale) = match provider {
        Provider::Codex => ("x-codex-secondary-used-percent", 1.0),
        Provider::Claude => ("anthropic-ratelimit-unified-7d-utilization", 100.0),
        Provider::Antigravity => return None,
    };
    meta.get(header)
        .and_then(|v| py_float(v))
        .map(|v| v * scale)
}

/// How much of a provider's error body the donor reads and passes on.
pub const ERROR_BODY_LIMIT: usize = 65536;
/// Login fields shorter than this are not treated as secrets (donor.py: `len(v) > 8`).
pub const MIN_SECRET_LEN: usize = 9;
pub const REDACTED: &str = "[redacted]";

/// Replaces every secret string in a provider error body with `[redacted]`, after cutting the
/// body to [`ERROR_BODY_LIMIT`] bytes, as donor.py does. Secrets shorter than
/// [`MIN_SECRET_LEN`] are skipped (they are not tokens, and would redact ordinary words).
pub fn redact(body: &[u8], secrets: &[&str]) -> Vec<u8> {
    let mut out = body[..body.len().min(ERROR_BODY_LIMIT)].to_vec();
    for secret in secrets {
        let needle = secret.as_bytes();
        if needle.len() < MIN_SECRET_LEN {
            continue;
        }
        out = replace_all(&out, needle, REDACTED.as_bytes());
    }
    out
}

fn replace_all(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

/// A string that must never appear in logs, errors or Debug output: a token, a device
/// secret, a key. Debug and Display print `[redacted]`.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The secret itself. Call sites that use this are the ones to review.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(pairs: &[(&str, &str)]) -> Meta {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn claude_utilisation_is_scaled_to_percent() {
        let m = meta(&[
            ("anthropic-ratelimit-unified-5h-utilization", "0.125"),
            ("anthropic-ratelimit-unified-7d-reset", "1793612400"),
        ]);
        let q = quota_from_meta(Provider::Claude, &m).unwrap();
        assert_eq!(q.primary_pct, Some(12.5));
        assert_eq!(q.secondary_pct, None);
        assert_eq!(q.secondary_reset_at, Some(1793612400.0));
    }

    #[test]
    fn no_quota_headers_is_none() {
        assert_eq!(
            quota_from_meta(Provider::Codex, &meta(&[("content-type", "x")])),
            None
        );
        assert_eq!(
            quota_from_meta(
                Provider::Codex,
                &meta(&[("x-codex-primary-used-percent", "nan")])
            ),
            None
        );
    }

    #[test]
    fn redaction_replaces_every_secret_and_caps_the_body() {
        let body = b"token sk-abcdefghijk and again sk-abcdefghijk; short abc".to_vec();
        let out = redact(&body, &["sk-abcdefghijk", "abc"]);
        assert_eq!(
            out,
            b"token [redacted] and again [redacted]; short abc".to_vec()
        );
        let big = vec![b'x'; ERROR_BODY_LIMIT + 10];
        assert_eq!(redact(&big, &[]).len(), ERROR_BODY_LIMIT);
    }

    #[test]
    fn secret_never_prints() {
        let s = Secret::new("dnr_supersecretvalue");
        assert_eq!(format!("{s:?} {s}"), "[redacted] [redacted]");
        assert_eq!(s.expose(), "dnr_supersecretvalue");
    }

    #[test]
    fn codex_retry_after_is_an_exact_header() {
        let meta = meta_from_headers(
            Provider::Codex,
            [
                ("ReTrY-AfTeR", "95"),
                ("retry-after-private", "secret"),
                ("x-codex-turn-state", "opaque"),
            ],
        );
        assert_eq!(meta.get("retry-after").map(String::as_str), Some("95"));
        assert!(!meta.contains_key("retry-after-private"));
        assert!(!meta.contains_key("x-codex-turn-state"));
    }

    #[test]
    fn meta_from_headers_keeps_rate_limits_and_content_type() {
        let m = meta_from_headers(
            Provider::Claude,
            [
                ("Anthropic-Ratelimit-Unified-5h-Utilization", "0.5"),
                ("Retry-After", "30"),
                ("Content-Type", "text/event-stream"),
                ("Set-Cookie", "secret"),
            ],
        );
        assert_eq!(m.get("retry-after").map(String::as_str), Some("30"));
        assert_eq!(
            m.get("content-type").map(String::as_str),
            Some("text/event-stream")
        );
        assert!(!m.contains_key("set-cookie"));
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn meta_from_json_lowercases_and_stringifies() {
        let v = serde_json::json!({"Retry-After": 30, "content-type": null, "x": true});
        let m = meta_from_json(&v).unwrap();
        assert_eq!(m["retry-after"], "30");
        assert_eq!(m["content-type"], "");
        assert_eq!(m["x"], "1");
        assert!(meta_from_json(&serde_json::json!([1])).is_none());
    }

    #[test]
    fn weekly_pct_is_not_rounded() {
        let m = meta(&[("anthropic-ratelimit-unified-7d-utilization", "0.123456")]);
        assert!((weekly_pct(Provider::Claude, &m).unwrap() - 12.3456).abs() < 1e-9);
    }
}
