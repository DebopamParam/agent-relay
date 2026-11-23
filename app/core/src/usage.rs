//! This device's own use of the pool, kept in `usage.json`: totals per agent, the last 30
//! requests, and per-hour sums of its own use and of what it served for the pool (the last
//! 48 hours, so the app can show "today" in the person's own time zone). Counts and timings
//! only, never content. Processes of the same device each add
//! their requests; a write goes through a temporary file, so a reader never sees half of one.

use crate::config::{self, Paths};
use protocol::messages::Usage;
use provider::Provider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

const HISTORY: usize = 30;
/// Hour buckets kept, for "today" in any time zone.
const HOURS: usize = 48;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub requests: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub at: f64,
    pub provider: String,
    pub status: u16,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub seconds: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub totals: BTreeMap<String, Totals>,
    #[serde(default)]
    pub history: VecDeque<Entry>,
    /// This device's own use per hour, keyed by Unix hour (seconds / 3600).
    #[serde(default)]
    pub hours: BTreeMap<u64, Totals>,
    /// What this device served for the pool, per hour.
    #[serde(default)]
    pub served: BTreeMap<u64, Totals>,
}

impl Store {
    /// Own use since `t` (Unix seconds, for example the person's local midnight).
    pub fn used_since(&self, t: f64) -> Totals {
        sum_since(&self.hours, t)
    }

    /// Served for the pool since `t`.
    pub fn served_since(&self, t: f64) -> Totals {
        sum_since(&self.served, t)
    }
}

/// The buckets whose hour starts at or after `t`. An hour that straddles `t` (half-hour time
/// zones) counts in full.
fn sum_since(map: &BTreeMap<u64, Totals>, t: f64) -> Totals {
    let first = (t.max(0.0) / 3600.0).floor() as u64;
    let mut out = Totals::default();
    for (_, b) in map.range(first..) {
        out.requests += b.requests;
        out.input += b.input;
        out.cached += b.cached;
        out.output += b.output;
    }
    out
}

fn add_hour(map: &mut BTreeMap<u64, Totals>, at: f64, usage: Usage) {
    let b = map.entry((at.max(0.0) / 3600.0) as u64).or_default();
    b.requests += 1;
    b.input += usage.input;
    b.cached += usage.cached;
    b.output += usage.output;
    while map.len() > HOURS {
        map.pop_first();
    }
}

pub fn load(paths: &Paths) -> Store {
    config::read_json(&paths.usage()).unwrap_or_default()
}

/// Adds one finished request.
pub fn record(paths: &Paths, provider: Provider, status: u16, usage: Usage, seconds: f64) {
    let mut store = load(paths);
    add_hour(&mut store.hours, config::now(), usage);
    let t = store
        .totals
        .entry(provider.as_str().to_string())
        .or_default();
    t.requests += 1;
    t.input += usage.input;
    t.cached += usage.cached;
    t.output += usage.output;
    store.history.push_back(Entry {
        at: provider::py_round(config::now(), 3),
        provider: provider.as_str().into(),
        status,
        input: usage.input,
        cached: usage.cached,
        output: usage.output,
        seconds: provider::py_round(seconds, 2),
    });
    while store.history.len() > HISTORY {
        store.history.pop_front();
    }
    let _ = config::write_json(&paths.usage(), &store);
}

/// Adds one request this device served for the pool.
pub fn record_served(paths: &Paths, usage: Usage) {
    let mut store = load(paths);
    add_hour(&mut store.served, config::now(), usage);
    let _ = config::write_json(&paths.usage(), &store);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_totals_and_thirty_entries() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        for _ in 0..35 {
            record(
                &paths,
                Provider::Claude,
                200,
                Usage {
                    input: 10,
                    cached: 2,
                    output: 3,
                },
                0.5,
            );
        }
        let s = load(&paths);
        assert_eq!(s.history.len(), 30);
        assert_eq!(s.totals["claude"].requests, 35);
        assert_eq!(s.totals["claude"].input, 350);
        assert_eq!(s.used_since(config::now() - 3600.0).requests, 35);
        assert_eq!(s.served_since(0.0).requests, 0);
        record_served(
            &paths,
            Usage {
                input: 7,
                cached: 0,
                output: 1,
            },
        );
        assert_eq!(load(&paths).served_since(0.0).input, 7);
    }

    #[test]
    fn today_counts_hours_from_local_midnight_and_keeps_48() {
        let mut map = BTreeMap::new();
        let u = Usage {
            input: 1,
            cached: 0,
            output: 2,
        };
        for h in 0..60u64 {
            add_hour(&mut map, (h * 3600 + 10) as f64, u);
        }
        assert_eq!(map.len(), 48);
        assert_eq!(*map.keys().next().unwrap(), 12);
        // Midnight at hour 50 (any zone): hours 50..59 count.
        let t = sum_since(&map, 50.0 * 3600.0);
        assert_eq!((t.requests, t.input, t.output), (10, 10, 20));
        // A half-hour zone: the straddling hour counts in full.
        assert_eq!(sum_since(&map, 50.5 * 3600.0).requests, 10);
        assert_eq!(sum_since(&map, 0.0).requests, 48);
    }
}
