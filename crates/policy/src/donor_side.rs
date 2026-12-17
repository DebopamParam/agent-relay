//! The donor's own checks before it spends its login on a job (`Donor.serve` in donor.py):
//! the endpoint, the owner's pause, the local stop-at, the body fields and the model. The donor
//! trusts nothing the gateway sends, so these repeat the gateway's checks.

use crate::json::{parse, Json};
use crate::spec::{model_allowed, spec, split_query, Headers};
use provider::Provider;

/// The beta flag Claude subscription (OAuth) logins need.
pub const CLAUDE_OAUTH_BETA: &str = "oauth-2025-04-20";
/// The anthropic-version sent when the consumer sent none.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Why the donor declines a job, with the status, meta reason and error it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decline {
    Endpoint,
    Paused,
    StopAt,
    Field,
    Model,
}

impl Decline {
    pub fn status(self) -> u16 {
        match self {
            Decline::Endpoint | Decline::Field | Decline::Model => 400,
            Decline::Paused => 503,
            Decline::StopAt => 429,
        }
    }

    /// The `relay-reason` the donor sends, if any.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Decline::Paused => Some("donor_paused"),
            Decline::StopAt => Some("donor_limit"),
            _ => None,
        }
    }

    /// The error type in the body.
    pub fn kind(self) -> &'static str {
        match self {
            Decline::Endpoint | Decline::Field | Decline::Model => "invalid_request_error",
            Decline::Paused => "api_error",
            Decline::StopAt => "rate_limit_error",
        }
    }

    pub fn message(self, provider: Provider) -> String {
        match self {
            Decline::Endpoint => "Endpoint not relayed".into(),
            Decline::Paused => "Donor paused".into(),
            Decline::StopAt => "Donor limit reached".into(),
            Decline::Field => "Field not relayed".into(),
            Decline::Model => format!("{} can only use its own provider's models", provider.name()),
        }
    }
}

/// `limited_locally`: the owner's `--stop-at` (below 100) is reached by the weekly use.
pub fn limited_locally(stop_at: f64, weekly_pct: Option<f64>) -> bool {
    stop_at < 100.0 && weekly_pct.is_some_and(|pct| pct >= stop_at)
}

/// The donor's checks before the login is read, in donor.py's order: endpoint, paused,
/// stop-at. The body checks ([`check_body`]) come after the login is read.
pub fn check_job(
    provider: Provider,
    path: &str,
    paused: bool,
    limited: bool,
) -> Result<(), Decline> {
    let (base, query) = split_query(path);
    if !spec(provider).path_allowed(base, query) {
        return Err(Decline::Endpoint);
    }
    if paused {
        return Err(Decline::Paused);
    }
    if limited {
        return Err(Decline::StopAt);
    }
    Ok(())
}

/// The body checks: only the fields the real CLI sends, and only the route's own models.
/// A body that does not parse counts as having no model; one that is not an object as an
/// unknown field, as donor.py has it.
pub fn check_body(provider: Provider, body: &[u8]) -> Result<(), Decline> {
    let parsed = parse(body).ok();
    match &parsed {
        Some(Json::Object(obj)) => {
            if obj.keys().any(|k| !spec(provider).field_allowed(k)) {
                return Err(Decline::Field);
            }
            if !model_allowed(provider, obj.get("model")) {
                return Err(Decline::Model);
            }
            if provider == Provider::Antigravity
                && crate::request::check_tools(provider, obj.get("tools"), "tools").is_err()
            {
                return Err(Decline::Field);
            }
            Ok(())
        }
        Some(_) => Err(Decline::Field),
        None => Err(Decline::Model),
    }
}

/// The headers sent to the provider: the allowed consumer headers, then the content type,
/// then the login's own (which win). For Claude, the OAuth beta flag is added once and a
/// default anthropic-version set.
pub fn provider_headers(
    provider: Provider,
    job_headers: &[(String, String)],
    login: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let set = |out: &mut Vec<(String, String)>, k: &str, v: &str| match out
        .iter_mut()
        .find(|(n, _)| n.eq_ignore_ascii_case(k))
    {
        Some(slot) => slot.1 = v.to_string(),
        None => out.push((k.to_string(), v.to_string())),
    };
    let pass = spec(provider).headers;
    for (k, v) in job_headers {
        let name = k.to_ascii_lowercase();
        if pass.contains(&name.as_str()) && crate::spec::safe_exclusions(&name, v) {
            set(&mut out, k, v);
        }
    }
    set(&mut out, "Content-Type", "application/json");
    for (k, v) in login {
        set(&mut out, k, v);
    }
    if provider == Provider::Claude {
        let mut betas: Vec<String> = out
            .header("anthropic-beta")
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(String::from)
            .collect();
        if !betas.iter().any(|b| b == CLAUDE_OAUTH_BETA) {
            betas.push(CLAUDE_OAUTH_BETA.to_string());
        }
        set(&mut out, "anthropic-beta", &betas.join(","));
        if out.header("anthropic-version").is_none() {
            out.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_passes_only_known_exclusions_and_no_turn_identity_or_state() {
        let observed = [
            ("x-codex-exclude", "tools,usage.attribution"),
            (
                "x-codex-exclude-stream-fields",
                "delta.sequence_number,reasoning.added.encrypted_content",
            ),
        ];
        let cleaned = crate::spec::clean_headers(Provider::Codex, &observed).unwrap();
        let upstream = provider_headers(Provider::Codex, &cleaned, &[]);
        for (name, value) in observed {
            assert_eq!(upstream.header(name), Some(value));
        }
        let untrusted = [
            ("X-Codex-Turn-State", "opaque"),
            ("X-Codex-Turn-Metadata", "identity"),
            ("X-Codex-Exclude", "tools,usage"),
            ("X-Codex-Exclude-Stream-Fields", "response.completed"),
        ];
        assert!(crate::spec::clean_headers(Provider::Codex, &untrusted)
            .unwrap()
            .is_empty());
        let job = untrusted.map(|(k, v)| (k.to_owned(), v.to_owned()));
        let upstream = provider_headers(Provider::Codex, &job, &[]);
        for (name, _) in untrusted {
            assert_eq!(upstream.header(name), None);
        }
    }

    #[test]
    fn checks_run_in_donor_order() {
        assert_eq!(
            check_job(Provider::Codex, "/v1/messages", true, true),
            Err(Decline::Endpoint)
        );
        assert_eq!(
            check_job(Provider::Codex, "/responses", true, true),
            Err(Decline::Paused)
        );
        assert_eq!(
            check_job(Provider::Claude, "/v1/messages?beta=true", false, true),
            Err(Decline::StopAt)
        );
        assert_eq!(
            check_job(Provider::Claude, "/v1/messages/count_tokens", false, false),
            Ok(())
        );
        assert_eq!(
            check_job(Provider::Claude, "/v1/messages?beta=false", false, false),
            Err(Decline::Endpoint)
        );
    }

    #[test]
    fn body_checks() {
        assert_eq!(
            check_body(Provider::Codex, br#"{"model":"gpt-6.1-sol"}"#),
            Ok(())
        );
        assert_eq!(
            check_body(Provider::Codex, br#"{"model":"claude-opus-5-5"}"#),
            Err(Decline::Model)
        );
        assert_eq!(
            check_body(Provider::Claude, br#"{"model":"claude-opus-5-5","x":1}"#),
            Err(Decline::Field)
        );
        assert_eq!(check_body(Provider::Claude, b"[]"), Err(Decline::Field));
        assert_eq!(check_body(Provider::Claude, b"{"), Err(Decline::Model));
        assert_eq!(
            check_body(Provider::Claude, br#"{"model":"a","model":"claude-x"}"#),
            Err(Decline::Model)
        );
    }

    #[test]
    fn stop_at() {
        assert!(!limited_locally(100.0, Some(100.0)));
        assert!(limited_locally(80.0, Some(80.0)));
        assert!(!limited_locally(80.0, Some(79.9)));
        assert!(!limited_locally(80.0, None));
    }

    #[test]
    fn claude_headers_get_the_oauth_beta_once() {
        let job = vec![
            (
                "anthropic-beta".to_string(),
                "a, oauth-2025-04-20".to_string(),
            ),
            ("Cookie".to_string(), "x".to_string()),
            ("x-app".to_string(), "cli".to_string()),
        ];
        let login = vec![("Authorization".to_string(), "Bearer t".to_string())];
        let h = provider_headers(Provider::Claude, &job, &login);
        assert_eq!(h.header("anthropic-beta"), Some("a,oauth-2025-04-20"));
        assert_eq!(h.header("anthropic-version"), Some(ANTHROPIC_VERSION));
        assert_eq!(h.header("cookie"), None);
        assert_eq!(h.header("content-type"), Some("application/json"));
        let h = provider_headers(Provider::Claude, &[], &[]);
        assert_eq!(h.header("anthropic-beta"), Some(CLAUDE_OAUTH_BETA));
        let h = provider_headers(Provider::Codex, &job, &login);
        assert_eq!(h.header("anthropic-beta"), None);
    }
}
