//! Stand-ins for the providers: Codex Responses at `/responses` and Claude Messages at
//! `/v1/messages`. `GET /` (any path) lists what they saw, as JSON.
//!
//! [`Upstream`] answers every request with a short streamed `RELAY_OK` and rate-limit headers
//! like the real backends; the 5-hour use rises a point per request so shares run out. The
//! request body picks a few other answers:
//!
//! | Codex `client_metadata.relay_test` | Claude `metadata.user_id` | Answer |
//! | --- | --- | --- |
//! | `limit-reset` | | Codex 429 with a structured relative reset |
//! | `overloaded` | | provider 529 |
//! | `truncated` / `stream-error` | | EOF or an error after deltas |
//! | `limit` | `relay_test:limit` | 429 usage limit, no `retry-after` |
//! | `limit-retry` | `relay_test:limit-retry` | 429 with `retry-after: 120` |
//! | `slow` | | the usual answer after 21 s |
//! | `slow-stream` | | the answer in five pieces 1.5 s apart |
//!
//! A login whose token holds `expired` gets a 401.
//!
//! [`Fanout`] is scripted for sub-agents: a main thread whose prompt holds `FANOUT=<n>` is told
//! to spawn n sub-agents, and a sub-agent (`SUBTASK <k>`) to run one tool, then answer. Its
//! Codex answers stay open [`CODEX_LINGER`] after their last event, as the real backend's do.

use crate::http::{serve, Request, Responder};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long `slow` holds its answer: longer than the gateway once waited for a donor to pick
/// a request up before calling it offline.
pub const SLOW_SECONDS: u64 = 21;
/// The gap between the pieces of a `slow-stream` answer.
pub const SLOW_STREAM_GAP: Duration = Duration::from_millis(1500);
/// The pieces of a `slow-stream` answer.
pub const SLOW_STREAM_PIECES: [&str; 5] = ["RE", "LAY", "_", "O", "K"];
/// How long the [`Fanout`] Codex answer stays open after `response.completed`.
pub const CODEX_LINGER: Duration = Duration::from_millis(300);
/// The `retry-after` of `limit-retry`, in seconds.
pub const RETRY_AFTER: u64 = 120;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 32 random hex digits, as `uuid4().hex`.
pub fn hex_id() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An event stream: the head, then `event` per event.
struct Stream<'a> {
    out: &'a mut Responder,
    seq: Option<u64>,
}

impl<'a> Stream<'a> {
    fn open(out: &'a mut Responder, limits: &[(String, String)], numbered: bool) -> Stream<'a> {
        let mut head: Vec<(&str, &str)> = vec![("Content-Type", "text/event-stream")];
        head.extend(limits.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let _ = out.head(200, &head);
        Stream {
            out,
            seq: numbered.then_some(0),
        }
    }

    fn event(&mut self, kind: &str, values: Value) {
        let mut data = Map::new();
        data.insert("type".into(), json!(kind));
        if let Some(seq) = self.seq.as_mut() {
            data.insert("sequence_number".into(), json!(*seq));
            *seq += 1;
        }
        if let Value::Object(values) = values {
            data.extend(values);
        }
        let line = format!("event: {kind}\ndata: {}\n\n", Value::Object(data));
        let _ = self.out.write(line.as_bytes());
    }
}

fn header_list(req: &Request) -> String {
    req.headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn pairs(list: &[(&str, String)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn reply_json(out: &mut Responder, status: u16, limits: &[(String, String)], body: &Value) {
    let head: Vec<(&str, &str)> = limits
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    out.json(status, &head, body);
}

// --- The plain stand-in -------------------------------------------------------------------

/// The stand-in of the end-to-end test, the compose drill and the app smoke test.
pub struct Upstream {
    seen: Mutex<Vec<Value>>,
    pub port: u16,
}

impl Upstream {
    /// Serves on `127.0.0.1:port` (0: any free port).
    pub fn start(port: u16) -> std::io::Result<Arc<Upstream>> {
        Self::start_on("127.0.0.1", port)
    }

    pub fn start_on(host: &str, port: u16) -> std::io::Result<Arc<Upstream>> {
        let slot: Arc<Mutex<Option<Arc<Upstream>>>> = Arc::default();
        let found = slot.clone();
        let port = serve(
            host,
            port,
            Arc::new(move |req, out: &mut Responder| {
                let me = found.lock().unwrap().clone();
                if let Some(me) = me {
                    me.handle(req, out);
                }
            }),
        )?;
        let me = Arc::new(Upstream {
            seen: Mutex::default(),
            port,
        });
        *slot.lock().unwrap() = Some(me.clone());
        Ok(me)
    }

    /// Every request so far: `path`, `authorization`, `account`, `session_id`, `beta`,
    /// `all_headers`, `model` and `body`.
    pub fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn handle(&self, req: Request, out: &mut Responder) {
        if req.method != "POST" {
            out.json(200, &[], &Value::Array(self.seen()));
            return;
        }
        let data: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let auth = req.header("authorization").unwrap_or("").to_string();
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(json!({
                "path": req.target,
                "authorization": req.header("authorization"),
                "account": req.header("chatgpt-account-id"),
                "session_id": req.header("session_id").or(req.header("x-claude-code-session-id")),
                "beta": req.header("anthropic-beta"),
                "all_headers": header_list(&req),
                "model": data.get("model"),
                "body": data,
            }));
            if req.target.starts_with("/v1/messages") {
                seen.iter()
                    .filter(|s| s["path"].as_str().unwrap_or("").starts_with("/v1/messages"))
                    .count()
            } else {
                seen.iter()
                    // Failed fixture calls spend no tokens and must not advance the meter.
                    .filter(|s| {
                        s["authorization"].as_str().unwrap_or("") == auth
                            && !matches!(
                                s["body"]["client_metadata"]["relay_test"].as_str(),
                                Some(
                                    "limit-retry"
                                        | "limit-reset"
                                        | "overloaded"
                                        | "truncated"
                                        | "stream-error"
                                )
                            )
                    })
                    .count()
            }
        };
        if auth.contains("expired") {
            let body = json!({"error": {"type": "invalid_token", "message": "token expired"}});
            out.json(401, &[], &body);
            return;
        }
        let test = data["client_metadata"]["relay_test"].as_str().unwrap_or("");
        if test == "slow" {
            std::thread::sleep(Duration::from_secs(SLOW_SECONDS));
        }
        if req.path() == "/v1/messages/count_tokens" {
            if ["max_tokens", "metadata", "context_management"]
                .iter()
                .any(|k| data.get(k).is_some())
            {
                out.json(400, &[], &json!({"error":{"type":"invalid_request_error"}}));
            } else {
                out.json(200, &[], &json!({"input_tokens":12}));
            }
        } else if req.target.starts_with("/v1/messages") {
            messages(&data, n, out);
        } else {
            responses(&data, n, test, out);
        }
    }
}

fn responses(data: &Value, n: usize, test: &str, out: &mut Responder) {
    let t = now();
    let mut limits = pairs(&[
        (
            "x-codex-primary-used-percent",
            format!("{:.1}", 14.0 + n as f64 - 1.0),
        ),
        ("x-codex-secondary-used-percent", "37.0".into()),
        ("x-codex-primary-reset-at", (t + 3600).to_string()),
        ("x-codex-secondary-reset-at", (t + 86400).to_string()),
    ]);
    if test == "overloaded" {
        out.json(
            529,
            &[("x-codex-secondary-used-percent", "100")],
            &json!({"error":{"type":"overloaded_error"}}),
        );
        return;
    }
    if matches!(test, "limit" | "limit-retry" | "limit-reset") {
        let mut body = json!({"error": {"type": "usage_limit_reached", "message": "limit"}});
        if test == "limit-retry" {
            limits.push(("retry-after".into(), RETRY_AFTER.to_string()));
        } else if test == "limit-reset" {
            body["error"]["resets_in_seconds"] = json!(217);
        }
        reply_json(out, 429, &limits, &body);
        return;
    }
    let (pieces, gap): (&[&str], Duration) = if test == "slow-stream" {
        (&SLOW_STREAM_PIECES, SLOW_STREAM_GAP)
    } else {
        (&["RELAY", "_OK"], Duration::from_millis(50))
    };
    let mut s = Stream::open(out, &limits, true);
    let rid = format!("resp_{}", hex_id());
    let text = "RELAY_OK";
    let item_id = format!("msg_{rid}");
    let item = json!({"id": item_id, "type": "message", "role": "assistant", "status": "completed",
                      "content": [{"type": "output_text", "text": text, "annotations": []}]});
    let mut response = json!({"id": rid, "object": "response", "created_at": t,
                              "status": "in_progress", "model": data.get("model"), "output": []});
    s.event("response.created", json!({"response": response}));
    let mut added = item.clone();
    added["status"] = json!("in_progress");
    added["content"] = json!([]);
    s.event(
        "response.output_item.added",
        json!({"output_index": 0, "item": added}),
    );
    s.event(
        "response.content_part.added",
        json!({"output_index": 0, "content_index": 0, "item_id": item_id,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
    );
    for piece in pieces {
        std::thread::sleep(gap);
        s.event(
            "response.output_text.delta",
            json!({"output_index": 0, "content_index": 0, "item_id": item_id, "delta": piece}),
        );
    }
    if test == "truncated" {
        return;
    }
    if test == "stream-error" {
        s.event(
            "response.failed",
            json!({"response":{"error":{"code":"server_error"}}}),
        );
        return;
    }
    s.event(
        "response.output_text.done",
        json!({"output_index": 0, "content_index": 0, "item_id": item_id, "text": text}),
    );
    s.event(
        "response.content_part.done",
        json!({"output_index": 0, "content_index": 0, "item_id": item_id, "part": item["content"][0]}),
    );
    s.event(
        "response.output_item.done",
        json!({"output_index": 0, "item": item}),
    );
    response["status"] = json!("completed");
    response["output"] = json!([item]);
    response["usage"] = json!({"input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1024},
                               "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 0},
                               "total_tokens": 1230});
    s.event("response.completed", json!({"response": response}));
}

fn messages(data: &Value, n: usize, out: &mut Responder) {
    let t = now();
    let mut limits = pairs(&[
        ("anthropic-ratelimit-unified-status", "allowed".into()),
        (
            "anthropic-ratelimit-unified-5h-utilization",
            format!("{:.2}", 0.08 + (n as f64 - 1.0) / 100.0),
        ),
        (
            "anthropic-ratelimit-unified-5h-reset",
            (t + 3600).to_string(),
        ),
        ("anthropic-ratelimit-unified-7d-utilization", "0.21".into()),
        (
            "anthropic-ratelimit-unified-7d-reset",
            (t + 86400).to_string(),
        ),
    ]);
    let user = data["metadata"]["user_id"].as_str().unwrap_or("");
    if user == "relay_test:limit" || user == "relay_test:limit-retry" {
        limits[0].1 = "rejected".into();
        if user.ends_with("-retry") {
            limits.push(("retry-after".into(), RETRY_AFTER.to_string()));
        }
        let body =
            json!({"type": "error", "error": {"type": "rate_limit_error", "message": "limit"}});
        reply_json(out, 429, &limits, &body);
        return;
    }
    let mut s = Stream::open(out, &limits, false);
    s.event(
        "message_start",
        json!({"message": {
            "id": format!("msg_{}", hex_id()), "type": "message", "role": "assistant",
            "model": data.get("model"), "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 12, "cache_creation_input_tokens": 200,
                      "cache_read_input_tokens": 1800, "output_tokens": 1}}}),
    );
    s.event(
        "content_block_start",
        json!({"index": 0, "content_block": {"type": "text", "text": ""}}),
    );
    for piece in ["RELAY", "_OK"] {
        std::thread::sleep(Duration::from_millis(50));
        s.event(
            "content_block_delta",
            json!({"index": 0, "delta": {"type": "text_delta", "text": piece}}),
        );
    }
    s.event("content_block_stop", json!({"index": 0}));
    s.event(
        "message_delta",
        json!({"delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 25}}),
    );
    s.event("message_stop", json!({}));
}

// --- The scripted stand-in for sub-agents -------------------------------------------------

/// What the sub-agent model of each provider is (odd-numbered sub-agents ask for it).
pub const SUB_MODEL_CODEX: &str = "gpt-6-astra";
pub const SUB_MODEL_CLAUDE: &str = "haiku";

/// The stand-in of the fan-out test.
pub struct Fanout {
    seen: Mutex<Vec<Value>>,
    count: Mutex<HashMap<String, u64>>,
    done: Mutex<HashMap<String, HashSet<u64>>>,
    done_cv: Condvar,
    pub port: u16,
}

/// Every string in a JSON value, in order.
fn strings<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
    match node {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
        Value::Object(o) => o.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// The digits right after the first `prefix` in `text`.
fn number_after(text: &str, prefix: &str) -> Option<u64> {
    let mut rest = text;
    while let Some(at) = rest.find(prefix) {
        let tail = &rest[at + prefix.len()..];
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            return digits.parse().ok();
        }
        rest = tail;
    }
    None
}

/// The Codex agent name in `client_metadata` (`agent_name\W+([\w/]+)`).
fn agent_name(meta: &str) -> Option<String> {
    let at = meta.find("agent_name")?;
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let tail = meta[at + "agent_name".len()..].trim_start_matches(|c: char| !word(c));
    let name: String = tail.chars().take_while(|c| word(*c) || *c == '/').collect();
    (!name.is_empty()).then_some(name)
}

impl Fanout {
    pub fn start(port: u16) -> std::io::Result<Arc<Fanout>> {
        let slot: Arc<Mutex<Option<Arc<Fanout>>>> = Arc::default();
        let found = slot.clone();
        let port = serve(
            "127.0.0.1",
            port,
            Arc::new(move |req, out: &mut Responder| {
                let me = found.lock().unwrap().clone();
                if let Some(me) = me {
                    me.handle(req, out);
                }
            }),
        )?;
        let me = Arc::new(Fanout {
            seen: Mutex::default(),
            count: Mutex::default(),
            done: Mutex::default(),
            done_cv: Condvar::new(),
            port,
        });
        *slot.lock().unwrap() = Some(me.clone());
        Ok(me)
    }

    /// Every request so far: `provider`, `path`, `cred`, `account`, `session`, `role`
    /// (`main`, `sub` or `side`), `task` and `model`.
    pub fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }

    fn handle(&self, req: Request, out: &mut Responder) {
        if req.method != "POST" {
            out.json(200, &[], &Value::Array(self.seen()));
            return;
        }
        let data: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let claude = req.target.starts_with("/v1/messages");
        let convo = if claude {
            &data["messages"]
        } else {
            &data["input"]
        };
        let mut said = Vec::new();
        strings(convo, &mut said);
        let said = said.join(" ");
        let mut fan = number_after(&said, "FANOUT=");
        // The main thread quotes the prompts it wrote.
        let mut sub = if fan.is_some() {
            None
        } else {
            number_after(&said, "SUBTASK ")
        };
        let items = convo.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let (session, answered) = if claude {
            let answered = items.iter().any(|m| {
                m["content"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"))
            });
            (req.header("x-claude-code-session-id"), answered)
        } else {
            let answered = items.iter().any(|i| {
                i["type"]
                    .as_str()
                    .is_some_and(|t| t.ends_with("_call_output"))
            });
            if let Some(agent) = agent_name(&data["client_metadata"].to_string()) {
                if agent.trim_matches('/') != "root" {
                    // A sub-agent, whatever history it inherited.
                    sub = number_after(&agent, "sub_").or(sub);
                    fan = None;
                }
            }
            let session = req.header("session-id").or(req.header("session_id"));
            (session, answered)
        };
        let session = session.unwrap_or("").to_string();
        let cred = req
            .header("authorization")
            .unwrap_or("")
            .trim_start_matches("Bearer ")
            .to_string();
        let n = {
            let mut count = self.count.lock().unwrap();
            let n = count.entry(cred.clone()).or_insert(0);
            *n += 1;
            *n
        };
        let role = if sub.is_some() {
            "sub"
        } else if fan.is_some() {
            "main"
        } else {
            "side"
        };
        self.seen.lock().unwrap().push(json!({
            "provider": if claude { "claude" } else { "codex" }, "path": req.target, "cred": cred,
            "account": req.header("chatgpt-account-id"), "session": session, "role": role,
            "task": sub, "model": data.get("model"),
        }));
        std::thread::sleep(Duration::from_millis(300)); // long enough for sub-agents to overlap
        if claude {
            self.messages(&req, &data, n, fan, sub, answered, out);
        } else {
            self.codex(&data, n, fan, sub, answered, items, &session, out);
        }
        if let (Some(task), true) = (sub, answered) {
            self.done
                .lock()
                .unwrap()
                .entry(session)
                .or_default()
                .insert(task);
            self.done_cv.notify_all();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn messages(
        &self,
        req: &Request,
        data: &Value,
        n: u64,
        fan: Option<u64>,
        sub: Option<u64>,
        answered: bool,
        out: &mut Responder,
    ) {
        let t = now();
        let limits = pairs(&[
            ("anthropic-ratelimit-unified-status", "allowed".into()),
            (
                "anthropic-ratelimit-unified-5h-utilization",
                format!("{:.4}", (8.0 + n as f64 * 0.05) / 100.0),
            ),
            (
                "anthropic-ratelimit-unified-5h-reset",
                (t + 3600).to_string(),
            ),
            ("anthropic-ratelimit-unified-7d-utilization", "0.21".into()),
            (
                "anthropic-ratelimit-unified-7d-reset",
                (t + 86400).to_string(),
            ),
        ]);
        if req.target.contains("count_tokens") {
            reply_json(out, 200, &limits, &json!({"input_tokens": 100}));
            return;
        }
        let tools: Vec<&str> = data["tools"]
            .as_array()
            .map(|t| t.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default();
        let spawn = ["Agent", "Task"].into_iter().find(|t| tools.contains(t));
        let tool_use = |name: &str, input: Value| json!({"type": "tool_use", "id": format!("toolu_{}", &hex_id()[..20]), "name": name, "input": input});
        let blocks: Vec<Value> = match (sub, fan) {
            (Some(k), _) if !answered && tools.contains(&"Bash") => vec![tool_use(
                "Bash",
                json!({"command": format!("echo sub {k}"), "description": "Echo the task number"}),
            )],
            (Some(k), _) => vec![json!({"type": "text", "text": format!("SUB_DONE {k}")})],
            (None, Some(f)) if !answered && spawn.is_some() => (1..=f)
                .map(|k| {
                    let mut input = json!({"description": format!("Sub task {k}"),
                                           "prompt": format!("SUBTASK {k}: run the echo and report."),
                                           "subagent_type": "general-purpose"});
                    if k % 2 == 1 {
                        input["model"] = json!(SUB_MODEL_CLAUDE);
                    }
                    tool_use(spawn.unwrap_or("Agent"), input)
                })
                .collect(),
            (None, f) => vec![json!({"type": "text",
                                     "text": if f.is_some() { "ALL_DONE" } else { "RELAY_OK" }})],
        };
        let stop = if blocks[0]["type"] == "tool_use" {
            "tool_use"
        } else {
            "end_turn"
        };
        let usage = json!({"input_tokens": 12, "cache_creation_input_tokens": 200,
                           "cache_read_input_tokens": 1800, "output_tokens": 25});
        if data["stream"] != json!(true) {
            let body = json!({"id": format!("msg_{}", hex_id()), "type": "message", "role": "assistant",
                              "model": data.get("model"), "content": blocks, "stop_reason": stop,
                              "stop_sequence": null, "usage": usage});
            reply_json(out, 200, &limits, &body);
            return;
        }
        let mut s = Stream::open(out, &limits, false);
        let mut first = usage.clone();
        first["output_tokens"] = json!(1);
        s.event(
            "message_start",
            json!({"message": {"id": format!("msg_{}", hex_id()), "type": "message",
                               "role": "assistant", "model": data.get("model"), "content": [],
                               "stop_reason": null, "stop_sequence": null, "usage": first}}),
        );
        for (i, block) in blocks.iter().enumerate() {
            if block["type"] == "text" {
                s.event(
                    "content_block_start",
                    json!({"index": i, "content_block": {"type": "text", "text": ""}}),
                );
                s.event(
                    "content_block_delta",
                    json!({"index": i, "delta": {"type": "text_delta", "text": block["text"]}}),
                );
            } else {
                let mut start = block.clone();
                start["input"] = json!({});
                s.event(
                    "content_block_start",
                    json!({"index": i, "content_block": start}),
                );
                s.event(
                    "content_block_delta",
                    json!({"index": i, "delta": {"type": "input_json_delta",
                                                  "partial_json": block["input"].to_string()}}),
                );
            }
            s.event("content_block_stop", json!({"index": i}));
        }
        s.event(
            "message_delta",
            json!({"delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 25}}),
        );
        s.event("message_stop", json!({}));
    }

    #[allow(clippy::too_many_arguments)]
    fn codex(
        &self,
        data: &Value,
        n: u64,
        fan: Option<u64>,
        sub: Option<u64>,
        answered: bool,
        convo: &[Value],
        session: &str,
        out: &mut Responder,
    ) {
        let t = now();
        let limits = pairs(&[
            (
                "x-codex-primary-used-percent",
                format!("{:.2}", 14.0 + n as f64 * 0.05),
            ),
            ("x-codex-secondary-used-percent", "37.0".into()),
            ("x-codex-primary-reset-at", (t + 3600).to_string()),
            ("x-codex-secondary-reset-at", (t + 86400).to_string()),
        ]);
        // Codex lists its tools in namespaces, inside the input.
        let mut spaces: HashMap<String, Value> = HashMap::new();
        for ns in convo.iter().filter_map(|i| i["tools"].as_array()).flatten() {
            for tool in ns["tools"].as_array().into_iter().flatten() {
                if let Some(name) = tool["name"].as_str() {
                    spaces.insert(name.to_string(), ns["name"].clone());
                }
            }
        }
        let short = || hex_id()[..24].to_string();
        let say = |text: String| {
            json!({"id": format!("msg_{}", short()), "type": "message", "role": "assistant",
                   "status": "completed",
                   "content": [{"type": "output_text", "text": text, "annotations": []}]})
        };
        let items: Vec<Value> = match (sub, fan) {
            (Some(k), _) if !answered && spaces.contains_key("exec") => vec![json!({
                "type": "custom_tool_call", "id": format!("ctc_{}", short()), "status": "completed",
                "call_id": format!("call_{}", short()), "name": "exec",
                "input": format!("text(\"sub {k}\");")})],
            (Some(k), _) => vec![say(format!("SUB_DONE {k}"))],
            (None, Some(f)) if !answered && spaces.contains_key("spawn_agent") => (1..=f)
                .map(|k| {
                    let mut args = json!({"task_name": format!("sub_{k}"), "fork_turns": "none",
                                          "message": format!("SUBTASK {k}: run the echo and report.")});
                    if k % 2 == 1 {
                        args["model"] = json!(SUB_MODEL_CODEX);
                    }
                    json!({"type": "function_call", "id": format!("fc_{}", short()),
                           "status": "completed", "call_id": format!("call_{}", short()),
                           "name": "spawn_agent", "namespace": spaces["spawn_agent"],
                           "arguments": args.to_string()})
                })
                .collect(),
            (None, Some(f)) => {
                // The main thread ends the run, so hold its answer until its sub-agents are done.
                let done = self.done.lock().unwrap();
                let _ = self
                    .done_cv
                    .wait_timeout_while(done, Duration::from_secs(60), |d| {
                        d.get(session).map_or(0, HashSet::len) < f as usize
                    });
                vec![say("ALL_DONE".into())]
            }
            (None, None) => vec![say("RELAY_OK".into())],
        };
        let mut s = Stream::open(out, &limits, true);
        let mut response = json!({"id": format!("resp_{}", hex_id()), "object": "response",
                                  "created_at": t, "status": "in_progress",
                                  "model": data.get("model"), "output": []});
        s.event("response.created", json!({"response": response}));
        for (i, item) in items.iter().enumerate() {
            let mut added = item.clone();
            added["status"] = json!("in_progress");
            s.event(
                "response.output_item.added",
                json!({"output_index": i, "item": added}),
            );
            s.event(
                "response.output_item.done",
                json!({"output_index": i, "item": item}),
            );
        }
        response["status"] = json!("completed");
        response["output"] = json!(items);
        response["usage"] = json!({"input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1024},
                                   "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 0},
                                   "total_tokens": 1230});
        s.event("response.completed", json!({"response": response}));
        // The real backend often ends the stream a moment after its last event; Codex hangs up
        // as soon as `response.completed` arrives.
        std::thread::sleep(CODEX_LINGER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_and_agent_names_are_read_as_the_python_regexes_did() {
        assert_eq!(number_after("go FANOUT=6 now", "FANOUT="), Some(6));
        assert_eq!(
            number_after("SUBTASK x SUBTASK 12: run", "SUBTASK "),
            Some(12)
        );
        assert_eq!(number_after("nothing", "FANOUT="), None);
        let meta = json!({"x-codex-agent": "{\"agent_name\": \"/root/sub_3\"}"}).to_string();
        assert_eq!(agent_name(&meta).as_deref(), Some("root/sub_3"));
        assert_eq!(number_after("root/sub_3", "sub_"), Some(3));
        assert_eq!(
            agent_name(r#"{"agent_name":"/root"}"#).as_deref(),
            Some("root")
        );
    }
}
