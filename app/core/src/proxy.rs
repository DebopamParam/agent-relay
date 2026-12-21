//! The local proxy on 127.0.0.1, as `consumer.py`'s signing proxy: Codex and Claude Code
//! talk to it with a local key, and it sends their requests to the pool over the device's
//! socket. The device key never leaves this process; the local key is only good on this
//! machine.
//!
//! - `POST /v1/responses` → Codex `/responses`;
//! - `POST /anthropic/<path>?<query>` → Claude `/<path>` with its query;
//! - `GET /v1/whoami` → 200 with the person while the device is welcome, 401 once the
//!   gateway refused or removed it.
//!
//! Hop-by-hop headers and the local key are dropped; the gateway rebuilds every request
//! from its allowlist anyway.

use crate::config::Paths;
use crate::link::{Event, Link, ReqError};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse as _, Response};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt as _;
use protocol::messages::{MAX_HEADERS, MAX_HEADER_VALUE};
use provider::Provider;
use serde_json::json;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

/// Headers not passed on: hop-by-hop, and the local key the agent sends.
pub const DROP: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "upgrade",
    "proxy-connection",
    "proxy-authorization",
    "content-length",
    "authorization",
    "x-api-key",
    "accept-encoding",
];

pub struct Proxy {
    pub link: Arc<Link>,
    pub key: String,
    pub paths: Paths,
}

/// How long an app on this computer may take to send a request's body.
const BODY_TIMEOUT: Duration = Duration::from_secs(60);

/// Listens on loopback only, never another address.
pub async fn bind(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port)).await
}

pub async fn serve(listener: TcpListener, proxy: Arc<Proxy>) -> io::Result<()> {
    let app = axum::Router::new().fallback(handle).with_state(proxy);
    axum::serve(listener, app).await
}

pub(crate) fn fail(code: u16, message: &str) -> Response {
    let body = json!({"type": "error", "error": {"message": message, "type": "relay_error"}});
    let mut resp = (
        StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
        body.to_string(),
    )
        .into_response();
    resp.headers_mut()
        .insert("content-type", HeaderValue::from_static("application/json"));
    resp
}

/// Adds the request id header (`X-Relay-Request-Id`), so the agent's side can name it too.
fn with_rid(mut resp: Response, rid: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(rid) {
        resp.headers_mut().insert(protocol::REQUEST_ID_HEADER, v);
    }
    resp
}

fn local_key(headers: &HeaderMap) -> String {
    let get = |n: &str| {
        headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let auth = get("authorization");
    let bearer = auth.strip_prefix("Bearer ").unwrap_or("").to_string();
    if bearer.is_empty() {
        get("x-api-key")
    } else {
        bearer
    }
}

/// The headers passed on: no hop-by-hop or key headers, names and values the socket takes,
/// at most [`MAX_HEADERS`].
pub fn pass_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(k, _)| !DROP.contains(&k.as_str()))
        .filter_map(|(k, v)| {
            let name = k.as_str();
            let name_ok = name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
            let value = v.to_str().ok()?;
            let value_ok =
                value.len() <= MAX_HEADER_VALUE && value.bytes().all(|b| (0x20..0x7f).contains(&b));
            (name_ok && value_ok).then(|| (name.to_string(), value.to_string()))
        })
        .take(MAX_HEADERS)
        .collect()
}

async fn handle(State(p): State<Arc<Proxy>>, req: Request) -> Response {
    request(&p.key, Some(&p), None, req).await
}

pub(crate) async fn circle(key: &str, node: &Arc<crate::circle::Node>, req: Request) -> Response {
    request(key, None, Some(node), req).await
}

/// A request's body of at most `most` bytes. None as soon as it is known to be longer, from
/// its given length or by reading: no more of it than that is ever kept. (None too when it
/// breaks off; nobody hears the answer then.)
async fn read_body(headers: &HeaderMap, body: Body, most: usize) -> Option<Bytes> {
    let given = headers.get("content-length");
    let given = given.and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    let mut chunks = body.into_data_stream();
    if given.is_none_or(|n| n <= most) {
        let mut buf = BytesMut::with_capacity(given.unwrap_or(0));
        loop {
            match chunks.next().await {
                None => return Some(buf.freeze()),
                Some(Err(_)) => return None,
                Some(Ok(chunk)) if chunk.len() > most - buf.len() => break,
                Some(Ok(chunk)) => buf.extend_from_slice(&chunk),
            }
        }
    }
    // The answer goes out now. A client that is still sending would lose it to a connection
    // reset if the port closed on it, so the rest is taken in, within limits, and dropped.
    tokio::spawn(tokio::time::timeout(BODY_TIMEOUT, async move {
        let mut left = protocol::frame::MAX_BODY;
        while let Some(Ok(chunk)) = chunks.next().await {
            match left.checked_sub(chunk.len()) {
                Some(rest) => left = rest,
                None => break,
            }
        }
    }));
    None
}

async fn request(
    expected: &str,
    gateway: Option<&Proxy>,
    circle: Option<&Arc<crate::circle::Node>>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    if !crate::web::origin_ok(&parts.headers) {
        return fail(403, "Not for web pages");
    }
    // Only the agent this proxy was started for holds the local key.
    let key = local_key(&parts.headers);
    if !protocol::ct_eq(key.as_bytes(), expected.as_bytes()) {
        return fail(401, "Unknown local key");
    }
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().unwrap_or("").to_string();
    if parts.method == Method::GET && path == "/v1/whoami" {
        if let Some(node) = circle {
            return (
                [("content-type", "application/json")],
                node.whoami().to_string(),
            )
                .into_response();
        }
        return whoami(gateway.expect("gateway proxy")).await;
    }
    let route = match (&parts.method, path.as_str()) {
        (&Method::POST, "/v1/responses") => {
            Some((Provider::Codex, "/responses".to_string(), String::new()))
        }
        (&Method::POST, rest) if rest.starts_with("/antigravity/") => rest
            .strip_prefix("/antigravity")
            .map(|r| (Provider::Antigravity, r.to_string(), query.clone())),
        (&Method::POST, rest) => rest
            .strip_prefix("/anthropic")
            .filter(|r| r.starts_with('/'))
            .map(|r| (Provider::Claude, r.to_string(), query.clone())),
        _ => None,
    };
    let Some((provider, upstream, query)) = route else {
        return fail(404, "Not relayed");
    };
    // One id for the request on every side: this proxy's log, the gateway's (and
    // VictoriaLogs), the donor's, error reports, and the response header.
    let rid = protocol::new_request_id();
    let name = provider.name();
    let (most, too_large) = if circle.is_some() {
        (crate::circle::BODY, crate::circle::TOO_LARGE)
    } else {
        (protocol::frame::MAX_BODY, "Request too large")
    };
    let body = read_body(&parts.headers, body, most);
    let body = match tokio::time::timeout(BODY_TIMEOUT, body).await {
        Ok(Some(body)) => body,
        Ok(None) => {
            crate::say(&format!("✗ {rid}  {name}  request too large"));
            return with_rid(fail(413, too_large), &rid);
        }
        Err(_) => {
            crate::say(&format!("✗ {rid}  {name}  request body never finished"));
            return with_rid(fail(408, "The request body did not arrive in time"), &rid);
        }
    };
    let headers = pass_headers(&parts.headers);
    let is_check = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(crate::account::CHECK_HEADER));
    if let Some(node) = circle {
        let path = if query.is_empty() {
            upstream
        } else {
            format!("{upstream}?{query}")
        };
        return with_rid(node.dispatch(provider, path, headers, body).await, &rid);
    }
    let p = gateway.expect("gateway proxy");
    let started = Instant::now();
    let mut stream = match p
        .link
        .request(provider, upstream, query, headers, body, Some(rid.clone()))
        .await
    {
        Ok(s) => s,
        Err(e) => {
            let (code, message) = match e {
                ReqError::Fatal(f) => (401, f.message()),
                ReqError::NotUser => (
                    403,
                    "This device does not use the pool. Ask the admin for an invite that does."
                        .into(),
                ),
                ReqError::Offline => (502, "Cannot reach the relay gateway".into()),
                ReqError::Unsupported => (
                    501,
                    "This relay gateway does not support Antigravity yet. Ask the admin to update it."
                        .into(),
                ),
            };
            crate::say(&format!("✗ {rid}  {name}  not sent ({code})"));
            return with_rid(fail(code, &message), &rid);
        }
    };
    let (status, meta) = loop {
        match stream.next().await {
            Some(Event::Head { status, meta }) => break (status, meta),
            Some(Event::Data(_)) => continue,
            Some(Event::End(_)) | Some(Event::Abort(_)) | None => {
                crate::say(&format!("✗ {rid}  {name}  dropped before an answer"));
                let resp = match p.link.fatal() {
                    Some(f) => fail(401, &f.message()),
                    None => {
                        crate::obs::capture("The relay gateway dropped a request", Some(&rid));
                        fail(502, "The relay gateway dropped the request")
                    }
                };
                return with_rid(resp, &rid);
            }
        }
    };
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
        .header(protocol::REQUEST_ID_HEADER, rid.as_str());
    for (k, v) in &meta {
        if k.starts_with("relay-") {
            continue;
        }
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(k.as_str()), HeaderValue::from_str(v))
        {
            builder = builder.header(name, value);
        }
    }
    let paths = p.paths.clone();
    let tag = rid.clone();
    // Forward data chunks on a dedicated task so `Event::End(usage)` is still recorded even if a
    // CLI (such as Codex) closes the local HTTP response right after the final SSE completion
    // event before draining EOF. Skip local usage recording for dry-run account check probes.
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(8);
    tokio::spawn(async move {
        while let Some(ev) = stream.next().await {
            match ev {
                Event::Data(d) => {
                    if tx.send(Ok(d)).await.is_err() {
                        // Give the gateway a brief window to deliver the trailing `Event::End`.
                        let deadline =
                            tokio::time::Instant::now() + std::time::Duration::from_secs(2);
                        while let Ok(Some(next)) =
                            tokio::time::timeout_at(deadline, stream.next()).await
                        {
                            if let Event::End(usage) = next {
                                let secs = started.elapsed().as_secs_f64();
                                if !is_check {
                                    crate::say(&format!(
                                        "{} {tag}  {name}  {status}  {secs:.1}s  {} in {} out",
                                        if status == 200 { "✓" } else { "✗" },
                                        usage.input,
                                        usage.output
                                    ));
                                    tokio::task::spawn_blocking(move || {
                                        crate::usage::record(&paths, provider, status, usage, secs)
                                    });
                                }
                                return;
                            }
                            if matches!(next, Event::Abort(_)) {
                                return;
                            }
                        }
                        return;
                    }
                }
                Event::Head { .. } => continue,
                Event::End(usage) => {
                    let secs = started.elapsed().as_secs_f64();
                    if !is_check {
                        crate::say(&format!(
                            "{} {tag}  {name}  {status}  {secs:.1}s  {} in {} out",
                            if status == 200 { "✓" } else { "✗" },
                            usage.input,
                            usage.output
                        ));
                        tokio::task::spawn_blocking(move || {
                            crate::usage::record(&paths, provider, status, usage, secs)
                        });
                    }
                    return;
                }
                Event::Abort(_) => {
                    crate::say(&format!("✗ {tag}  {name}  stream interrupted"));
                    let _ = tx.send(Err(io::Error::other("stream interrupted"))).await;
                    return;
                }
            }
        }
        crate::say(&format!("✗ {tag}  {name}  stream interrupted"));
        let _ = tx.send(Err(io::Error::other("stream interrupted"))).await;
    });
    let body = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    builder
        .body(Body::from_stream(body))
        .unwrap_or_else(|_| fail(502, "Bad response"))
}

async fn whoami(p: &Proxy) -> Response {
    if let Some(f) = p.link.fatal() {
        return fail(401, &f.message());
    }
    if !p.link.wait_up(std::time::Duration::from_secs(5)).await {
        return match p.link.fatal() {
            Some(f) => fail(401, &f.message()),
            None => fail(502, "Cannot reach the relay gateway"),
        };
    }
    let w = p.link.welcome();
    let body = json!({
        "consumer": w.as_ref().map(|w| w.person.clone()),
        "device": p.link.device.device_id,
        "gateway": p.link.device.gateway,
        "roles": w.map(|w| w.roles),
    });
    let mut resp = (StatusCode::OK, body.to_string()).into_response();
    resp.headers_mut()
        .insert("content-type", HeaderValue::from_static("application/json"));
    resp
}
