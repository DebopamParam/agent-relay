//! This device's own use of the pool, kept in `usage.json`: totals per agent, the last 30
//! requests, and per-hour sums of its own use and of what it served for the pool (the last
//! 48 hours, so the app can show "today" in the person's own time zone). Counts and timings
//! only, never content. Processes of the same device each add their requests, one at a time
//! under `usage.lock`; a write goes through a temporary file, so a reader never sees half of
//! one.

use crate::config::{self, Paths};
use crate::stamp::Cache;
use protocol::messages::Usage;
use provider::Provider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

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

/// [`load`], for showing it: a file that did not change is not read again.
pub(crate) fn seen(paths: &Paths) -> Arc<Store> {
    static SEEN: Cache<Store> = Cache::new();
    SEEN.get(&paths.usage(), |raw| serde_json::from_slice(raw).ok())
        .unwrap_or_default()
}

fn lock_usage(paths: &Paths) -> std::io::Result<std::fs::File> {
    let lock_path = paths.home.join("usage.lock");
    let mut last_err = None;
    for attempt in 0..3 {
        match config::lock_file(&lock_path).and_then(|f| f.lock().map(|_| f)) {
            Ok(f) => return Ok(f),
            Err(err) => {
                let transient = matches!(
                    err.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                );
                last_err = Some(err);
                if !transient || attempt == 2 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("usage lock unavailable")))
}

/// Reads the file, applies `change` and writes it back, with nobody else in between: neither
/// another request of this process nor another process of this device. If the lock file cannot
/// be acquired, skip the write rather than risking clobbering another process's updates.
fn update(paths: &Paths, change: impl FnOnce(&mut Store)) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(_others) = lock_usage(paths) else {
        return;
    };
    let mut store = load(paths);
    change(&mut store);
    let _ = config::write_json(&paths.usage(), &store);
}

/// Adds one finished request.
pub fn record(paths: &Paths, provider: Provider, status: u16, usage: Usage, seconds: f64) {
    update(paths, |store| add(store, provider, status, usage, seconds));
}

fn add(store: &mut Store, provider: Provider, status: u16, usage: Usage, seconds: f64) {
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
}

/// Adds one request this device served for the pool.
pub fn record_served(paths: &Paths, usage: Usage) {
    update(paths, |store| {
        add_hour(&mut store.served, config::now(), usage)
    });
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

    /// Requests end at the same moment on many threads, and each counts once.
    #[test]
    fn no_request_is_lost_when_many_end_at_once() {
        const THREADS: u64 = 8;
        const EACH: u64 = 25;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let u = Usage {
            input: 10,
            cached: 2,
            output: 3,
        };
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    for _ in 0..EACH {
                        record(&paths, Provider::Codex, 200, u, 0.1);
                        record_served(&paths, u);
                    }
                });
            }
        });
        let n = THREADS * EACH;
        let all = Totals {
            requests: n,
            input: 10 * n,
            cached: 2 * n,
            output: 3 * n,
        };
        for store in [load(&paths), (*seen(&paths)).clone()] {
            assert_eq!(store.totals["codex"], all);
            assert_eq!(store.used_since(0.0), all);
            assert_eq!(store.served_since(0.0), all);
            assert_eq!(store.history.len(), HISTORY);
        }
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Another process of this device (`relay serve` next to the app) holds the lock.
    #[test]
    fn a_request_waits_for_the_other_process() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let other = config::lock_file(&dir.path().join("usage.lock")).unwrap();
        other.lock().unwrap();
        let mut theirs = load(&paths);
        std::thread::scope(|s| {
            let ours = s.spawn(|| record(&paths, Provider::Claude, 200, Usage::default(), 0.1));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!ours.is_finished());
            add(&mut theirs, Provider::Claude, 200, Usage::default(), 0.1);
            config::write_json(&paths.usage(), &theirs).unwrap();
            other.unlock().unwrap();
        });
        assert_eq!(load(&paths).totals["claude"].requests, 2);
    }

    #[test]
    fn blocked_lock_path_does_not_overwrite_usage() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        record(&paths, Provider::Codex, 200, Usage::default(), 0.1);
        assert_eq!(load(&paths).totals["codex"].requests, 1);
        std::fs::remove_file(dir.path().join("usage.lock")).unwrap();
        std::fs::create_dir(dir.path().join("usage.lock")).unwrap();
        record(&paths, Provider::Codex, 200, Usage::default(), 0.1);
        assert_eq!(
            load(&paths).totals["codex"].requests,
            1,
            "failed lock acquisition must not write without mutual exclusion"
        );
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
