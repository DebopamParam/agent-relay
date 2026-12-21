//! The owner's page on the device, as donor.py's: pause an agent or set shares up to
//! the admin's caps. Loopback only. Its API needs the key from the page's link, sent in a custom
//! header, so another web page open in the owner's browser cannot drive it; the Host check
//! stops a site that points its own name at 127.0.0.1 (DNS rebinding).

use crate::donor::Donor;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use std::sync::Arc;

pub const PAGE: &str = include_str!("panel.html");
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'";

struct Panel {
    donor: Arc<Donor>,
    port: u16,
}

fn reply(status: u16, body: impl Into<Body>, kind: &'static str) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    let h = r.headers_mut();
    h.insert("content-type", HeaderValue::from_static(kind));
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert("content-security-policy", HeaderValue::from_static(CSP));
    r
}

fn json(status: u16, body: String) -> Response {
    reply(status, body, "application/json")
}

/// Tells the person where the page is. Its link opens it, so the link goes to the terminal
/// only; the log, which can be sent to an admin, gets the address without the key.
pub fn announce(port: u16, key: &str) {
    println!("Control this device at http://127.0.0.1:{port}/#{key}");
    crate::say(&format!(
        "● owner panel listening on http://127.0.0.1:{port}"
    ));
}

pub async fn serve(listener: tokio::net::TcpListener, donor: Arc<Donor>, port: u16) {
    let app = axum::Router::new()
        .fallback(handle)
        .with_state(Arc::new(Panel { donor, port }));
    let _ = axum::serve(listener, app).await;
}

async fn handle(State(p): State<Arc<Panel>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let header = |n: &str| {
        parts
            .headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let host = header("host");
    if host != format!("127.0.0.1:{}", p.port) && host != format!("localhost:{}", p.port) {
        return json(403, r#"{"error":"wrong host"}"#.into());
    }
    if !crate::web::origin_ok(&parts.headers) {
        return json(403, r#"{"error":"wrong origin"}"#.into());
    }
    let keyed = protocol::ct_eq(
        header("x-owner-key").as_bytes(),
        p.donor.panel_key().as_bytes(),
    );
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") => reply(200, PAGE, "text/html; charset=utf-8"),
        (&Method::GET, "/api/state") if keyed => json(200, p.donor.page_state().to_string()),
        (&Method::POST, "/api/owner") if keyed => {
            if header("content-type") != "application/json" {
                return json(400, r#"{"error":"bad request"}"#.into());
            }
            let Ok(raw) = axum::body::to_bytes(body, 4096).await else {
                return json(400, r#"{"error":"bad request"}"#.into());
            };
            let Ok(data) = serde_json::from_slice::<serde_json::Value>(&raw) else {
                return json(400, r#"{"error":"bad json"}"#.into());
            };
            let owner = match p.donor.set_owner(&data) {
                Ok(owner) => owner,
                Err(e) => return json(500, serde_json::json!({ "error": e }).to_string()),
            };
            let paused: Vec<&str> = owner.paused.iter().map(|p| p.name()).collect();
            crate::say(&format!(
                "■ owner settings: paused {}",
                if paused.is_empty() {
                    "nothing".to_string()
                } else {
                    paused.join(", ")
                }
            ));
            json(200, p.donor.page_state().to_string())
        }
        (_, "/api/state") | (_, "/api/owner") => json(401, r#"{"error":"key required"}"#.into()),
        _ => json(404, r#"{"error":"not found"}"#.into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_link_to_the_owner_page_never_reaches_the_log() {
        super::announce(47999, "panel-secret-key");
        let log = crate::SAID.lock().unwrap().join("\n") + "\n";
        assert!(log.contains("owner panel listening on http://127.0.0.1:47999\n"));
        assert!(!log.contains("panel-secret-key"));
    }
}
