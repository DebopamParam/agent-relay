//! Error reports from the app (build plan M6). The Sentry SDK catches panics and the errors
//! the app reports with [`capture`], but has no transport of its own here: each event is
//! scrubbed ([`provider::scrub::scrub_event`]: no request, user, host name, breadcrumbs or
//! source lines, allowlisted tags, token-like text replaced) and queued, at most
//! [`MAX_QUEUED`], in `<home>/errors.json` (mode 600) so a crash's report survives it. The
//! link sends queued events to the gateway as `error_report` once the gateway's `welcome`
//! says it takes them; the gateway scrubs them again and passes them on to its tracker. The
//! device needs no DSN and talks to nothing but its gateway.

use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Events kept while the gateway does not take them; older ones are dropped.
pub const MAX_QUEUED: usize = 20;
/// An event larger than this, encoded, is dropped (after its stack frames were cut).
pub const MAX_EVENT: usize = 128 * 1024;
/// Stack frames kept per stack (the innermost).
const MAX_FRAMES: usize = 60;
/// The client needs a DSN to be on; nothing is ever sent to it (the transport only queues).
const NO_DSN: &str = "https://app@relay.invalid/0";

static QUEUE: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
static FILE: OnceLock<PathBuf> = OnceLock::new();

fn queue() -> std::sync::MutexGuard<'static, VecDeque<Value>> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts error reporting for this process; `component` is "app" or "relay". Keep the guard
/// for the life of the process. Events queued by an earlier run are loaded.
pub fn init(home: &Path, component: &'static str) -> sentry::ClientInitGuard {
    let file = home.join("errors.json");
    if let Some(saved) = crate::config::read_json::<Vec<Value>>(&file) {
        let mut q = queue();
        for e in saved.into_iter().filter(Value::is_object) {
            q.push_back(e);
        }
        while q.len() > MAX_QUEUED {
            q.pop_front();
        }
    }
    let _ = FILE.set(file);
    let guard = sentry::init(sentry::ClientOptions {
        dsn: NO_DSN.parse().ok(),
        release: Some(format!("agent-relay@{}", crate::config::version()).into()),
        environment: Some("app".into()),
        send_default_pii: false,
        max_breadcrumbs: 0,
        attach_stacktrace: false,
        transport: Some(Arc::new(|_: &sentry::ClientOptions| {
            Arc::new(Queue) as Arc<dyn sentry::Transport>
        })),
        ..Default::default()
    });
    sentry::configure_scope(|scope| {
        scope.set_tag("component", component);
        scope.set_tag("os", crate::config::os());
    });
    guard
}

/// The transport: scrub and queue.
struct Queue;

impl sentry::Transport for Queue {
    fn send_envelope(&self, envelope: sentry::Envelope) {
        if let Some(event) = envelope.event() {
            if let Ok(v) = serde_json::to_value(event) {
                push(v);
            }
        }
    }
}

/// Scrubs an event (as JSON) the way it leaves the device. False when it is too large.
pub fn scrub(event: &mut Value) -> bool {
    provider::scrub::scrub_event(event, &[]);
    trim_frames(event);
    event.is_object() && event.to_string().len() <= MAX_EVENT
}

fn trim_frames(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if let Some(Value::Array(frames)) = m.get_mut("frames") {
                if frames.len() > MAX_FRAMES {
                    let cut = frames.len() - MAX_FRAMES;
                    frames.drain(..cut);
                }
            }
            for (_, x) in m.iter_mut() {
                trim_frames(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(trim_frames),
        _ => {}
    }
}

/// Queues an event (scrubbed here) and saves the queue.
pub fn push(mut event: Value) {
    if !scrub(&mut event) {
        return;
    }
    let mut q = queue();
    q.push_back(event);
    while q.len() > MAX_QUEUED {
        q.pop_front();
    }
    save(&q);
}

fn save(q: &VecDeque<Value>) {
    if let Some(f) = FILE.get() {
        let list: Vec<&Value> = q.iter().collect();
        let _ = crate::config::write_json(f, &list);
    }
}

/// Takes every queued event (to send). Give back what could not be sent with [`requeue`].
pub fn take() -> Vec<Value> {
    let mut q = queue();
    let all: Vec<Value> = q.drain(..).collect();
    if !all.is_empty() {
        save(&q);
    }
    all
}

/// Puts events that could not be sent back in front of the queue.
pub fn requeue(events: Vec<Value>) {
    let mut q = queue();
    for e in events.into_iter().rev() {
        q.push_front(e);
    }
    while q.len() > MAX_QUEUED {
        q.pop_back();
    }
    save(&q);
}

/// Whether events are waiting.
pub fn pending() -> bool {
    !queue().is_empty()
}

/// Reports an error the app noticed, with the request id it belongs to (if any).
pub fn capture(message: &str, rid: Option<&str>) {
    sentry::with_scope(
        |scope| {
            if let Some(r) = rid {
                scope.set_tag("request_id", r);
            }
        },
        || sentry::capture_message(message, sentry::Level::Error),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_leave_scrubbed_and_bounded() {
        let mut e = json!({
            "event_id": "0123456789abcdef0123456789abcdef",
            "message": "login sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123 failed for ada@example.com",
            "server_name": "adas-laptop",
            "user": {"ip_address": "203.0.113.9"},
            "request": {"headers": {"authorization": "Bearer x"}},
            "tags": {"request_id": "req_0123456789abcdef", "home": "/home/ada"},
            "exception": {"values": [{"type": "Panic", "value": "at /home/ada/x.rs",
                "stacktrace": {"frames": (0..100).map(|i| json!({"function": format!("f{i}"), "vars": {"t": "sk-x"}})).collect::<Vec<_>>()}}]},
        });
        assert!(scrub(&mut e));
        let text = e.to_string();
        for bad in [
            "sk-ant",
            "ada@example.com",
            "adas-laptop",
            "203.0.113.9",
            "Bearer",
            "/home/ada",
            "vars",
        ] {
            assert!(!text.contains(bad), "{bad} left in {text}");
        }
        assert_eq!(e["tags"]["request_id"], "req_0123456789abcdef");
        let frames = &e["exception"]["values"][0]["stacktrace"]["frames"];
        assert_eq!(frames.as_array().unwrap().len(), MAX_FRAMES);
        assert_eq!(frames[MAX_FRAMES - 1]["function"], "f99");

        let mut big = json!({"message": "x".repeat(MAX_EVENT + 1)});
        assert!(!scrub(&mut big));
    }

    #[test]
    fn queue_is_bounded_and_requeues_in_order() {
        let _ = take();
        for i in 0..(MAX_QUEUED + 5) {
            push(json!({"message": format!("e{i}")}));
        }
        let all = take();
        assert_eq!(all.len(), MAX_QUEUED);
        assert_eq!(all[0]["message"], "e5");
        assert!(!pending());
        requeue(all[..2].to_vec());
        let again = take();
        assert_eq!(again[0]["message"], "e5");
        assert_eq!(again.len(), 2);
    }
}
