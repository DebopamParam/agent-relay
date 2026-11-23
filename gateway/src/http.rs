//! Routing and response helpers: `Handler.do_GET`, `do_POST` and `do_DELETE` of server.py,
//! with the same order of checks, status codes, headers and error texts, less the v1
//! protocol, whose paths answer 410 Gone.

use crate::relay::Relay;
use crate::{admin, events};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

/// One request as the handlers see it.
pub struct Req {
    pub method: Method,
    /// The request target as sent, path and query (`self.path` in server.py).
    pub target: String,
    /// The target up to the first `?`.
    pub path: String,
    pub headers: HeaderMap,
    pub peer: SocketAddr,
    pub body: Body,
}

impl Req {
    /// The first value of a header, decoded as Latin-1 as Python's `http.server` does, or "".
    pub fn header(&self, name: &str) -> String {
        header_text(&self.headers, name).unwrap_or_default()
    }

    /// `self.headers.get(name, default)`.
    pub fn header_or(&self, name: &str, default: &str) -> String {
        header_text(&self.headers, name).unwrap_or_else(|| default.to_string())
    }

    /// Every header, for the policy checks (names lower-case, values Latin-1).
    pub fn header_list(&self) -> Vec<(String, String)> {
        self.headers
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), latin1(v.as_bytes())))
            .collect()
    }

    /// The client's address (`Handler.client_ip`). See [`client_ip`].
    pub fn client_ip(&self) -> String {
        client_ip(self.peer, &self.headers)
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

pub fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| latin1(v.as_bytes()))
}

/// The client's address. A direct client is its socket address and its headers are not
/// trusted. Behind a reverse proxy on this machine (Caddy, nginx, a tunnel), the peer is
/// loopback and the proxy's `X-Forwarded-For` (its last entry) names the client, else
/// `CF-Connecting-IP`, as server.py does.
///
/// In the v2 deployment (deploy/compose.yaml) Caddy runs in its own container, so its
/// address is listed in `RELAY_TRUSTED_PROXIES`. From such a peer, and only from it, the
/// gateway believes `X-Real-IP`, which Caddy sets to its `{client_ip}`: the socket address,
/// or behind Cloudflare `CF-Connecting-IP` when the connection came from Cloudflare's
/// published ranges (Caddy's `trusted_proxies`). This function stays the one place that reads
/// them.
pub fn client_ip(peer: SocketAddr, headers: &HeaderMap) -> String {
    let peer_ip = peer.ip().to_canonical();
    let ip = peer_ip.to_string();
    if trusted_proxies().contains(&peer_ip) {
        let real = header_text(headers, "x-real-ip").unwrap_or_default();
        return match real.trim().parse::<std::net::IpAddr>() {
            Ok(r) => r.to_canonical().to_string(),
            Err(_) => ip,
        };
    }
    if ip != "127.0.0.1" && ip != "::1" {
        return ip;
    }
    let forwarded = header_text(headers, "x-forwarded-for").unwrap_or_default();
    let last = forwarded
        .rsplit(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !last.is_empty() {
        return last;
    }
    match header_text(headers, "cf-connecting-ip") {
        Some(cf) if !cf.is_empty() => cf,
        _ => ip,
    }
}

/// `RELAY_TRUSTED_PROXIES`: addresses (comma separated) of reverse proxies whose `X-Real-IP`
/// names the client. Read once.
fn trusted_proxies() -> &'static [std::net::IpAddr] {
    static LIST: std::sync::OnceLock<Vec<std::net::IpAddr>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| parse_proxies(&std::env::var("RELAY_TRUSTED_PROXIES").unwrap_or_default()))
}

fn parse_proxies(text: &str) -> Vec<std::net::IpAddr> {
    text.split(',')
        .filter_map(|p| p.trim().parse::<std::net::IpAddr>().ok())
        .map(|ip| ip.to_canonical())
        .collect()
}

// --- Responses ----------------------------------------------------------------

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// `send_json`: a JSON body (or none), `Cache-Control: no-store`, and extra headers.
pub fn send_json(code: u16, payload: Option<&Value>, extra: &[(&str, String)]) -> Response {
    let body = payload.map(|p| p.to_string()).unwrap_or_default();
    let mut b = Response::builder().status(status(code));
    if payload.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    b = b
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CACHE_CONTROL, "no-store");
    for (k, v) in extra {
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(*k), HeaderValue::try_from(v.as_str())) {
            b = b.header(k, v);
        }
    }
    b.body(Body::from(body)).expect("valid response")
}

pub fn json_ok(code: u16, payload: Value) -> Response {
    send_json(code, Some(&payload), &[])
}

/// `api_error`: Codex reads `error.message`; Claude Code also expects the top-level type. The
/// request body may be unread, so the connection closes.
pub fn api_error(code: u16, message: &str, kind: &str) -> Response {
    let payload = json!({"type": "error", "error": {"message": message, "type": kind}});
    send_json(code, Some(&payload), &[("connection", "close".into())])
}

pub fn not_found() -> Response {
    api_error(404, "Not found", "relay_error")
}

pub fn redirect(location: &str) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .header(header::CONTENT_LENGTH, 0)
        .body(Body::empty())
        .expect("valid response")
}

/// `mimetypes.guess_type` for the files the gateway serves.
fn content_type(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// `send_file`: the file unchanged, with the page security headers.
pub fn send_file(path: &Path) -> Response {
    let Ok(body) = std::fs::read(path) else {
        return not_found();
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let kind = content_type(&name);
    let charset = if kind.starts_with("text") || kind.ends_with("javascript") {
        "; charset=utf-8"
    } else {
        ""
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, format!("{kind}{charset}"))
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CACHE_CONTROL, "no-cache")
        .header(
            "content-security-policy",
            "default-src 'self'; script-src 'self'; \
             style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
             font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; \
             connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        )
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .body(Body::from(body))
        .expect("valid response")
}

// --- Request bodies -------------------------------------------------------------

/// `read_body`: the whole body, or None when it is larger than `limit` or unreadable.
pub async fn read_body(req: &mut Req, limit: usize) -> Option<Bytes> {
    if let Some(len) = header_text(&req.headers, "content-length") {
        match len.trim().parse::<u64>() {
            Ok(n) if n <= limit as u64 => {}
            _ => return None,
        }
    }
    let body = std::mem::replace(&mut req.body, Body::empty());
    axum::body::to_bytes(body, limit).await.ok()
}

/// `json_body`: JSON content type required (415), at most 64 KiB (more reads as `{}`, as in
/// server.py), and an object (400). The error is the response to send as it is.
#[allow(clippy::result_large_err)] // returned once per request, straight to the client
pub async fn json_body(req: &mut Req) -> Result<Map<String, Value>, Response> {
    if !req.header("content-type").starts_with("application/json") {
        return Err(api_error(415, "JSON required", "relay_error"));
    }
    let raw = read_body(req, 64 * 1024).await.unwrap_or_default();
    let raw: &[u8] = if raw.is_empty() { b"{}" } else { &raw };
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(api_error(400, "Body must be a JSON object", "relay_error")),
    }
}

/// Python's `str(value)` of a parsed JSON value (`None`, `True`, `1.5`, `['a']`).
pub fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => policy::json::parse(other.to_string().as_bytes())
            .map(|j| j.py_str())
            .unwrap_or_else(|_| other.to_string()),
    }
}

// --- Admin session ----------------------------------------------------------------

/// The `relay_admin` cookie's value, or "".
pub fn admin_session(req: &Req) -> String {
    for part in req.header("cookie").split(';') {
        let (name, value) = part.trim().split_once('=').unwrap_or((part.trim(), ""));
        if name == "relay_admin" {
            return value.to_string();
        }
    }
    String::new()
}

pub fn is_admin(relay: &Relay, req: &Req) -> bool {
    let sid = admin_session(req);
    relay.lock().admin.valid(&sid, crate::now())
}

// --- Routing ------------------------------------------------------------------------

/// The one handler: every route, in server.py's order.
pub async fn dispatch(
    State(relay): State<Arc<Relay>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let target = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| parts.uri.path().to_string());
    let path = target.split('?').next().unwrap_or("").to_string();
    let req = Req {
        method: parts.method,
        target,
        path,
        headers: parts.headers,
        peer,
        body,
    };
    let mut resp = match req.method {
        Method::GET => get(relay, req).await,
        Method::POST => post(relay, req).await,
        Method::DELETE => admin::delete(relay, req).await,
        _ => send_json(
            501,
            Some(
                &json!({"type": "error", "error": {"message": "Unsupported method", "type": "relay_error"}}),
            ),
            &[("connection", "close".into())],
        ),
    };
    resp.headers_mut()
        .insert(header::SERVER, HeaderValue::from_static("AgentRelay"));
    resp
}

const PAGES: [(&str, &str); 3] = [
    ("/", "index.html"),
    ("/present", "present.html"),
    ("/login", "login.html"),
];

async fn get(relay: Arc<Relay>, req: Req) -> Response {
    let path = req.path.as_str();
    if path == "/health" {
        return json_ok(200, json!({"ok": true}));
    }
    if retired(path) {
        return gone();
    }
    if path == "/login" {
        return send_file(&relay.web.join("login.html"));
    }
    if path == "/auth/admin" {
        // Caddy's forward_auth for the Bugsink and VictoriaLogs pages: admins only.
        return if is_admin(&relay, &req) {
            send_json(204, None, &[])
        } else {
            redirect("/login")
        };
    }
    // The invite page and the download page: public, one page. The invite token rides in
    // the address's fragment, which browsers never send, so it is in no request line.
    if path == "/join" || path.starts_with("/join/") || path == "/get/app" || path == "/get/app/" {
        return send_file(&relay.web.join("join.html"));
    }
    // The `agent-relay-account` skill for people's coding agents: public, as the app it
    // sets up. It holds no address, key or invite.
    if let Some(r) = skill(path) {
        return r;
    }
    let query = req.target.split_once('?').map(|(_, q)| q).unwrap_or("");
    if let Some(r) = crate::releases::get(&relay, path, query).await {
        return r;
    }
    if let Some(name) = path.strip_prefix("/assets/") {
        if !name.contains('/') && !name.starts_with('.') {
            return send_file(&relay.web.join(name));
        }
    }
    if !is_admin(&relay, &req) {
        return if path.starts_with("/api/") {
            api_error(401, "Login required", "relay_error")
        } else {
            redirect("/login")
        };
    }
    if let Some((_, page)) = PAGES.iter().find(|(p, _)| *p == path) {
        return send_file(&relay.web.join(page));
    }
    if let Some(id) = path.strip_prefix("/api/logs/") {
        return crate::logs::download(&relay, id);
    }
    match path {
        "/api/state" => json_ok(200, relay.snapshot()),
        "/api/events" => events::stream(relay, &req),
        _ => not_found(),
    }
}

/// `GET /get/skill` (its `SKILL.md`) and `GET /get/skill/<file>` (its references), as plain
/// text, from the same files `relay skill install` writes.
fn skill(path: &str) -> Option<Response> {
    let rest = path.strip_prefix("/get/skill")?;
    let file = match rest {
        "" | "/" => "SKILL.md",
        r => r.strip_prefix('/')?,
    };
    let Some(text) = protocol::skill::file(file) else {
        return Some(not_found());
    };
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CONTENT_LENGTH, text.len())
            .header(header::CACHE_CONTROL, "no-cache")
            .header("x-content-type-options", "nosniff")
            .header("referrer-policy", "no-referrer")
            .body(Body::from(text))
            .expect("valid response"),
    )
}

/// The paths of the v1 HTTP protocol (setup keys, signed requests, the donor's long poll and
/// the Python scripts), retired in v2: devices join with the app and use `/v2/ws`.
fn retired(path: &str) -> bool {
    matches!(
        path,
        "/v1/enroll"
            | "/v1/whoami"
            | "/v1/responses"
            | "/donor/poll"
            | "/donor/heartbeat"
            | "/get/donor.py"
            | "/get/consumer.py"
    ) || path.starts_with("/anthropic/")
        || path.starts_with("/donor/result/")
}

/// `410 Gone` for a retired v1 path, pointing at the app.
fn gone() -> Response {
    api_error(
        410,
        "This address belonged to Agent Relay v1, which is retired. Install the Agent Relay app: /get/app",
        "relay_error",
    )
}

async fn post(relay: Arc<Relay>, req: Req) -> Response {
    let path = req.path.clone();
    if retired(&path) {
        return gone();
    }
    if path == "/v2/join" {
        return crate::devices::join(relay, req).await;
    }
    if path == "/v2/invite" {
        return crate::people::invite_info(relay, req).await;
    }
    if path == "/v2/logs" {
        return crate::logs::upload(relay, req).await;
    }
    if path == "/api/login" {
        return admin::login(relay, req).await;
    }
    if !is_admin(&relay, &req) {
        return api_error(401, "Login required", "relay_error");
    }
    if path == "/api/logout" {
        return admin::logout(&relay, &req);
    }
    if path.starts_with("/api/donors/") && (path.ends_with("/pause") || path.ends_with("/resume")) {
        return admin::toggle_donor(relay, req).await;
    }
    if path.starts_with("/api/consumers/") && path.ends_with("/limits") {
        return admin::consumer_limits(relay, req).await;
    }
    if path == "/api/invites" {
        return crate::devices::create_invite(relay, req).await;
    }
    if path == "/api/min-version" {
        return crate::devices::set_min_version(relay, req).await;
    }
    if path == "/api/models" {
        return crate::people::set_models(relay, req).await;
    }
    if path == "/api/test-error" {
        return test_error(&req);
    }
    if let Some(id) = path
        .strip_prefix("/api/devices/")
        .and_then(|r| r.strip_suffix("/logs"))
    {
        let id = id.to_string();
        return crate::logs::ask(relay, &id).await;
    }
    if let Some(id) = path
        .strip_prefix("/api/devices/")
        .and_then(|r| r.strip_suffix("/shares"))
    {
        let id = id.to_string();
        return crate::people::set_shares(relay, req, &id).await;
    }
    not_found()
}

/// `POST /api/test-error`: the admin checks error reporting. The gateway reports an error
/// with a fresh request id (also in a log line), so it can be found in Bugsink and
/// VictoriaLogs alike.
fn test_error(req: &Req) -> Response {
    if !req.header("content-type").starts_with("application/json") {
        return api_error(415, "JSON required", "relay_error");
    }
    let rid = protocol::new_request_id();
    tracing::info!(event = "test_error", rid = rid.as_str());
    let event_id = crate::obs::capture(
        "Test error from the dashboard",
        Some(&rid),
        &[("kind", "test")],
    );
    crate::obs::flush(5);
    json_ok(
        200,
        json!({"rid": rid, "event_id": event_id, "errors": crate::obs::enabled()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies() {
        let list = parse_proxies(" 172.30.53.10, ::ffff:10.0.0.1 ,nonsense,");
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].to_string(), "10.0.0.1");
    }
}
