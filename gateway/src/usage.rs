//! What the dashboard shows of use over time (M5): requests and tokens per consumer and per
//! donor, by minute for a day and by day for 30 days, and the models seen on each route.
//!
//! Counts only: ids, numbers and model names, never a prompt. Kept in `usage.json` beside
//! `state.json` (mode 600), so `state.json` stays as server.py writes it, or in the
//! `usage` row of `relay_meta` when the gateway keeps its state in PostgreSQL. Written by
//! [`saver`] at most every few seconds, so a crash loses at most that much.

use provider::Provider;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Minute buckets cover a day; day buckets cover this many days.
const DAYS: i64 = 30;
/// The models list shows names seen within this many days.
const MODEL_DAYS: i64 = 7;
/// At most this many model names per route are kept; the least used go first.
const MAX_MODELS: usize = 64;
/// How often [`saver`] looks for something to write.
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// One bucket's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Requests that ended with a whole answer.
    pub requests: u64,
    /// Requests that ended without one.
    pub failed: u64,
    /// Requests the gateway refused before routing (policy or budget). Consumers only.
    pub refused: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.requests += o.requests;
        self.failed += o.failed;
        self.refused += o.refused;
        self.input += o.input;
        self.cached += o.cached;
        self.output += o.output;
    }

    fn to_json(self) -> Value {
        json!({
            "requests": self.requests, "failed": self.failed, "refused": self.refused,
            "input_tokens": self.input, "cached_tokens": self.cached, "output_tokens": self.output,
        })
    }

    fn to_row(self) -> Value {
        json!([
            self.requests,
            self.failed,
            self.refused,
            self.input,
            self.cached,
            self.output
        ])
    }

    fn from_row(v: &Value) -> Option<Counts> {
        let a = v.as_array()?;
        let n = |i: usize| a.get(i).and_then(Value::as_u64).unwrap_or(0);
        Some(Counts {
            requests: n(0),
            failed: n(1),
            refused: n(2),
            input: n(3),
            cached: n(4),
            output: n(5),
        })
    }
}

/// One id's buckets: (minute or day number, counts), oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    minutes: VecDeque<(i64, Counts)>,
    days: VecDeque<(i64, Counts)>,
}

fn bump(list: &mut VecDeque<(i64, Counts)>, at: i64, c: &Counts) {
    match list.back_mut() {
        Some((n, total)) if *n == at => total.add(c),
        _ => list.push_back((at, *c)),
    }
}

impl Tally {
    fn note(&mut self, t: f64, c: &Counts) {
        let minute = (t / 60.0).floor() as i64;
        let day = (t / 86400.0).floor() as i64;
        bump(&mut self.minutes, minute, c);
        bump(&mut self.days, day, c);
        self.prune(t);
    }

    fn prune(&mut self, t: f64) {
        let minute = (t / 60.0).floor() as i64;
        let day = (t / 86400.0).floor() as i64;
        while self
            .minutes
            .front()
            .is_some_and(|(m, _)| *m <= minute - 1440)
        {
            self.minutes.pop_front();
        }
        while self.days.front().is_some_and(|(d, _)| *d <= day - DAYS) {
            self.days.pop_front();
        }
    }

    /// The counts of the last `minutes` minutes.
    pub fn last_minutes(&self, t: f64, minutes: i64) -> Counts {
        let now = (t / 60.0).floor() as i64;
        let mut out = Counts::default();
        for (m, c) in &self.minutes {
            if *m > now - minutes {
                out.add(c);
            }
        }
        out
    }

    /// The counts of today (UTC) and the `days - 1` days before it.
    pub fn last_days(&self, t: f64, days: i64) -> Counts {
        let today = (t / 86400.0).floor() as i64;
        let mut out = Counts::default();
        for (d, c) in &self.days {
            if *d > today - days {
                out.add(c);
            }
        }
        out
    }

    fn is_empty(&self) -> bool {
        self.minutes.is_empty() && self.days.is_empty()
    }
}

/// One model name on one route.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub last_at: f64,
    /// (day number, requests), oldest first.
    pub days: VecDeque<(i64, u64)>,
}

impl Seen {
    fn recent(&self, t: f64) -> u64 {
        let today = (t / 86400.0).floor() as i64;
        self.days
            .iter()
            .filter(|(d, _)| *d > today - MODEL_DAYS)
            .map(|(_, n)| n)
            .sum()
    }
}

/// Everything in `usage.json`.
#[derive(Debug, Default)]
pub struct Book {
    /// By consumer id (what it used) and donor id (what it served).
    pub ids: HashMap<String, Tally>,
    pub models: BTreeMap<Provider, BTreeMap<String, Seen>>,
    pub dirty: bool,
}

/// Tokens of a usage triple `(input, cached, output)`.
pub fn counts(usage: (i64, i64, i64)) -> Counts {
    let n = |v: i64| v.max(0) as u64;
    Counts {
        requests: 1,
        input: n(usage.0),
        cached: n(usage.1),
        output: n(usage.2),
        ..Counts::default()
    }
}

impl Book {
    pub fn note(&mut self, id: &str, t: f64, c: &Counts) {
        self.ids.entry(id.to_string()).or_default().note(t, c);
        self.dirty = true;
    }

    /// A request on `provider` named `model` passed the gateway's checks.
    pub fn saw_model(&mut self, provider: Provider, model: &str, t: f64) {
        if model.is_empty() {
            return;
        }
        let day = (t / 86400.0).floor() as i64;
        let list = self.models.entry(provider).or_default();
        let seen = list.entry(model.to_string()).or_default();
        seen.last_at = provider::py_round(t, 3);
        match seen.days.back_mut() {
            Some((d, n)) if *d == day => *n += 1,
            _ => seen.days.push_back((day, 1)),
        }
        while seen.days.front().is_some_and(|(d, _)| *d <= day - DAYS) {
            seen.days.pop_front();
        }
        if list.len() > MAX_MODELS {
            let mut names: Vec<(u64, f64, String)> = list
                .iter()
                .map(|(m, s)| (s.recent(t), s.last_at, m.clone()))
                .collect();
            names.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
            for (_, _, m) in names.into_iter().take(list.len() - MAX_MODELS) {
                list.remove(&m);
            }
        }
        self.dirty = true;
    }

    /// Forgets ids that are gone from the pool (removed donors and consumers).
    pub fn retain_ids(&mut self, keep: impl Fn(&str) -> bool) {
        let before = self.ids.len();
        self.ids.retain(|id, _| keep(id));
        if self.ids.len() != before {
            self.dirty = true;
        }
    }

    /// `v2.usage` of `/api/state`: per id, the last hour, the last 24 hours and the last 7
    /// days (calendar days, UTC), for ids with anything in them.
    pub fn usage_view(&self, t: f64) -> Value {
        let mut out = Map::new();
        for (id, tally) in &self.ids {
            let week = tally.last_days(t, 7);
            if week == Counts::default() && tally.last_minutes(t, 1440) == Counts::default() {
                continue;
            }
            out.insert(
                id.clone(),
                json!({
                    "hour": tally.last_minutes(t, 60).to_json(),
                    "day": tally.last_minutes(t, 1440).to_json(),
                    "week": week.to_json(),
                    "month": tally.last_days(t, DAYS).to_json(),
                }),
            );
        }
        Value::Object(out)
    }

    /// `v2.models` of `/api/state`: per route, the models seen in the last 7 days, most used
    /// first.
    pub fn models_view(&self, t: f64) -> Value {
        let mut out = Map::new();
        for p in Provider::ALL {
            let mut list: Vec<(u64, f64, &String)> = self
                .models
                .get(&p)
                .map(|l| {
                    l.iter()
                        .map(|(m, s)| (s.recent(t), s.last_at, m))
                        .filter(|(n, _, _)| *n > 0)
                        .collect()
                })
                .unwrap_or_default();
            list.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.cmp(b.2)));
            let rows: Vec<Value> = list
                .into_iter()
                .map(|(n, last, m)| json!({"model": m, "requests": n, "last_at": last}))
                .collect();
            out.insert(p.as_str().into(), Value::Array(rows));
        }
        Value::Object(out)
    }

    pub fn encode(&self) -> Vec<u8> {
        let ids: Map<String, Value> = self
            .ids
            .iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(id, t)| {
                let rows = |l: &VecDeque<(i64, Counts)>| -> Value {
                    l.iter()
                        .map(|(n, c)| {
                            let mut row = c.to_row();
                            if let Value::Array(a) = &mut row {
                                a.insert(0, json!(n));
                            }
                            row
                        })
                        .collect()
                };
                (
                    id.clone(),
                    json!({"minutes": rows(&t.minutes), "days": rows(&t.days)}),
                )
            })
            .collect();
        let models: Map<String, Value> = self
            .models
            .iter()
            .map(|(p, list)| {
                let l: Map<String, Value> = list
                    .iter()
                    .map(|(m, s)| {
                        let days: Vec<Value> = s.days.iter().map(|(d, n)| json!([d, n])).collect();
                        (m.clone(), json!({"last_at": s.last_at, "days": days}))
                    })
                    .collect();
                (p.as_str().to_string(), Value::Object(l))
            })
            .collect();
        serde_json::to_vec(&json!({"version": 1, "ids": ids, "models": models})).unwrap_or_default()
    }

    /// Reads `usage.json`; a missing or unreadable file is an empty book (the counts are
    /// for display only).
    pub fn load(path: &Path, t: f64) -> Book {
        let Ok(text) = std::fs::read(path) else {
            return Book::default();
        };
        let Ok(data) = serde_json::from_slice::<Value>(&text) else {
            return Book::default();
        };
        Book::decode(&data, t)
    }

    /// The book from its JSON document (`usage.json`'s content, or its row in the database).
    pub fn decode(data: &Value, t: f64) -> Book {
        let mut book = Book::default();
        let rows = |v: Option<&Value>| -> VecDeque<(i64, Counts)> {
            v.and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|r| {
                            let arr = r.as_array()?;
                            let n = arr.first()?.as_i64()?;
                            let rest = Value::Array(arr[1..].to_vec());
                            Some((n, Counts::from_row(&rest)?))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if let Some(ids) = data.get("ids").and_then(Value::as_object) {
            for (id, v) in ids {
                let mut tally = Tally {
                    minutes: rows(v.get("minutes")),
                    days: rows(v.get("days")),
                };
                tally.prune(t);
                if !tally.is_empty() {
                    book.ids.insert(id.clone(), tally);
                }
            }
        }
        if let Some(models) = data.get("models").and_then(Value::as_object) {
            for (p, list) in models {
                let (Some(p), Some(list)) = (Provider::parse(p), list.as_object()) else {
                    continue;
                };
                let entry = book.models.entry(p).or_default();
                for (m, s) in list.iter().take(MAX_MODELS) {
                    let days = s
                        .get("days")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|r| Some((r.get(0)?.as_i64()?, r.get(1)?.as_u64()?)))
                                .collect()
                        })
                        .unwrap_or_default();
                    let last_at = s.get("last_at").and_then(Value::as_f64).unwrap_or(0.0);
                    entry.insert(m.clone(), Seen { last_at, days });
                }
            }
        }
        book
    }
}

/// `usage.json` beside the state file.
pub fn path_beside(state_path: &Path) -> PathBuf {
    state_path.with_file_name("usage.json")
}

/// Writes `usage.json` every few seconds while something changed.
pub async fn saver(relay: Arc<crate::relay::Relay>) {
    let path = path_beside(&relay.state_path);
    loop {
        tokio::time::sleep(SAVE_EVERY).await;
        let bytes = {
            let mut inner = relay.lock();
            if !inner.usage.dirty {
                continue;
            }
            inner.usage.dirty = false;
            inner.usage.encode()
        };
        if let Some(db) = &relay.db {
            db.save_usage(bytes);
            continue;
        }
        if let Err(e) = crate::store::write(&path, &bytes) {
            tracing::info!(event = "usage_save_failed", error = %e.kind());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: f64 = 1_800_000_000.0;

    #[test]
    fn windows_add_up_and_age_out() {
        let mut book = Book::default();
        book.note("csm_a", T - 7200.0, &counts((100, 50, 10)));
        book.note("csm_a", T - 30.0, &counts((10, 0, 1)));
        book.note("csm_a", T, &counts((5, 0, 1)));
        let tally = &book.ids["csm_a"];
        assert_eq!(tally.last_minutes(T, 60).requests, 2);
        assert_eq!(tally.last_minutes(T, 60).input, 15);
        assert_eq!(tally.last_minutes(T, 1440).requests, 3);
        assert_eq!(tally.last_minutes(T + 86400.0, 1440).requests, 0);
        assert_eq!(tally.last_days(T + 3.0 * 86400.0, 7).requests, 3);
        assert_eq!(tally.last_days(T + 8.0 * 86400.0, 7).requests, 0);
    }

    #[test]
    fn the_file_round_trips_and_keeps_no_more_than_it_shows() {
        let mut book = Book::default();
        book.note("csm_a", T, &counts((10, 5, 2)));
        book.note(
            "csm_a",
            T,
            &Counts {
                refused: 1,
                ..Counts::default()
            },
        );
        book.saw_model(Provider::Claude, "claude-opus-5-5", T);
        book.saw_model(Provider::Claude, "claude-opus-5-5", T + 1.0);
        book.saw_model(Provider::Codex, "gpt-6.1-sol", T);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        std::fs::write(&path, book.encode()).unwrap();
        let back = Book::load(&path, T + 2.0);
        assert_eq!(back.ids, book.ids);
        assert_eq!(back.models, book.models);
        let view = back.usage_view(T + 2.0);
        assert_eq!(view["csm_a"]["hour"]["requests"], 1);
        assert_eq!(view["csm_a"]["hour"]["refused"], 1);
        let models = back.models_view(T + 2.0);
        assert_eq!(models["claude"][0]["model"], "claude-opus-5-5");
        assert_eq!(models["claude"][0]["requests"], 2);
        assert_eq!(models["codex"][0]["requests"], 1);
        // A year later nothing is left.
        let old = Book::load(&path, T + 365.0 * 86400.0);
        assert!(old.ids.is_empty());
        assert_eq!(old.models_view(T + 365.0 * 86400.0)["claude"], json!([]));
    }

    #[test]
    fn model_names_are_capped() {
        let mut book = Book::default();
        for n in 0..(MAX_MODELS + 10) {
            book.saw_model(Provider::Codex, &format!("gpt-x-{n}"), T + n as f64);
        }
        assert_eq!(book.models[&Provider::Codex].len(), MAX_MODELS);
    }
}
