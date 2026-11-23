//! Log lines as server.py writes them: one JSON object per line on stdout,
//! `{"at": <unix seconds, 3 decimals>, "event": "...", ...}`.
//!
//! Events carry ids, counts, reasons and timings only: never keys, tokens, secrets or bodies.
//! Call sites use `tracing::info!(event = "...", field = value, ...)`; this layer prints the
//! fields in the order given. Text values go in with `%value` or as `&str`. A field whose name
//! ends in `_json` carries JSON text (a list, say) and is logged as that JSON value under the
//! name without the suffix.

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
        line.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

/// Installs the JSON line printer as the global subscriber. Safe to call more than once.
pub fn init() {
    let _ = tracing_subscriber::registry().with(JsonLines).try_init();
}
