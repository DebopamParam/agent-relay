//! Full headless web UI for `relay web`: serves the same UI as the desktop app (`app/ui/`)
//! over loopback HTTP (`127.0.0.1:<port>`), backed by [`Engine`].
//!
//! Security model (matches [`crate::panel`]):
//! - Loopback bind only (`127.0.0.1`). Remote servers reach it through SSH port forwarding
//!   (`ssh -L 47900:127.0.0.1:47900 <host>`).
//! - Strict `Host` check: only `127.0.0.1`, `localhost`, or `[::1]` (with any valid port, so
//!   forwarding onto a different local port works while DNS rebinding is blocked).
//! - `POST /api/call` requires `Content-Type: application/json` and `X-Relay-Key` matching the
//!   random key stored in `<home>/web.json` (mode 600), carried to the browser in `#<key>` so it
//!   never appears in HTTP request lines or Referer headers.

use crate::config::{self, Paths};
use crate::engine::Engine;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

const INDEX_HTML: &str = include_str!("../../ui/index.html");
const APP_CSS: &str = include_str!("../../ui/app.css");
const APP_JS: &str = include_str!("../../ui/app.js");
const BOARD_JS: &str = include_str!("../../ui/board.js");
const PREACT_JS: &str = include_str!("../../ui/preact.js");

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
const MAX_BODY: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebConfig {
    pub key: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

fn default_port() -> u16 {
    config::PANEL_PORT
}

/// Loads `<home>/web.json` (mode 600), creating a fresh random key if missing or `rotate` is true,
/// and updating the saved port when `port` is provided.
pub fn load_or_save_config(
    paths: &Paths,
    port: Option<u16>,
    rotate: bool,
) -> std::io::Result<WebConfig> {
    let path = paths.home.join("web.json");
    let existing = config::read_json::<WebConfig>(&path);
    let key = match (&existing, rotate) {
        (Some(saved), false) if !saved.key.is_empty() => saved.key.clone(),
        _ => protocol::token_urlsafe(24),
    };
    let port = port
        .or_else(|| existing.as_ref().map(|s| s.port))
        .unwrap_or(config::PANEL_PORT);
    let cfg = WebConfig { key, port };
    if existing
        .as_ref()
        .is_none_or(|e| e.key != cfg.key || e.port != cfg.port)
    {
        config::write_json(&path, &cfg)?;
    }
    Ok(cfg)
}

/// Loads `<home>/web.json` (mode 600), creating a fresh random key if missing or `rotate` is true.
pub fn web_key(paths: &Paths, rotate: bool) -> std::io::Result<String> {
    Ok(load_or_save_config(paths, None, rotate)?.key)
}

/// systemd `--user` unit file for running `relay web --start` 24/7 on a headless Linux server.
pub fn systemd_unit(
    exe: &std::path::Path,
    port: u16,
    path_env: Option<&str>,
    app_home: Option<&std::path::Path>,
) -> String {
    let quote = |s: &str| {
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
    };
    let mut lines = vec![
        "[Unit]".to_string(),
        "Description=Agent Relay (headless web app)".to_string(),
        "After=network-online.target".to_string(),
        "Wants=network-online.target".to_string(),
        String::new(),
        "[Service]".to_string(),
        "Type=simple".to_string(),
        format!(
            "ExecStart={} web --start --port {port}",
            quote(&exe.to_string_lossy())
        ),
        "Restart=always".to_string(),
        "RestartSec=5".to_string(),
    ];
    if let Some(p) = path_env.filter(|s| !s.is_empty()) {
        lines.push(format!("Environment={}", quote(&format!("PATH={p}"))));
    }
    if let Some(h) = app_home {
        lines.push(format!(
            "Environment={}",
            quote(&format!("RELAY_APP_HOME={}", h.display()))
        ));
    }
    lines.extend([
        String::new(),
        "[Install]".to_string(),
        "WantedBy=default.target".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

struct WebState {
    engine: Arc<Engine>,
    key: String,
}

fn reply(status: StatusCode, body: impl Into<Body>, content_type: &'static str) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert("content-type", HeaderValue::from_static(content_type));
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert("content-security-policy", HeaderValue::from_static(CSP));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn json_reply(status: StatusCode, body: Value) -> Response {
    reply(status, body.to_string(), "application/json")
}

/// Accepts `127.0.0.1`, `localhost`, or `[::1]`, with an optional `:port`. Blocks DNS rebinding
/// while permitting SSH port forwards that map onto a different local port.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix("[::1]") {
        return rest.is_empty()
            || rest
                .strip_prefix(':')
                .is_some_and(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    }
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    port_ok && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
}

/// A browser names the page a request comes from in `Origin`. When it is there, it must be this
/// very server, as the person reached it: `http://` and the same loopback host and port as
/// `Host` (so a page on another local port, or a public site, is refused while an SSH forward
/// onto a different port keeps working). Requests without one come from CLIs and plain page
/// loads; they still need the key.
pub(crate) fn origin_ok(headers: &axum::http::HeaderMap) -> bool {
    let mut origins = headers.get_all("origin").iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    let host = headers.get("host").and_then(|v| v.to_str().ok());
    origins.next().is_none()
        && origin
            .to_str()
            .ok()
            .and_then(|o| o.strip_prefix("http://"))
            .zip(host)
            .is_some_and(|(from, host)| {
                is_loopback_host(host) && from.eq_ignore_ascii_case(host.trim())
            })
}

pub fn router(engine: Arc<Engine>, key: String) -> axum::Router {
    axum::Router::new()
        .fallback(handle)
        .with_state(Arc::new(WebState { engine, key }))
}

pub async fn serve(listener: tokio::net::TcpListener, engine: Arc<Engine>, key: String) {
    let _ = axum::serve(listener, router(engine, key)).await;
}

async fn handle(State(st): State<Arc<WebState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    if !is_loopback_host(&header("host")) {
        return json_reply(StatusCode::FORBIDDEN, json!({"error": "wrong host"}));
    }
    if !origin_ok(&parts.headers) {
        return json_reply(StatusCode::FORBIDDEN, json!({"error": "wrong origin"}));
    }
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") | (&Method::GET, "/index.html") => {
            reply(StatusCode::OK, INDEX_HTML, "text/html; charset=utf-8")
        }
        (&Method::GET, "/app.css") => reply(StatusCode::OK, APP_CSS, "text/css; charset=utf-8"),
        (&Method::GET, "/app.js") => reply(
            StatusCode::OK,
            APP_JS,
            "application/javascript; charset=utf-8",
        ),
        (&Method::GET, "/board.js") => reply(
            StatusCode::OK,
            BOARD_JS,
            "application/javascript; charset=utf-8",
        ),
        (&Method::GET, "/preact.js") => reply(
            StatusCode::OK,
            PREACT_JS,
            "application/javascript; charset=utf-8",
        ),
        (&Method::POST, "/api/call") => {
            if !protocol::ct_eq(header("x-relay-key").as_bytes(), st.key.as_bytes()) {
                return json_reply(
                    StatusCode::UNAUTHORIZED,
                    json!({"error": "Open this page with the full link printed by `relay web` (including `#...`)."}),
                );
            }
            if !header("content-type")
                .to_ascii_lowercase()
                .starts_with("application/json")
            {
                return json_reply(StatusCode::BAD_REQUEST, json!({"error": "JSON required"}));
            }
            let Ok(raw) = axum::body::to_bytes(body, MAX_BODY).await else {
                return json_reply(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    json!({"error": "request too large"}),
                );
            };
            let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
                return json_reply(StatusCode::BAD_REQUEST, json!({"error": "bad json"}));
            };
            let Some(cmd) = payload.get("cmd").and_then(Value::as_str) else {
                return json_reply(StatusCode::BAD_REQUEST, json!({"error": "cmd required"}));
            };
            let args = payload.get("args").cloned().unwrap_or_else(|| json!({}));
            match dispatch(&st.engine, cmd, &args).await {
                Ok(result) => json_reply(StatusCode::OK, json!({"result": result})),
                Err(error) => json_reply(StatusCode::BAD_REQUEST, json!({"error": error})),
            }
        }
        (_, "/api/call") => json_reply(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({"error": "method not allowed"}),
        ),
        _ => json_reply(StatusCode::NOT_FOUND, json!({"error": "not found"})),
    }
}

fn str_arg(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing string argument: {key}"))
}

fn bool_arg(args: &Value, key: &str) -> Result<bool, String> {
    args.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing boolean argument: {key}"))
}

fn f64_arg(args: &Value, key: &str) -> Result<f64, String> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing numeric argument: {key}"))
}

async fn dispatch(engine: &Arc<Engine>, cmd: &str, args: &Value) -> Result<Value, String> {
    match cmd {
        "circle" => engine.circle(args["action"].clone()).await,
        "view" => {
            let midnight = args.get("midnight").and_then(Value::as_f64).unwrap_or(0.0);
            let mut v = engine.view(midnight);
            v["headless"] = Value::Bool(true);
            v["settings"]["autostart"] = Value::Bool(false);
            v["update"] = json!({"enabled": false});
            Ok(v)
        }
        "join" => {
            let link = str_arg(args, "link")?;
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            engine.join(link, name).await?;
            Ok(Value::Null)
        }
        "leave_relay" => {
            let gid = args
                .get("gateway_id")
                .or_else(|| args.get("gatewayId"))
                .and_then(Value::as_str);
            engine.leave_gateway(gid).await?;
            Ok(Value::Null)
        }
        "cancel_join" => {
            engine.cancel_join();
            Ok(Value::Null)
        }
        "clear_notice" => {
            engine.clear_notice();
            Ok(Value::Null)
        }
        "resolve_conflict" => {
            engine.resolve_conflict(&str_arg(args, "keep")?).await?;
            Ok(Value::Null)
        }
        "switch_connection" => {
            let target = str_arg(args, "target")?;
            let id = args
                .get("gateway_id")
                .or_else(|| args.get("gatewayId"))
                .or_else(|| args.get("circle_id"))
                .or_else(|| args.get("circleId"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            engine.switch_connection(&target, id).await?;
            Ok(Value::Null)
        }
        "pending_revocation_link" => engine
            .pending_revocation_link(&str_arg(args, "id")?)
            .map(Value::String),
        "dismiss_revocation" => {
            engine.dismiss_revocation(&str_arg(args, "id")?)?;
            Ok(Value::Null)
        }
        "start" => {
            let shares = args.get("shares").filter(|v| !v.is_null()).cloned();
            let keep_fresh = args
                .get("keepFresh")
                .or_else(|| args.get("keep_fresh"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            engine.start(shares, keep_fresh).await?;
            Ok(Value::Null)
        }
        "set_paused" => {
            engine.set_paused(bool_arg(args, "paused")?)?;
            Ok(Value::Null)
        }
        "set_share" => {
            engine.set_share(
                &str_arg(args, "provider")?,
                &str_arg(args, "window")?,
                f64_arg(args, "value")?,
            )?;
            Ok(Value::Null)
        }
        "owner_link" => engine.owner_link(&str_arg(args, "id")?).map(Value::String),
        "set_hosted" => {
            engine
                .set_hosted(&str_arg(args, "id")?, bool_arg(args, "enabled")?)
                .await?;
            Ok(Value::Null)
        }
        "set_login" => {
            engine
                .set_login(&str_arg(args, "id")?, bool_arg(args, "enabled")?)
                .await?;
            Ok(Value::Null)
        }
        "add_login" => {
            let msg = engine
                .add_login(&str_arg(args, "provider")?, &str_arg(args, "path")?)
                .await?;
            Ok(Value::String(msg))
        }
        "set_login_share" => {
            engine
                .set_login_share(
                    &str_arg(args, "id")?,
                    &str_arg(args, "window")?,
                    f64_arg(args, "value")?,
                )
                .await?;
            Ok(Value::Null)
        }
        "set_keep_fresh" => {
            engine.set_keep_fresh(bool_arg(args, "on")?).await?;
            Ok(Value::Null)
        }
        "set_update_source" => {
            let source = str_arg(args, "source")?;
            let url = args.get("url").and_then(Value::as_str).map(str::to_owned);
            engine.set_update_source(&source, url)?;
            Ok(Value::Null)
        }
        "send_logs" => Ok(Value::String(engine.send_logs().await?)),
        "ask_donors" => engine.ask_donors().await,
        "account_check" => {
            let client = args
                .get("clientName")
                .or_else(|| args.get("client_name"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(engine.account_check(client).await)
        }
        "skill_text" => Ok(Value::String(crate::skill::text())),
        "retry_proxy" => {
            engine.retry_proxy().await?;
            Ok(Value::Null)
        }
        "install_cli" => engine
            .install_cli()
            .map(|p| Value::String(p.to_string_lossy().into_owned())),
        "set_autostart" => {
            Err("Start at boot is managed by your server (for example systemd) in web mode.".into())
        }
        "check_update" | "install_update" => {
            Err("In-app updates run in the desktop app. Download new releases from https://agent-relay.debopamchowdhury.com.".into())
        }
        _ => Err(format!("unknown command: {cmd}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[test]
    fn loopback_host_allows_forwarded_ports_and_blocks_rebinding() {
        assert!(is_loopback_host("127.0.0.1:47900"));
        assert!(is_loopback_host("127.0.0.1:8766"));
        assert!(is_loopback_host("localhost:47900"));
        assert!(is_loopback_host("LOCALHOST:9000"));
        assert!(is_loopback_host("[::1]:47900"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(!is_loopback_host("evil.example:47900"));
        assert!(!is_loopback_host("127.0.0.1.evil.example:47900"));
        assert!(!is_loopback_host("127.0.0.1:0"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn a_browser_page_elsewhere_is_refused_by_its_origin() {
        let ok = |host: &str, origins: &[&str]| {
            let mut h = axum::http::HeaderMap::new();
            h.insert("host", host.parse().unwrap());
            for o in origins {
                h.append("origin", o.parse().unwrap());
            }
            origin_ok(&h)
        };
        assert!(ok("127.0.0.1:47900", &[]), "a CLI sends none");
        assert!(ok("127.0.0.1:47900", &["http://127.0.0.1:47900"]));
        assert!(ok("localhost:8766", &["http://localhost:8766"]), "forward");
        assert!(ok("[::1]:47900", &["http://[::1]:47900"]));
        for (host, origins) in [
            ("127.0.0.1:47900", &["https://evil.example"][..]),
            ("127.0.0.1:47900", &["null"]),
            ("127.0.0.1:47900", &["http://127.0.0.1:3000"]),
            ("127.0.0.1:47900", &["http://localhost:47900"]),
            ("127.0.0.1:47900", &["https://127.0.0.1:47900"]),
            ("127.0.0.1:47900", &["http://127.0.0.1:47900.evil.example"]),
            ("evil.example", &["http://evil.example"]),
            (
                "127.0.0.1:47900",
                &["http://127.0.0.1:47900", "https://evil.example"],
            ),
        ] {
            assert!(!ok(host, origins), "{host} {origins:?}");
        }
    }

    #[test]
    fn web_key_persists_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let first = web_key(&paths, false).unwrap();
        assert!(!first.is_empty());
        assert_eq!(web_key(&paths, false).unwrap(), first);
        let rotated = web_key(&paths, true).unwrap();
        assert_ne!(rotated, first);
        assert_eq!(web_key(&paths, false).unwrap(), rotated);
        let with_port = load_or_save_config(&paths, Some(48123), false).unwrap();
        assert_eq!(with_port.key, rotated);
        assert_eq!(with_port.port, 48123);
        let reloaded = load_or_save_config(&paths, None, false).unwrap();
        assert_eq!(reloaded.port, 48123);
    }

    #[test]
    fn systemd_unit_quotes_paths_and_captures_env() {
        let unit = systemd_unit(
            std::path::Path::new("/home/ada/.local/bin/relay"),
            47900,
            Some("/home/ada/.local/bin:/usr/bin"),
            Some(std::path::Path::new("/home/ada/.config/agent-relay")),
        );
        assert!(unit.contains("ExecStart=\"/home/ada/.local/bin/relay\" web --start --port 47900"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("Environment=\"PATH=/home/ada/.local/bin:/usr/bin\""));
        assert!(unit.contains("Environment=\"RELAY_APP_HOME=/home/ada/.config/agent-relay\""));
    }

    async fn send_http(port: u16, raw: &str) -> (u16, String, String) {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let _ = s.shutdown().await;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        (status, head.to_string(), body.to_string())
    }

    #[tokio::test]
    async fn web_server_enforces_host_and_key_and_serves_ui_and_view() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let engine = Engine::new(paths.clone());
        let key = web_key(&paths, false).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(serve(listener, engine, key.clone()));

        // DNS rebinding host is refused.
        let (st, _, _) = send_http(
            port,
            "GET / HTTP/1.1\r\nHost: evil.example:47900\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 403);

        // Static UI serves cleanly with CSP on a forwarded localhost port.
        let (st, head, body) = send_http(
            port,
            "GET / HTTP/1.1\r\nHost: localhost:9999\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 200);
        assert!(head
            .to_ascii_lowercase()
            .contains("content-security-policy:"));
        assert!(body.contains("app.js"));

        // Missing key is rejected with 401.
        let req_body = r#"{"cmd":"view","args":{"midnight":0}}"#;
        let (st, _, _) = send_http(
            port,
            &format!(
                "POST /api/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{req_body}",
                req_body.len()
            ),
        )
        .await;
        assert_eq!(st, 401);

        // Authenticated view returns headless join phase + update disabled.
        let (st, _, body) = send_http(
            port,
            &format!(
                "POST /api/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Relay-Key: {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{req_body}",
                req_body.len()
            ),
        )
        .await;
        assert_eq!(st, 200);
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["result"]["phase"], "join");
        assert_eq!(parsed["result"]["headless"], true);
        assert_eq!(parsed["result"]["update"]["enabled"], false);

        // Authenticated skill_text works.
        let skill_body = r#"{"cmd":"skill_text","args":{}}"#;
        let (st, _, body) = send_http(
            port,
            &format!(
                "POST /api/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Relay-Key: {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{skill_body}",
                skill_body.len()
            ),
        )
        .await;
        assert_eq!(st, 200);
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert!(parsed["result"]
            .as_str()
            .is_some_and(|s| s.contains("agent-relay-account")));

        srv.abort();
    }
}
