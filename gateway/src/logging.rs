//! Log lines as server.py writes them: one JSON object per line on stdout,
//! `{"at": <unix seconds, 3 decimals>, "event": "...", ...}`.
//!
//! Events carry ids, counts, reasons and timings only: never keys, tokens, secrets or bodies.
//! Call sites use `tracing::info!(event = "...", field = value, ...)`; this layer prints the
//! fields in the order given. Text values go in with `%value` or as `&str`. A field whose name
//! ends in `_json` carries JSON text (a list, say) and is logged as that JSON value under the
//! name without the suffix.
//!
//! With `RELAY_LOG_URL` set (VictoriaLogs' `/insert/jsonline`, see deploy/compose.yaml), a
//! background thread also posts each line there in batches, with `service` and an RFC 3339
//! `time` added. When the log store is down, lines wait in memory (at most 10,000, oldest
//! dropped first) and are sent once it is back; stdout always gets every line.

use serde_json::{Map, Value};
use std::io::Write as _;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

/// Prints every event as one JSON line.
pub struct JsonLines;

struct Fields(Map<String, Value>);

impl Fields {
    fn text(&mut self, name: &str, text: String) {
        if let Some(name) = name.strip_suffix("_json") {
            let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
            self.0.insert(name.into(), value);
        } else {
            self.0.insert(name.into(), text.into());
        }
    }
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), serde_json::json!(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.text(field.name(), value.to_string());
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        // `%value` arrives here as a Display wrapper, so this is the plain text.
        self.text(field.name(), format!("{value:?}"));
    }
}

impl<S: Subscriber> Layer<S> for JsonLines {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields(Map::new());
        fields.0.insert(
            "at".into(),
            serde_json::json!(provider::py_round(crate::now(), 3)),
        );
        event.record(&mut fields);
        fields.0.remove("message");
        let mut line = Value::Object(fields.0).to_string();
        ship(&line);
        line.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

/// Installs the JSON line printer as the global subscriber, and the shipper when
/// `RELAY_LOG_URL` is set. Safe to call more than once.
pub fn init() {
    let _ = tracing_subscriber::registry().with(JsonLines).try_init();
    if let Ok(url) = std::env::var("RELAY_LOG_URL") {
        if !url.trim().is_empty() {
            ship_to(url.trim());
        }
    }
}

/// Lines waiting for the log store, at most.
const SHIP_QUEUE: usize = 10_000;
/// Lines per post, at most.
const SHIP_BATCH: usize = 1000;

static SHIP: std::sync::OnceLock<std::sync::mpsc::SyncSender<String>> = std::sync::OnceLock::new();

/// Starts the shipper thread (once).
pub fn ship_to(url: &str) {
    let (tx, rx) = std::sync::mpsc::sync_channel(SHIP_QUEUE);
    if SHIP.set(tx).is_err() {
        return;
    }
    let url = url.to_string();
    let _ = std::thread::Builder::new()
        .name("log-shipper".into())
        .spawn(move || shipper(&url, rx));
}

fn ship(line: &str) {
    let Some(tx) = SHIP.get() else { return };
    let Some(rest) = line.strip_prefix('{') else {
        return;
    };
    let sep = if rest.starts_with('}') { "" } else { "," };
    let shipped = format!(
        "{{\"service\":\"gateway\",\"time\":\"{}\"{sep}{rest}",
        rfc3339(crate::now())
    );
    let _ = tx.try_send(shipped); // a full queue drops the line here, never blocks a request
}

fn shipper(url: &str, rx: std::sync::mpsc::Receiver<String>) {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut pending: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut retry_at = Instant::now();
    let mut backoff = Duration::from_secs(1);
    let mut failing = false;
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(l) => pending.push_back(l),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(l) = rx.try_recv() {
            pending.push_back(l);
        }
        while pending.len() > SHIP_QUEUE {
            pending.pop_front();
        }
        if pending.is_empty() || Instant::now() < retry_at {
            continue;
        }
        let n = pending.len().min(SHIP_BATCH);
        let mut body = String::new();
        for l in pending.iter().take(n) {
            body.push_str(l);
            body.push('\n');
        }
        let sent = agent
            .post(url)
            .header("content-type", "application/stream+json")
            .send(body.as_str())
            .is_ok();
        if sent {
            pending.drain(..n);
            backoff = Duration::from_secs(1);
            failing = false;
        } else {
            if !failing {
                // Printed to stderr only: logging it would queue another line for the store.
                eprintln!("log store unreachable; keeping lines in memory and retrying");
                failing = true;
            }
            retry_at = Instant::now() + backoff;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }
}

/// `2026-11-23T10:00:00.123Z` for Unix seconds.
pub fn rfc3339(t: f64) -> String {
    let ms = (t * 1000.0).round().max(0.0) as i64;
    let (secs, ms) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339_dates() {
        assert_eq!(super::rfc3339(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::rfc3339(951_782_400.5), "2000-02-29T00:00:00.500Z");
        assert_eq!(super::rfc3339(1_795_415_357.25), "2026-11-23T06:29:17.250Z");
    }
}
