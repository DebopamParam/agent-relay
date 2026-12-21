//! Consumer request checks: `canonical_body`, `apply_policy`, `anomalies`, `session_ids`,
//! `session_key`, `prefix_chain`, `request_cost` from server.py, and [`vet_request`], the
//! order in which `Handler.consumer_request` runs them.

use crate::config::Config;
use crate::consts::{CACHE_WEIGHT, EFFORTS, MAX_BODY, MIN_REQUEST_TOKENS};
use crate::json::{self, py_prefix, py_repr_str, Int, Json, JsonError, Object};
use crate::spec::{self, clean_headers, client_allowed, model_allowed, printable_ascii, Headers};
use provider::Provider;
use sha2::{Digest, Sha256};
use std::fmt;

/// A request the gateway will not relay: HTTP status, message for the client, reason to log.
///
/// The message may quote a field name, model or tool type the client sent (never the body),
/// as server.py does; `why` is a fixed word safe for logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: u16,
    pub message: String,
    pub why: &'static str,
    /// For `why` `field`: the name of the field refused, as the client sent it (a key, never
    /// a value). Client text: scrub and cap it before it goes to a log.
    pub field: String,
}

impl Refused {
    pub fn new(code: u16, message: impl Into<String>, why: &'static str) -> Refused {
        Refused {
            code,
            message: message.into(),
            why,
            field: String::new(),
        }
    }

    /// The same, naming the field refused.
    fn on(mut self, field: &str) -> Refused {
        self.field = field.to_string();
        self
    }
}

impl fmt::Debug for Refused {
    // The message can carry client text; Debug output goes to logs, so it shows only the reason.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refused")
            .field("code", &self.code)
            .field("why", &self.why)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "refused ({}, {})", self.code, self.why)
    }
}

impl std::error::Error for Refused {}

/// Parse a request body strictly and re-encode it. The provider gets exactly what was checked.
///
/// Returns (parsed object, bytes to forward). Refuses anything but one JSON object without
/// duplicate keys or non-finite numbers, and bodies over [`MAX_BODY`].
pub fn canonical_body(body: &[u8]) -> Result<(Object, Vec<u8>), JsonError> {
    if body.len() > MAX_BODY {
        return Err(JsonError::Syntax(MAX_BODY));
    }
    match json::parse(body)? {
        Json::Object(o) => {
            let out = Json::Object(o.clone()).dumps().into_bytes();
            Ok((o, out))
        }
        _ => Err(JsonError::Syntax(0)),
    }
}

fn effort_rank(value: &str) -> Option<usize> {
    EFFORTS.iter().position(|e| *e == value)
}

fn cap_effort(cfg: &Config, value: &Json, adjusted: &mut Vec<String>, label: &str) -> Json {
    let (Some(v), Some(max)) = (
        value.as_str().and_then(effort_rank),
        effort_rank(&cfg.max_effort),
    ) else {
        return value.clone();
    };
    if v > max {
        adjusted.push(format!("{label} {}->{}", EFFORTS[v], cfg.max_effort));
        return Json::Str(cfg.max_effort.clone());
    }
    value.clone()
}

pub(crate) fn check_tools(
    provider: Provider,
    tools: Option<&Json>,
    where_: &str,
) -> Result<(), Refused> {
    let tools = match tools {
        None | Some(Json::Null) => return Ok(()),
        Some(Json::Array(tools)) => tools,
        Some(_) => {
            return Err(Refused::new(
                400,
                format!("{where_} must be a list"),
                "tools",
            ))
        }
    };
    let s = spec::spec(provider);
    for tool in tools {
        let Json::Object(tool) = tool else {
            return Err(Refused::new(
                400,
                format!("{where_} entries must be objects"),
                "tools",
            ));
        };
        if provider == Provider::Antigravity {
            let allowed = tool.len() == 1
                && tool.iter().all(|(key, value)| {
                    if s.local_tools.contains(&key) {
                        matches!(value, Json::Array(_))
                    } else {
                        s.hosted_tools.contains(&key)
                            && value.as_object().is_some_and(|o| o.is_empty())
                    }
                });
            if !allowed {
                return Err(Refused::new(
                    400,
                    "Antigravity tool is not relayed",
                    "tools",
                ));
            }
            continue;
        }
        let kind = tool.get("type");
        if provider == Provider::Claude && matches!(kind, None | Some(Json::Null)) {
            continue; // an ordinary tool Claude Code runs on the consumer's machine
        }
        if let Some(Json::Str(k)) = kind {
            if s.local_tools
                .iter()
                .chain(s.hosted_tools)
                .any(|p| k.starts_with(p))
            {
                continue;
            }
        }
        let shown = kind.map(Json::py_str).unwrap_or_else(|| "None".into());
        return Err(Refused::new(
            400,
            format!(
                "Tool type {} is not relayed",
                py_repr_str(py_prefix(&shown, 40))
            ),
            "tools",
        ));
    }
    Ok(())
}

/// Python iterates `body.get("input") or []`: a list's items, a string's characters, a dict's
/// keys. Only dict items matter here, so a string or object yields nothing. A number or `true`
/// makes Python raise (the handler dies); here it is refused.
fn input_items(v: Option<&Json>) -> Result<&[Json], Refused> {
    match v {
        Some(Json::Array(items)) => Ok(items),
        Some(x) if !x.truthy() => Ok(&[]),
        None | Some(Json::Str(_)) | Some(Json::Object(_)) => Ok(&[]),
        Some(_) => Err(Refused::new(400, "input must be a list", "field").on("input")),
    }
}

/// Holds a parsed request to what the real agent sends and caps what costs the donor.
///
/// Changes the body in place and returns what it adjusted. The family model rule is checked
/// before this ([`model_allowed`]); this checks fields, the admin's allowlist and the caps.
pub fn apply_policy(
    cfg: &Config,
    provider: Provider,
    path: &str,
    body: &mut Object,
) -> Result<Vec<String>, Refused> {
    let s = spec::spec(provider);
    let mut unknown: Vec<&str> = body.keys().filter(|k| !s.field_allowed(k)).collect();
    unknown.sort_unstable();
    if let Some(first) = unknown.first() {
        return Err(Refused::new(
            400,
            format!("Field {} is not relayed", py_repr_str(py_prefix(first, 40))),
            "field",
        )
        .on(first));
    }
    if let Some(list) = cfg.allowlist(provider) {
        let model = body.get("model");
        let ok = matches!(model, Some(Json::Str(m)) if list.allows(m));
        if !ok {
            let shown = model.map(Json::py_str).unwrap_or_else(|| "None".into());
            return Err(Refused::new(
                400,
                format!(
                    "Model {} is not enabled on this relay",
                    py_repr_str(py_prefix(&shown, 60))
                ),
                "model",
            ));
        }
    }
    let mut adjusted: Vec<String> = Vec::new();
    match provider {
        Provider::Antigravity => {
            check_tools(provider, body.get("tools"), "tools")?;
            if let Some(Json::Object(generation)) = body.get_mut("generationConfig") {
                let cap = Int::from_u64(cfg.max_output_tokens);
                if cfg.max_output_tokens > 0
                    && generation
                        .get("maxOutputTokens")
                        .and_then(Json::py_int)
                        .is_none_or(|n| n > cap)
                {
                    generation.insert("maxOutputTokens", Json::Int(cap));
                    adjusted.push("maxOutputTokens capped".into());
                }
                if let Some(Json::Object(thinking)) = generation.get_mut("thinkingConfig") {
                    if let Some(raw_level) = thinking.get("thinkingLevel") {
                        let Some(level) = raw_level.as_str() else {
                            return Err(Refused::new(
                                400,
                                "thinkingLevel must be a string",
                                "generationConfig.thinkingConfig.thinkingLevel",
                            ));
                        };
                        let lower_str = level.to_ascii_lowercase();
                        if !crate::consts::EFFORTS.contains(&lower_str.as_str()) {
                            return Err(Refused::new(
                                400,
                                "Invalid thinkingLevel",
                                "generationConfig.thinkingConfig.thinkingLevel",
                            ));
                        }
                        let lower = Json::Str(lower_str);
                        let capped = cap_effort(cfg, &lower, &mut adjusted, "effort");
                        if capped != lower {
                            if let Some(level) = capped.as_str() {
                                thinking
                                    .insert("thinkingLevel", Json::Str(level.to_ascii_uppercase()));
                            }
                        }
                    }
                    if !cfg.max_effort.is_empty() {
                        thinking.remove("thinkingBudget");
                    }
                }
            } else if cfg.max_output_tokens > 0 {
                let mut generation = Object::default();
                generation.insert(
                    "maxOutputTokens",
                    Json::Int(Int::from_u64(cfg.max_output_tokens)),
                );
                body.insert("generationConfig", Json::Object(generation));
            }
        }
        Provider::Codex => {
            if body.get("stream") != Some(&Json::Bool(true)) {
                return Err(Refused::new(400, "Codex requests must stream", "stream"));
            }
            if body.get("store").is_some_and(Json::truthy) {
                adjusted.push("store off".into());
            }
            body.insert("store", Json::Bool(false)); // nothing is kept on the donor's account
            let tier = body.remove("service_tier");
            if !matches!(tier, None | Some(Json::Null))
                && !matches!(
                    tier.as_ref().and_then(Json::as_str),
                    Some("auto" | "default")
                )
            {
                adjusted.push("service tier".into());
            }
            if let Some(Json::Object(reasoning)) = body.get("reasoning") {
                if let Some(effort) = reasoning.get("effort") {
                    let capped = cap_effort(cfg, effort, &mut adjusted, "effort");
                    if let Some(Json::Object(r)) = body.get_mut("reasoning") {
                        r.insert("effort", capped);
                    }
                }
            }
            check_tools(provider, body.get("tools"), "tools")?;
            for item in input_items(body.get("input"))? {
                if let Json::Object(item) = item {
                    if item.contains_key("tools") {
                        check_tools(provider, item.get("tools"), "input tools")?;
                    }
                }
            }
        }
        Provider::Claude => {
            match body.get("metadata") {
                None | Some(Json::Null) => {}
                Some(Json::Object(m)) if m.keys().all(|k| k == "user_id") => {}
                Some(m) => {
                    let other = match m {
                        Json::Object(m) => m.keys().find(|k| *k != "user_id"),
                        _ => None,
                    };
                    let field = other.map_or("metadata".into(), |k| format!("metadata.{k}"));
                    return Err(
                        Refused::new(400, "Only metadata.user_id is relayed", "field").on(&field),
                    );
                }
            }
            if path.starts_with("/v1/messages/count_tokens") {
                for key in ["max_tokens", "metadata", "context_management"] {
                    body.remove(key);
                }
            } else {
                let max = body.get("max_tokens").and_then(Json::py_int);
                match max {
                    Some(m) if m >= Int::from_i64(1) => {
                        let cap = Int::from_u64(cfg.max_output_tokens);
                        if cfg.max_output_tokens > 0 && m > cap {
                            adjusted.push(format!(
                                "max_tokens {}->{}",
                                m.as_str(),
                                cfg.max_output_tokens
                            ));
                            body.insert("max_tokens", Json::Int(cap));
                        }
                    }
                    _ => {
                        return Err(
                            Refused::new(400, "max_tokens is required", "field").on("max_tokens")
                        )
                    }
                }
            }
            let max_tokens = body.get("max_tokens").and_then(Json::py_int);
            if let (Some(max), Some(Json::Object(thinking))) =
                (max_tokens, body.get_mut("thinking"))
            {
                if let Some(budget) = thinking.get("budget_tokens").and_then(Json::py_int) {
                    if budget >= max {
                        thinking.insert("budget_tokens", Json::Int(max.minus_one()));
                    }
                }
            }
            if let Some(Json::Object(output)) = body.get("output_config") {
                if let Some(effort) = output.get("effort") {
                    let capped = cap_effort(cfg, effort, &mut adjusted, "effort");
                    if let Some(Json::Object(o)) = body.get_mut("output_config") {
                        o.insert("effort", capped);
                    }
                }
            }
            check_tools(provider, body.get("tools"), "tools")?;
            // server.py's prefix_chain then runs list(messages): a number or true there makes
            // the handler raise, so nothing is relayed. Refused here instead.
            if matches!(
                body.get("messages"),
                Some(Json::Int(_) | Json::Float(_) | Json::Bool(true))
            ) {
                let truthy = body.get("messages").is_some_and(Json::truthy);
                if truthy {
                    return Err(
                        Refused::new(400, "messages must be a list", "field").on("messages")
                    );
                }
            }
        }
    }
    Ok(adjusted)
}

/// Signs that a request did not come from an ordinary agent session. Reported, not refused.
pub fn anomalies(
    provider: Provider,
    path: &str,
    headers: &(impl Headers + ?Sized),
    body: &Object,
) -> Vec<&'static str> {
    let mut found = Vec::new();
    let set = |name: &str| headers.header(name).is_some_and(|v| !v.is_empty());
    match provider {
        Provider::Codex => {
            if !(set("session_id") || set("session-id")) {
                found.push("no_session");
            }
            let roles = match body.get("input") {
                Some(Json::Array(items)) => items
                    .iter()
                    .filter_map(|i| i.as_object()?.get("role")?.as_str())
                    .any(|r| r == "developer" || r == "system"),
                _ => false,
            };
            if !body.get("instructions").is_some_and(Json::truthy) && !roles {
                found.push("no_system");
            }
        }
        Provider::Antigravity => {}
        Provider::Claude => {
            if !set("x-claude-code-session-id") {
                found.push("no_session");
            }
            if !body.get("system").is_some_and(Json::truthy)
                && !path.starts_with("/v1/messages/count_tokens")
            {
                found.push("no_system");
            }
        }
    }
    found
}

/// sha256 hex of a string, as server.py's `digest`.
pub fn digest(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// A session id value as Python would use it: the text, and whether it was a string (a
/// number from the body never equals a header string in Python's `sub == raw`).
fn id_text(v: &Json) -> Option<(String, bool)> {
    v.truthy().then(|| (v.py_str(), matches!(v, Json::Str(_))))
}

/// (session id, sub-agent id) as the agent sent them. Either can be None.
///
/// Both agents send one session id per conversation, and sub-agents send their parent's.
/// Codex adds a thread id of the sub-agent's own (the main thread's equals the session id).
/// Claude Code adds an agent id that the main thread does not send.
pub fn session_ids(
    provider: Provider,
    headers: &(impl Headers + ?Sized),
    body: Option<&Object>,
) -> (Option<String>, Option<String>) {
    let h = |name: &str| {
        headers
            .header(name)
            .filter(|v| !v.is_empty())
            .map(|v| (v.to_string(), true))
    };
    if provider == Provider::Antigravity {
        let label = |key| {
            body?
                .get("labels")?
                .as_object()?
                .get(key)?
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128 && printable_ascii(s))
                .map(str::to_owned)
        };
        let root = label("root_cascade_id");
        let sub = label("cascade_id").filter(|id| Some(id) != root.as_ref());
        return (root, sub);
    }
    let body = body.filter(|b| !b.is_empty());
    let raw = match provider {
        Provider::Codex => h("session_id")
            .or_else(|| h("session-id"))
            .or_else(|| h("conversation_id"))
            .or_else(|| {
                body.and_then(|b| b.get("prompt_cache_key"))
                    .and_then(id_text)
            }),
        Provider::Antigravity => None,
        Provider::Claude => {
            h("x-claude-code-session-id").or_else(|| match body.and_then(|b| b.get("metadata")) {
                Some(Json::Object(m)) => m.get("user_id").and_then(id_text),
                _ => None,
            })
        }
    };
    let sub = h(spec::spec(provider).subagent)
        .map(|(s, _)| s)
        .filter(|s| {
            let same = matches!(&raw, Some((r, true)) if r == s);
            !same && s.chars().count() <= 128 && printable_ascii(s)
        });
    (raw.map(|(r, _)| r), sub)
}

/// The key a request's session is pinned under. The consumer and the agent are part of it,
/// so two consumers, or a Codex and a Claude Code session, never share one. A sub-agent gets
/// a key of its own. With no session id the consumer's `default` session is used.
pub fn session_key(
    consumer_id: &str,
    provider: Provider,
    headers: &(impl Headers + ?Sized),
    body: Option<&Object>,
) -> String {
    let (raw, sub) = session_ids(provider, headers, body);
    let raw = raw.unwrap_or_else(|| "default".into());
    match sub {
        Some(sub) => digest(&format!("{consumer_id}:{provider}:{raw}\n{sub}")),
        None => digest(&format!("{consumer_id}:{provider}:{raw}")),
    }
}

/// One mark along a prompt: a hash of everything up to here, and the tokens so far.
pub type Mark = [u8; 8];

/// Marks along a prompt, in the order the provider caches it: [(hash of everything so far,
/// tokens so far)]. Two prompts share a cached start exactly as far as their marks agree.
///
/// server.py hashes with an 8-byte BLAKE2b; this uses the first 8 bytes of SHA-256. The marks
/// never leave memory, so only their equality matters. Token counts are the same as Python's
/// (a quarter of the compact JSON length of each part).
pub fn prefix_chain(provider: Provider, body: Option<&Object>) -> Vec<(Mark, f64)> {
    let Some(body) = body else { return Vec::new() };
    let (first, second, items) = match provider {
        Provider::Codex => ("instructions", "tools", "input"),
        Provider::Antigravity => ("systemInstruction", "tools", "contents"),
        Provider::Claude => ("tools", "system", "messages"),
    };
    let model = body
        .get("model")
        .map(Json::py_str)
        .unwrap_or_else(|| "None".into());
    let mut running = Sha256::new();
    running.update(format!("{provider}\n{model}\n").as_bytes());
    let items = body.get(items);
    let mut chain = Vec::with_capacity(
        2 + match items {
            Some(Json::Array(a)) => a.len(),
            Some(Json::Object(o)) => o.len(),
            Some(Json::Str(s)) => s.chars().count(),
            _ => 0,
        },
    );
    let mut size = 0usize;
    let mut piece = String::new();
    let mut mark_piece = |piece: &mut String| {
        running.update(piece.as_bytes());
        running.update(b"\n");
        size += piece.len();
        let full = running.clone().finalize();
        let mut mark = [0u8; 8];
        mark.copy_from_slice(&full[..8]);
        chain.push((mark, size as f64 / 4.0));
        piece.clear();
    };
    for key in [first, second] {
        json::dump(
            body.get(key).unwrap_or(&Json::Null),
            &mut piece,
            Some("cache_control"),
        );
        mark_piece(&mut piece);
    }
    // Python list() iterates string characters and object keys as individual strings.
    match items {
        Some(Json::Array(a)) => {
            for item in a {
                json::dump(item, &mut piece, Some("cache_control"));
                mark_piece(&mut piece);
            }
        }
        Some(Json::Str(s)) => {
            for c in s.chars() {
                json::dump_str(c.encode_utf8(&mut [0; 4]), &mut piece);
                mark_piece(&mut piece);
            }
        }
        Some(Json::Object(o)) => {
            for key in o.keys() {
                json::dump_str(key, &mut piece);
                mark_piece(&mut piece);
            }
        }
        _ => {}
    }
    chain
}

/// What a prompt of this size costs a donor that already has `cached` tokens of it cached.
pub fn request_cost(cfg: &Config, size: f64, cached: f64) -> f64 {
    MIN_REQUEST_TOKENS.max(size - cfg.cache_affinity * (1.0 - CACHE_WEIGHT) * size.min(cached))
}

/// A consumer request that passed every check, ready to queue.
#[derive(Clone)]
pub struct Vetted {
    /// The checked, capped body, parsed.
    pub parsed: Object,
    /// The gateway's re-encoding of it: what the donor and provider receive.
    pub body: Vec<u8>,
    /// Allowlisted headers to forward (Codex gets `accept: text/event-stream` if it sent none).
    pub headers: Vec<(String, String)>,
    /// What the policy changed, for `X-Relay-Adjusted`.
    pub adjusted: Vec<String>,
    /// Signs of a request outside an agent session, to flag (not refuse).
    pub anomalies: Vec<&'static str>,
    /// The model, for events.
    pub model: String,
}

impl fmt::Debug for Vetted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vetted")
            .field("body_len", &self.body.len())
            .field("model", &self.model)
            .field("adjusted", &self.adjusted)
            .finish_non_exhaustive()
    }
}

/// Every check `Handler.consumer_request` makes on a signed request, in the same order and
/// with the same refusals: endpoint, client, encoding, body, model family, policy, headers.
/// Signatures, budgets and routing are not part of this.
///
/// `upstream_path` is the provider path with its query (`/v1/messages?beta=true`).
pub fn vet_request(
    cfg: &Config,
    provider: Provider,
    upstream_path: &str,
    headers: &(impl Headers + ?Sized),
    body: &[u8],
) -> Result<Vetted, Refused> {
    let s = spec::spec(provider);
    if body.len() > MAX_BODY {
        return Err(Refused::new(413, "Request too large", "size"));
    }
    let (path, query) = spec::split_query(upstream_path);
    if !s.path_allowed(path, query) {
        return Err(Refused::new(404, "Endpoint not relayed", "path"));
    }
    if !client_allowed(cfg, provider, headers) {
        return Err(Refused::new(
            403,
            format!("This route only serves the {} client.", s.name),
            "client",
        ));
    }
    if headers
        .header("content-encoding")
        .is_some_and(|v| !v.is_empty())
    {
        return Err(Refused::new(
            415,
            "Compressed request bodies are not accepted",
            "encoding",
        ));
    }
    let (mut parsed, _) = canonical_body(body).map_err(|_| {
        Refused::new(
            400,
            "Body must be one JSON object without duplicate keys",
            "body",
        )
    })?;
    if provider == Provider::Antigravity {
        let (model, _) = spec::antigravity_route(path, query)
            .ok_or_else(|| Refused::new(404, "Endpoint not relayed", "path"))?;
        if parsed
            .get("model")
            .is_some_and(|m| m.as_str() != Some(model))
        {
            return Err(Refused::new(
                400,
                "Model does not match the endpoint",
                "model",
            ));
        }
        parsed.insert("model", Json::Str(model.to_owned()));
    }
    let model = parsed.get("model").cloned();
    if !model_allowed(provider, model.as_ref()) {
        let shown = model
            .as_ref()
            .map(Json::py_str)
            .unwrap_or_else(|| "None".into());
        return Err(Refused::new(
            400,
            format!(
                "{} through Agent Relay can only use {} models, not {}.",
                s.name,
                s.family,
                py_repr_str(py_prefix(&shown, 60))
            ),
            "model",
        ));
    }
    let adjusted = apply_policy(cfg, provider, path, &mut parsed)?;
    let out = Json::Object(parsed.clone()).dumps().into_bytes();
    let mut forward = clean_headers(provider, headers)
        .ok_or_else(|| Refused::new(400, "Malformed header", "header"))?;
    let anomalies = anomalies(provider, path, headers, &parsed);
    // A missing thinkingLevel must still constrain the donor's catalog fallback. This
    // internal job header is never accepted from clients or sent to Google.
    if provider == Provider::Antigravity && effort_rank(&cfg.max_effort).is_some() {
        forward.push(("x-relay-max-effort".into(), cfg.max_effort.clone()));
    }
    if provider == Provider::Codex && !forward.iter().any(|(k, _)| k == "accept") {
        forward.push(("accept".into(), "text/event-stream".into()));
    }
    Ok(Vetted {
        parsed,
        body: out,
        headers: forward,
        adjusted,
        anomalies,
        model: model.as_ref().map(Json::py_str).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    fn cfg(max_effort: &str, max_output_tokens: u64) -> Config {
        Config {
            max_effort: max_effort.into(),
            max_output_tokens,
            ..Default::default()
        }
    }

    #[test]
    fn canonical_prefix_marks_skip_nested_cache_controls() {
        let raw = r#"{"model":"m","tools":[{"cache_control":{},"x":1.5}],"input":[{"z":[{"cache_control":1}],"a":"😀"}]}"#;
        let (body, _) = canonical_body(raw.as_bytes()).unwrap();
        let mut bytes = String::from("codex\nm\n");
        let mut size = 0;
        let mut expected = Vec::new();
        for part in ["null", r#"[{"x":1.5}]"#, r#"{"z":[{}],"a":"\ud83d\ude00"}"#] {
            bytes.push_str(part);
            bytes.push('\n');
            size += part.len();
            let hash = Sha256::digest(bytes.as_bytes());
            let mark: Mark = hash[..8].try_into().unwrap();
            expected.push((mark, size as f64 / 4.0));
        }
        assert_eq!(prefix_chain(Provider::Codex, Some(&body)), expected);
        let marks = |raw: &str| {
            let (body, _) = canonical_body(raw.as_bytes()).unwrap();
            prefix_chain(Provider::Codex, Some(&body))
        };
        let array = marks(r#"{"input":["a","😀"]}"#);
        assert_eq!(marks(r#"{"input":"a😀"}"#), array);
        assert_eq!(marks(r#"{"input":{"a":0,"😀":1}}"#), array);
    }

    #[test]
    fn count_tokens_drops_messages_only_fields() {
        let raw = br#"{"model":"claude-sonnet-4","messages":[],"max_tokens":64,"metadata":{"user_id":"fixture"},"context_management":{"edits":[]}}"#;
        let (mut body, _) = canonical_body(raw).unwrap();
        let messages = body.clone();
        apply_policy(
            &cfg("", 0),
            Provider::Claude,
            "/v1/messages/count_tokens",
            &mut body,
        )
        .unwrap();
        for field in ["max_tokens", "metadata", "context_management"] {
            assert!(!body.contains_key(field), "{field}");
        }
        let mut normal = messages.clone();
        apply_policy(&cfg("", 0), Provider::Claude, "/v1/messages", &mut normal).unwrap();
        assert_eq!(normal, messages);
    }

    #[test]
    fn antigravity_tools_thinking_caps_and_sessions() {
        let headers = [("user-agent", "antigravity/cli/1.5.21")];
        let path = "/v1beta/models/gemini-4-neon:streamGenerateContent?alt=sse";

        let forged = [headers[0], ("x-relay-max-effort", "max")];
        let capped = vet_request(
            &cfg("medium", 0),
            Provider::Antigravity,
            path,
            &forged,
            b"{}",
        )
        .unwrap();
        assert_eq!(capped.headers.header("x-relay-max-effort"), Some("medium"));
        let uncapped =
            vet_request(&cfg("", 0), Provider::Antigravity, path, &forged, b"{}").unwrap();
        assert_eq!(uncapped.headers.header("x-relay-max-effort"), None);

        // Valid tools, thinkingLevel capping, thinkingBudget stripping, maxOutputTokens capping, session IDs.
        let body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":999999,"thinkingConfig":{"thinkingLevel":"HIGH","thinkingBudget":8192}},"labels":{"root_cascade_id":"root-1","cascade_id":"sub-2"},"tools":[{"functionDeclarations":[{"name":"read_file"}]},{"googleSearch":{}}]}"#;
        let vetted = vet_request(
            &cfg("medium", 4096),
            Provider::Antigravity,
            path,
            &headers,
            body,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&vetted.body).unwrap();
        assert_eq!(parsed["model"], "gemini-4-neon");
        assert_eq!(parsed["generationConfig"]["maxOutputTokens"], 4096);
        assert_eq!(
            parsed["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );
        assert!(parsed["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none());

        let (obj, _) = canonical_body(&vetted.body).unwrap();
        assert_eq!(
            session_ids(Provider::Antigravity, &headers, Some(&obj)),
            (Some("root-1".into()), Some("sub-2".into()))
        );

        // Invalid thinkingLevel is rejected at the gateway.
        let bogus =
            br#"{"contents":[],"generationConfig":{"thinkingConfig":{"thinkingLevel":"BOGUS"}}}"#;
        let err = vet_request(
            &cfg("high", 4096),
            Provider::Antigravity,
            path,
            &headers,
            bogus,
        )
        .unwrap_err();
        assert_eq!(err.code, 400);

        // Smuggled keys alongside functionDeclarations, non-empty googleSearch, and disallowed tools are refused.
        for bad_tools in [
            br#"{"tools":[{"functionDeclarations":[],"codeExecution":{}}]}"#.as_slice(),
            br#"{"tools":[{"googleSearch":{"extra":true}}]}"#.as_slice(),
            br#"{"tools":[{"urlContext":{}}]}"#.as_slice(),
        ] {
            let err = vet_request(
                &cfg("high", 4096),
                Provider::Antigravity,
                path,
                &headers,
                bad_tools,
            )
            .unwrap_err();
            assert_eq!(err.code, 400);
        }
    }
}
