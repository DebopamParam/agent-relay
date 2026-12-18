//! The provider table (`PROVIDERS`, `HOSTED_TOOLS`, `LOCAL_TOOLS` in server.py; `PATHS`,
//! `PASS_HEADERS`, `FIELDS` in donor.py) and the checks that read only from it.

use crate::config::Config;
use crate::json::Json;
use provider::Provider;

/// What the gateway knows about one agent.
#[derive(Debug)]
pub struct Spec {
    pub provider: Provider,
    pub name: &'static str,
    /// Only these consumer headers travel to the donor.
    pub headers: &'static [&'static str],
    /// The error types the agent's client understands.
    pub errors: Errors,
    /// Header carrying the sub-agent id, read for routing only.
    pub subagent: &'static str,
    /// The model family named in refusals.
    pub family: &'static str,
    /// The provider paths this agent may reach, with the query strings it may send.
    pub paths: &'static [(&'static str, &'static [&'static str])],
    /// The top-level body fields the real CLI sends. Anything else is refused.
    pub fields: &'static [&'static str],
    /// Provider-hosted tools that may pass (run on the donor's account).
    pub hosted_tools: &'static [&'static str],
    /// Tools the agent runs on the consumer's machine.
    pub local_tools: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub struct Errors {
    pub limit: &'static str,
    pub auth: &'static str,
    pub server: &'static str,
}

pub const CODEX: Spec = Spec {
    provider: Provider::Codex,
    name: "Codex",
    headers: &[
        "user-agent",
        "openai-beta",
        "originator",
        "version",
        "session_id",
        "session-id",
        "thread-id",
        "conversation_id",
        "x-client-request-id",
        "x-codex-window-id",
        "x-codex-beta-features",
        "x-codex-exclude",
        "x-codex-exclude-stream-fields",
        "x-openai-internal-codex-responses-lite",
        "accept",
    ],
    errors: Errors {
        limit: "usage_limit_reached",
        auth: "invalid_api_key",
        server: "server_error",
    },
    subagent: "thread-id",
    family: "OpenAI",
    paths: &[("/responses", &[""])],
    fields: &[
        "model",
        "instructions",
        "input",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "reasoning",
        "store",
        "stream",
        "include",
        "service_tier",
        "prompt_cache_key",
        "text",
        "client_metadata",
    ],
    hosted_tools: &["web_search"],
    local_tools: &["function", "custom", "namespace", "local_shell"],
};

pub const CLAUDE: Spec = Spec {
    provider: Provider::Claude,
    name: "Claude Code",
    headers: &[
        "user-agent",
        "anthropic-version",
        "anthropic-beta",
        "x-app",
        "x-claude-code-session-id",
        "accept",
    ],
    errors: Errors {
        limit: "rate_limit_error",
        auth: "authentication_error",
        server: "api_error",
    },
    subagent: "x-claude-code-agent-id",
    family: "Claude",
    paths: &[
        ("/v1/messages", &["", "beta=true"]),
        ("/v1/messages/count_tokens", &["", "beta=true"]),
    ],
    fields: &[
        "model",
        "messages",
        "system",
        "tools",
        "tool_choice",
        "metadata",
        "max_tokens",
        "thinking",
        "context_management",
        "output_config",
        // Claude Code 2.1.3xx: `[{"type", "classifier_context", …}]` for the API's safety
        // classifier, on some requests.
        "safeguards",
        "stream",
        "temperature",
        "top_p",
        "top_k",
        "stop_sequences",
    ],
    hosted_tools: &["web_search_", "web_fetch_"],
    local_tools: &["custom", "bash_", "text_editor_"],
};

pub const ANTIGRAVITY: Spec = Spec {
    provider: Provider::Antigravity,
    name: "Antigravity",
    headers: &["user-agent", "accept"],
    errors: Errors {
        limit: "RESOURCE_EXHAUSTED",
        auth: "UNAUTHENTICATED",
        server: "UNAVAILABLE",
    },
    subagent: "",
    family: "Gemini",
    paths: &[],
    fields: &[
        "model",
        "contents",
        "generationConfig",
        "labels",
        "sessionId",
        "systemInstruction",
        "tools",
        "toolConfig",
        "safetySettings",
    ],
    hosted_tools: &["googleSearch"],
    local_tools: &["functionDeclarations"],
};

/// A Gemini model and whether the HTTP request is streaming.
pub fn antigravity_route<'a>(path: &'a str, query: &str) -> Option<(&'a str, bool)> {
    let (model, method) = path.strip_prefix("/v1beta/models/")?.split_once(':')?;
    if !model_well_formed(model)
        || !model.starts_with("gemini-")
        || model.contains(':')
        || model
            .rsplit_once('-')
            .is_some_and(|(_, suffix)| crate::consts::EFFORTS.contains(&suffix))
    {
        return None;
    }
    match (method, query) {
        ("streamGenerateContent", "alt=sse") => Some((model, true)),
        ("generateContent", "") => Some((model, false)),
        _ => None,
    }
}

pub fn spec(provider: Provider) -> &'static Spec {
    match provider {
        Provider::Codex => &CODEX,
        Provider::Claude => &CLAUDE,
        Provider::Antigravity => &ANTIGRAVITY,
    }
}

impl Spec {
    /// Is `path` (no query) with `query` (no `?`) a relayed endpoint?
    pub fn path_allowed(&self, path: &str, query: &str) -> bool {
        if self.provider == Provider::Antigravity {
            return antigravity_route(path, query).is_some();
        }
        self.paths
            .iter()
            .any(|(p, queries)| *p == path && queries.contains(&query))
    }

    pub fn field_allowed(&self, field: &str) -> bool {
        self.fields.contains(&field)
    }
}

/// Splits `path?query` at the first `?`, as Python's `str.partition("?")`.
pub fn split_query(path: &str) -> (&str, &str) {
    path.split_once('?').unwrap_or((path, ""))
}

/// Longest model name either route accepts.
pub const MAX_MODEL_LEN: usize = 128;

/// A model name the relay will pass on at all: 1 to 128 characters, starting with an ASCII
/// letter or digit, then letters, digits, `.`, `_`, `-` or `:`.
pub fn model_well_formed(model: &str) -> bool {
    let b = model.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_MODEL_LEN
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b':'))
}

/// Each route takes only its own provider's models (decided for v2, differs from server.py):
///
/// - the Claude route accepts well-formed names starting with `claude-`;
/// - the Codex route accepts any well-formed name that does not start with `claude-`
///   (compared without case, so `Claude-…` is no way around it).
///
/// The provider is decided by the route, never by the model name: this only keeps a route
/// from carrying the other provider's models. The admin allowlist in [`Config`] can narrow
/// either route further (checked in `apply_policy`).
pub fn model_allowed(provider: Provider, model: Option<&Json>) -> bool {
    let Some(Json::Str(model)) = model else {
        return false;
    };
    if !model_well_formed(model) {
        return false;
    }
    let claude = model.as_bytes()[..model.len().min(7)].eq_ignore_ascii_case(b"claude-");
    match provider {
        Provider::Claude => model.starts_with("claude-"),
        Provider::Codex => !claude && !model.to_ascii_lowercase().starts_with("gemini-"),
        Provider::Antigravity => model.starts_with("gemini-") && !model.contains(':'),
    }
}

/// Request headers, looked up without case. The first value of a repeated header wins, as
/// Python's `email.message.Message.get` does.
pub trait Headers {
    fn header(&self, name: &str) -> Option<&str>;
}

impl Headers for [(String, String)] {
    fn header(&self, name: &str) -> Option<&str> {
        self.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl Headers for Vec<(String, String)> {
    fn header(&self, name: &str) -> Option<&str> {
        self.as_slice().header(name)
    }
}

impl Headers for [(&str, &str)] {
    fn header(&self, name: &str) -> Option<&str> {
        self.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    }
}

impl<const N: usize> Headers for [(&str, &str); N] {
    fn header(&self, name: &str) -> Option<&str> {
        self.as_slice().header(name)
    }
}

impl Headers for std::collections::BTreeMap<String, String> {
    fn header(&self, name: &str) -> Option<&str> {
        self.get(name)
            .or_else(|| {
                self.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .map(String::as_str)
    }
}

/// Printable ASCII (0x20 to 0x7e), as `s.isascii() and s.isprintable()`.
pub fn printable_ascii(s: &str) -> bool {
    s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// `codex[_-][a-z_-]+`, the originators the Codex CLIs send.
fn codex_originator(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("codex") else {
        return false;
    };
    let mut chars = rest.bytes();
    matches!(chars.next(), Some(b'_' | b'-'))
        && rest.len() > 1
        && chars.all(|c| c.is_ascii_lowercase() || c == b'_' || c == b'-')
}

/// Does the request look like it came from the agent this route serves?
///
/// A key holder can copy these headers, so this keeps honest tools out rather than stopping
/// a determined one. The model and endpoint checks are what bind a route.
pub fn client_allowed(cfg: &Config, provider: Provider, headers: &(impl Headers + ?Sized)) -> bool {
    let agent = headers.header("user-agent").unwrap_or("");
    match provider {
        Provider::Codex => {
            let origin = headers.header("originator").unwrap_or("");
            // codex exec sends codex_exec; the interactive TUI sends codex-tui. Apps that run
            // `codex app-server` send their own name, so they are named in RELAY_CODEX_CLIENTS.
            let known = codex_originator(origin) || cfg.codex_clients.iter().any(|c| c == origin);
            known && agent.starts_with(&format!("{origin}/"))
        }
        Provider::Antigravity => agent.starts_with("antigravity/cli/"),
        Provider::Claude => {
            agent.starts_with("claude-cli/") && headers.header("x-app") == Some("cli")
        }
    }
}

/// Only the response omissions observed from native Codex. Never let a client hide
/// completion, usage counters, or errors from the relay's scanner.
pub(crate) fn safe_exclusions(name: &str, value: &str) -> bool {
    let allowed = match name {
        "x-codex-exclude" => ["tools", "usage.attribution"],
        "x-codex-exclude-stream-fields" => {
            ["delta.sequence_number", "reasoning.added.encrypted_content"]
        }
        _ => return true,
    };
    value
        .split(',')
        .all(|field| allowed.contains(&field.trim()))
}

/// The allowed consumer headers, in table order, or None if one is malformed (longer than
/// 2048 bytes or not printable ASCII). Empty values are dropped.
pub fn clean_headers(
    provider: Provider,
    headers: &(impl Headers + ?Sized),
) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    for name in spec(provider).headers {
        let Some(value) = headers.header(name) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if value.len() > 2048 || !printable_ascii(value) {
            return None;
        }
        if safe_exclusions(name, value) {
            out.push((name.to_string(), value.to_string()));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn originator_pattern() {
        for ok in ["codex_exec", "codex-tui", "codex_cli_rs", "codex--"] {
            assert!(codex_originator(ok), "{ok}");
        }
        for bad in [
            "codex",
            "codex_",
            "codexx",
            "codex_TUI",
            "codex_1",
            "xcodex_a",
        ] {
            assert!(!codex_originator(bad), "{bad}");
        }
    }

    #[test]
    fn header_cleaning_refuses_control_characters() {
        let h = [("Anthropic-Beta", "a,b"), ("x-app", "cli"), ("cookie", "c")];
        let got = clean_headers(Provider::Claude, &h).unwrap();
        assert_eq!(
            got,
            vec![
                ("anthropic-beta".into(), "a,b".into()),
                ("x-app".into(), "cli".into())
            ]
        );
        assert!(clean_headers(Provider::Claude, &[("x-app", "a\tb")]).is_none());
        let long = "x".repeat(2049);
        assert!(clean_headers(Provider::Claude, &[("x-app", long.as_str())]).is_none());
    }

    #[test]
    fn antigravity_routes_and_cross_provider_model_isolation() {
        assert_eq!(
            antigravity_route(
                "/v1beta/models/gemini-4-neon:streamGenerateContent",
                "alt=sse"
            ),
            Some(("gemini-4-neon", true))
        );
        assert_eq!(
            antigravity_route("/v1beta/models/gemini-3.5-flash-lite:generateContent", ""),
            Some(("gemini-3.5-flash-lite", false))
        );
        // Reject effort suffixes, wrong query, colons, and non-gemini models.
        assert_eq!(
            antigravity_route(
                "/v1beta/models/gemini-4-neon-high:streamGenerateContent",
                "alt=sse"
            ),
            None
        );
        assert_eq!(
            antigravity_route("/v1beta/models/gemini-4-neon:streamGenerateContent", ""),
            None
        );
        assert_eq!(
            antigravity_route("/v1beta/models/gemini-3-flash:generateContent", "alt=sse"),
            None
        );
        assert_eq!(
            antigravity_route("/v1beta/models/claude-opus-5-5:generateContent", ""),
            None
        );
        // Cross-provider model isolation.
        assert!(model_allowed(
            Provider::Antigravity,
            Some(&Json::Str("gemini-4-neon".into()))
        ));
        assert!(!model_allowed(
            Provider::Antigravity,
            Some(&Json::Str("claude-opus-5-5".into()))
        ));
        assert!(!model_allowed(
            Provider::Antigravity,
            Some(&Json::Str("gpt-5".into()))
        ));
        assert!(!model_allowed(
            Provider::Codex,
            Some(&Json::Str("gemini-4-neon".into()))
        ));
        assert!(!model_allowed(
            Provider::Codex,
            Some(&Json::Str("GEMINI-3-flash".into()))
        ));
        assert!(!model_allowed(
            Provider::Claude,
            Some(&Json::Str("gemini-3-flash".into()))
        ));
    }
}
