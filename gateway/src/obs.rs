//! Error reports (build plan M6): the gateway's own errors and panics, and the apps' scrubbed
//! `error_report`s, go to Bugsink (or any Sentry-protocol tracker) when `RELAY_SENTRY_DSN` is
//! set. Every event passes [`provider::scrub::scrub_event`] in `before_send`: no request,
//! user, address or host name, no breadcrumbs or source lines, only allowlisted tags, and
//! token-like text replaced, plus the admin token and the Slack bot token by value. Nothing is sent without a DSN.

use serde_json::Value;
use std::sync::{Arc, OnceLock};

/// The DSN's tracker is set (`RELAY_SENTRY_DSN`).
static ENABLED: OnceLock<bool> = OnceLock::new();

/// Whether error reports go anywhere: apps are told in `welcome`.
pub fn enabled() -> bool {
    ENABLED.get().copied().unwrap_or(false)
}

/// Starts the Sentry client from `RELAY_SENTRY_DSN` (and `RELAY_SENTRY_ENVIRONMENT`). Keep the
/// guard for the life of the process: dropping it flushes and stops the client.
pub fn init(admin_token: &str) -> Option<sentry::ClientInitGuard> {
    let dsn = std::env::var("RELAY_SENTRY_DSN").unwrap_or_default();
    let dsn = dsn.trim();
    if dsn.is_empty() {
        let _ = ENABLED.set(false);
        return None;
    }
    let dsn: sentry::types::Dsn = match dsn.parse() {
        Ok(d) => d,
        Err(_) => {
            // The DSN's text holds its key: never logged.
            tracing::info!(event = "sentry_dsn_invalid");
            let _ = ENABLED.set(false);
            return None;
        }
    };
    let mut known: Vec<String> = vec![admin_token.to_string()];
    known.extend(crate::slack::secrets().into_iter().map(String::from));
    let environment = std::env::var("RELAY_SENTRY_ENVIRONMENT")
        .ok()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| "production".into());
    let guard = sentry::init(sentry::ClientOptions {
        dsn: Some(dsn),
        release: Some(format!("relay-gateway@{}", env!("CARGO_PKG_VERSION")).into()),
        environment: Some(environment.into()),
        send_default_pii: false,
        max_breadcrumbs: 0,
        attach_stacktrace: false,
        before_send: Some(Arc::new(move |event| scrub(event, &known))),
        ..Default::default()
    });
    let _ = ENABLED.set(guard.is_enabled());
    tracing::info!(event = "errors_enabled");
    Some(guard)
}

/// `before_send`: the event through the JSON scrubber; dropped if it does not survive.
pub fn scrub(
    event: sentry::protocol::Event<'static>,
    known: &[String],
) -> Option<sentry::protocol::Event<'static>> {
    let mut v = serde_json::to_value(&event).ok()?;
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    provider::scrub::scrub_event(&mut v, &known);
    serde_json::from_value(v).ok()
}

/// Reports a gateway error with the request id it belongs to (if any). Returns the event id
/// when a tracker is configured.
pub fn capture(message: &str, rid: Option<&str>, tags: &[(&str, &str)]) -> Option<String> {
    if !enabled() {
        return None;
    }
    let id = sentry::with_scope(
        |scope| {
            scope.set_tag("component", "gateway");
            if let Some(r) = rid {
                scope.set_tag("request_id", r);
            }
            for (k, v) in tags {
                scope.set_tag(k, v);
            }
        },
        || sentry::capture_message(message, sentry::Level::Error),
    );
    Some(id.simple().to_string())
}

/// An app's `error_report`: scrubbed again here (the gateway trusts no device), tagged with
/// the device and its app version, and sent on. False when it was dropped.
pub fn forward(device_id: &str, version: &str, mut event: Value) -> bool {
    if !enabled() {
        return false;
    }
    provider::scrub::scrub_event(&mut event, &[]);
    let Some(obj) = event.as_object_mut() else {
        return false;
    };
    let tags = obj
        .entry("tags")
        .or_insert_with(|| Value::Object(Default::default()));
    if let Value::Object(t) = tags {
        t.insert("source".into(), "app".into());
        t.insert("device".into(), device_id.into());
        t.insert("app_version".into(), version.into());
    }
    let Ok(event) = serde_json::from_value::<sentry::protocol::Event<'static>>(event) else {
        return false;
    };
    sentry::capture_event(event);
    true
}

/// Sends what is queued, waiting at most `secs` (at shutdown and in tests).
pub fn flush(secs: u64) {
    if let Some(c) = sentry::Hub::current().client() {
        c.flush(Some(std::time::Duration::from_secs(secs)));
    }
}
