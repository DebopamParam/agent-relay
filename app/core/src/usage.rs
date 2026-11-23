//! This device's own use of the pool, kept in `usage.json`: totals per agent and the last 30
//! requests. Counts and timings only, never content. Processes of the same device each add
//! their requests; a write goes through a temporary file, so a reader never sees half of one.

use crate::config::{self, Paths};
use protocol::messages::Usage;
use provider::Provider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

const HISTORY: usize = 30;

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
}

pub fn load(paths: &Paths) -> Store {
    config::read_json(&paths.usage()).unwrap_or_default()
}

/// Adds one finished request.
pub fn record(paths: &Paths, provider: Provider, status: u16, usage: Usage, seconds: f64) {
    let mut store = load(paths);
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
    }
}
