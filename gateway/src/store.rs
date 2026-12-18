//! `state.json`: the format `Relay.save()` in server.py wrote, plus the v2 keys (`devices`,
//! `invites`, `min_version`, `models`). The file is written to `state.tmp` with mode 600 and
//! renamed over the old one, so a crash leaves either the old or the new state.
//!
//! Donors and consumers of the retired v1 protocol (enrolled with a key, not an app device)
//! are dropped when the file is read, with one log line; the next save leaves them out.

use policy::consumer::{AppLink, Device, Flag};
use policy::{Budget, Consumer, Donor, WindowState};
use provider::{Provider, Secret, Window};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;

/// What the gateway keeps across restarts.
#[derive(Debug, Default)]
pub struct Saved {
    pub donors: Vec<Donor>,
    pub consumers: Vec<Consumer>,
    pub totals: Map<String, Value>,
    /// App devices, invites and the minimum version.
    pub v2: crate::devices::V2,
}

fn f(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

fn i(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)))
        .unwrap_or(0)
}

fn s(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(String::from)
}

fn per_provider<T>(
    v: Option<&Value>,
    mut each: impl FnMut(&Value) -> Option<T>,
) -> BTreeMap<Provider, T> {
    let mut out = BTreeMap::new();
    if let Some(Value::Object(m)) = v {
        for (k, v) in m {
            if let (Some(p), Some(x)) = (Provider::parse(k), each(v)) {
                out.insert(p, x);
            }
        }
    }
    out
}

fn per_window<T>(
    v: &Value,
    mut each: impl FnMut(&Value) -> Option<T>,
) -> Option<BTreeMap<Window, T>> {
    let m = v.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in m {
        if let (Some(w), Some(x)) = (Window::parse(k), each(v)) {
            out.insert(w, x);
        }
    }
    Some(out)
}

fn window_from(v: &Value) -> Option<WindowState> {
    let m = v.as_object()?;
    let pairs = |key: &str| -> Vec<(f64, f64)> {
        m.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        let p = p.as_array()?;
                        Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(WindowState {
        base: f(m.get("base"))?,
        pct: f(m.get("pct"))?,
        reported_pct: f(m.get("reported_pct")),
        reset_at: f(m.get("reset_at")),
        read_at: f(m.get("read_at")),
        endpoint: m.get("source").and_then(Value::as_str) == Some("endpoint"),
        since: f(m.get("since")),
        pre: f(m.get("pre")).unwrap_or(0.0),
        recent: pairs("recent"),
        floor: f(m.get("floor")).unwrap_or(0.0),
        strong: m.get("strong").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn window_json(w: &WindowState) -> Value {
    let mut m = Map::new();
    m.insert("base".into(), json!(w.base));
    m.insert("pct".into(), json!(w.pct));
    if let Some(pct) = w.reported_pct {
        m.insert("reported_pct".into(), json!(pct));
    }
    m.insert("reset_at".into(), json!(w.reset_at));
    if let Some(t) = w.read_at {
        m.insert("read_at".into(), json!(t));
    }
    if w.endpoint {
        m.insert("source".into(), json!("endpoint"));
    }
    if let Some(t) = w.since {
        m.insert("since".into(), json!(t));
    }
    m.insert("pre".into(), json!(w.pre));
    let recent: Vec<Value> = w.recent.iter().map(|(a, b)| json!([a, b])).collect();
    m.insert("recent".into(), Value::Array(recent));
    m.insert("floor".into(), json!(w.floor));
    m.insert("strong".into(), json!(w.strong));
    Value::Object(m)
}

/// A donor as `Donor.saved()` writes it. Fields kept in memory only start empty.
pub fn donor_from(v: &Value) -> Result<Donor, String> {
    let m = v.as_object().ok_or("a donor is not an object")?;
    let id = s(m.get("id")).ok_or("a donor has no id")?;
    let mut d = Donor::new(
        id,
        s(m.get("name")).unwrap_or_default(),
        s(m.get("token_sha")).unwrap_or_default(),
        f(m.get("created_at")).unwrap_or(0.0),
        per_provider(m.get("shares"), |w| per_window(w, Value::as_f64)),
    );
    d.account_of = s(m.get("account_of"));
    d.used_tokens = i(m.get("used_tokens"));
    d.requests = i(m.get("requests"));
    d.paused = m.get("paused").and_then(Value::as_bool).unwrap_or(false);
    d.limited_until = per_provider(m.get("limited_until"), Value::as_f64);
    d.codex_benched_at = f(m.get("codex_benched_at"));
    d.codex_usage = m
        .get("codex_usage")
        .and_then(|v| serde_json::from_value::<provider::CodexUsageReading>(v.clone()).ok())
        .filter(|r| r.valid());
    d.windows = per_provider(m.get("windows"), |w| per_window(w, window_from));
    d.tokens = per_provider(m.get("tokens"), |v| Some(i(Some(v))));
    Ok(d)
}

pub fn donor_json(d: &Donor) -> Value {
    let shares: Map<String, Value> = d
        .shares
        .iter()
        .map(|(p, ws)| {
            let ws: Map<String, Value> = ws
                .iter()
                .map(|(w, v)| (w.as_str().into(), json!(v)))
                .collect();
            (p.as_str().into(), Value::Object(ws))
        })
        .collect();
    let windows: Map<String, Value> = d
        .windows
        .iter()
        .map(|(p, ws)| {
            let ws: Map<String, Value> = ws
                .iter()
                .map(|(w, v)| (w.as_str().into(), window_json(v)))
                .collect();
            (p.as_str().into(), Value::Object(ws))
        })
        .collect();
    let limited: Map<String, Value> = d
        .limited_until
        .iter()
        .map(|(p, t)| (p.as_str().into(), json!(t)))
        .collect();
    let tokens: Map<String, Value> = d
        .tokens
        .iter()
        .map(|(p, n)| (p.as_str().into(), json!(n)))
        .collect();
    let mut value = json!({
        "id": d.id, "name": d.name, "token_sha": d.token_sha, "created_at": d.created_at,
        "shares": shares, "used_tokens": d.used_tokens, "requests": d.requests, "paused": d.paused,
        "limited_until": limited, "windows": windows, "tokens": tokens,
    });
    if let Some(base) = &d.account_of {
        value["account_of"] = json!(base);
    }
    if let Some(at) = d.codex_benched_at {
        value["codex_benched_at"] = json!(at);
    }
    if let Some(usage) = d.codex_usage {
        value["codex_usage"] = json!(usage);
    }
    value
}

/// A consumer as `Consumer.saved()` writes it.
pub fn consumer_from(v: &Value) -> Result<Consumer, String> {
    let m = v.as_object().ok_or("a consumer is not an object")?;
    let id = s(m.get("id")).ok_or("a consumer has no id")?;
    let mut c = Consumer::new(
        id,
        s(m.get("name")).unwrap_or_default(),
        s(m.get("token_sha")).unwrap_or_default(),
        f(m.get("created_at")).unwrap_or(0.0),
    );
    c.last_seen = f(m.get("last_seen"));
    c.requests = i(m.get("requests"));
    c.device = m.get("device").and_then(Value::as_object).map(|d| Device {
        id: s(d.get("id")).unwrap_or_default(),
        secret: Secret::new(s(d.get("secret")).unwrap_or_default()),
        bound_at: f(d.get("bound_at")).unwrap_or(0.0),
        ip: s(d.get("ip")).unwrap_or_default(),
    });
    if let Some(b) = m.get("budget").and_then(Value::as_object) {
        let base = Budget::default();
        let get = |k: &str, d: i64| b.get(k).map_or(d, |v| i(Some(v)));
        c.budget = Budget {
            hour: get("hour", base.hour),
            day: get("day", base.day),
            parallel: get("parallel", base.parallel),
        };
    }
    c.usage = m
        .get("usage")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|u| {
                    let u = u.as_array()?;
                    Some((i(u.first()), u.get(1)?.as_f64()?))
                })
                .collect()
        })
        .unwrap_or_default();
    c.flags = m
        .get("flags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let x = x.as_object()?;
                    Some(Flag {
                        at: f(x.get("at")).unwrap_or(0.0),
                        kind: s(x.get("kind")).unwrap_or_default(),
                        detail: s(x.get("detail")).unwrap_or_default(),
                        n: x.get("n").and_then(Value::as_u64).unwrap_or(1) as u32,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    c.flag_count = i(m.get("flag_count"));
    c.last_ip = s(m.get("last_ip"));
    c.key_expires = f(m.get("key_expires"));
    c.donor_id = s(m.get("donor_id"));
    c.app = m.get("app").and_then(Value::as_object).and_then(|a| {
        Some(AppLink {
            id: s(a.get("id"))?,
            bound_at: f(a.get("bound_at")).unwrap_or(0.0),
        })
    });
    Ok(c)
}

pub fn consumer_json(c: &Consumer) -> Value {
    let device = c.device.as_ref().map(
        |d| json!({"id": d.id, "secret": d.secret.expose(), "bound_at": d.bound_at, "ip": d.ip}),
    );
    let usage: Vec<Value> = c.usage.iter().map(|(m, n)| json!([m, n])).collect();
    let mut out = json!({
        "id": c.id, "name": c.name, "token_sha": c.token_sha, "created_at": c.created_at,
        "last_seen": c.last_seen, "requests": c.requests, "device": device, "budget": c.budget,
        "usage": usage, "flags": c.flags, "flag_count": c.flag_count, "last_ip": c.last_ip,
        "key_expires": c.key_expires, "donor_id": c.donor_id,
    });
    if let (Some(a), Value::Object(m)) = (&c.app, &mut out) {
        m.insert("app".into(), json!({"id": a.id, "bound_at": a.bound_at}));
    }
    out
}

/// Reads the state file; a missing file is an empty state.
pub fn load(path: &Path) -> Result<Saved, String> {
    let text = match std::fs::read(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Saved::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let data: Value = serde_json::from_slice(&text)
        .map_err(|e| format!("{} is not JSON: {e}", path.display()))?;
    decode(&data)
}

/// The state from its JSON document: `state.json`'s content, or the document `crate::db`
/// puts back together from its tables.
pub fn decode(data: &Value) -> Result<Saved, String> {
    let list = |key: &str| {
        data.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut saved = Saved::default();
    let (mut v1_donors, mut v1_consumers) = (0, 0);
    for d in list("donors") {
        let d = donor_from(&d)?;
        if is_v2(&d.token_sha) {
            saved.donors.push(d);
        } else {
            v1_donors += 1;
        }
    }
    for c in list("consumers") {
        let c = consumer_from(&c)?;
        if is_v2(&c.token_sha) || c.app.is_some() {
            saved.consumers.push(c);
        } else {
            v1_consumers += 1;
        }
    }
    if let Some(t) = data.get("totals").and_then(Value::as_object) {
        saved.totals = t.clone();
    }
    saved.v2 = crate::devices::load(data);
    // Older state files allowed admin caps up to 100%.
    for shares in saved
        .donors
        .iter_mut()
        .map(|d| &mut d.shares)
        .chain(saved.v2.invites.iter_mut().map(|i| &mut i.shares))
    {
        for share in shares.values_mut().flat_map(|s| s.values_mut()) {
            if *share > crate::admin::ADMIN_SHARE_CAP {
                *share = crate::admin::ADMIN_SHARE_CAP;
            }
        }
    }
    if v1_donors + v1_consumers > 0 {
        tracing::info!(
            event = "v1_dropped",
            donors = v1_donors,
            consumers = v1_consumers
        );
        forget_dropped(&mut saved);
    }
    Ok(saved)
}

/// A v2 member's key digest: `v2:<device id>` (see `devices::join`).
fn is_v2(token_sha: &str) -> bool {
    token_sha.starts_with("v2:")
}

/// After v1 entries were dropped: no link points at one, and a device left with no role goes.
fn forget_dropped(saved: &mut Saved) {
    let donors: Vec<String> = saved.donors.iter().map(|d| d.id.clone()).collect();
    let consumers: Vec<String> = saved.consumers.iter().map(|c| c.id.clone()).collect();
    for c in &mut saved.consumers {
        if c.donor_id.as_ref().is_some_and(|d| !donors.contains(d)) {
            c.donor_id = None;
        }
    }
    for d in &mut saved.v2.devices {
        if d.donor_id.as_ref().is_some_and(|x| !donors.contains(x)) {
            d.donor_id = None;
        }
        if d.consumer_id
            .as_ref()
            .is_some_and(|x| !consumers.contains(x))
        {
            d.consumer_id = None;
        }
    }
    saved
        .v2
        .devices
        .retain(|d| d.donor_id.is_some() || d.consumer_id.is_some());
}

/// `json.dumps(data, indent=1)`, as server.py wrote the file. The v2 keys are written once
/// there is something in them.
pub fn encode(
    donors: &[Donor],
    consumers: &[Consumer],
    totals: &Map<String, Value>,
    v2: &crate::devices::V2,
) -> Vec<u8> {
    let data = document(donors, consumers, totals, v2);
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    serde::Serialize::serialize(&data, &mut ser).expect("JSON values always serialize");
    out
}

/// The state as one JSON document, `state.json`'s content. Hosted access tokens are never
/// part of it: they live in the RAM-only vault (`crate::hosted`), and only grant metadata is
/// saved.
pub fn document(
    donors: &[Donor],
    consumers: &[Consumer],
    totals: &Map<String, Value>,
    v2: &crate::devices::V2,
) -> Value {
    let mut data = json!({
        "donors": donors.iter().map(donor_json).collect::<Vec<_>>(),
        "consumers": consumers.iter().map(consumer_json).collect::<Vec<_>>(),
        "totals": totals,
    });
    if *v2 != crate::devices::V2::default() {
        if let Value::Object(m) = &mut data {
            m.extend(crate::devices::saved(v2));
        }
    }
    data
}

/// Writes atomically: `state.tmp` with mode 600, then renamed over `state.json`.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts.open(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A scratch directory, removed when dropped.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir =
                std::env::temp_dir().join(format!("relay-store-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) const V2_STATE: &str = r#"{
 "donors": [{"id": "dnr_a1b2c3", "name": "Mac", "token_sha": "v2:app_0a0b0c", "created_at": 1763800000.5,
   "shares": {"codex": {"5h": 20.0, "week": 10.0}}, "used_tokens": 1200, "requests": 3, "paused": false,
   "limited_until": {"codex": 1763803600.0},
   "windows": {"codex": {"5h": {"base": 8.0, "pct": 12.0, "reset_at": 1763810000, "read_at": 1763800100.0,
     "since": 1763800000.0, "pre": 0.0, "recent": [[1763800090.0, 1500.0]], "floor": 2500.0, "strong": true},
     "week": {"base": 30.0, "pct": 31.0, "reset_at": null}}},
   "tokens": {"codex": 1200}}],
 "consumers": [{"id": "csm_d4e5f6", "name": "Desk", "token_sha": "v2:app_0d0e0f", "created_at": 1763700000.25,
   "last_seen": null, "requests": 0, "device": null,
   "budget": {"hour": 5000000, "day": 10000000, "parallel": 30}, "usage": [[29395000, 1234.5]],
   "flags": [{"at": 1763700002.0, "kind": "no_system", "detail": "gpt-6", "n": 2}, {"at": 1.0, "kind": "old", "detail": ""}],
   "flag_count": 3, "last_ip": "127.0.0.1", "key_expires": null, "donor_id": "dnr_a1b2c3",
   "app": {"id": "app_0d0e0f", "bound_at": 1763700001.0}}],
 "totals": {"requests": 3, "failed": 1, "input_tokens": 10, "cached_tokens": 5, "output_tokens": 2, "future": 7},
 "devices": [
  {"id": "app_0a0b0c", "name": "Mac", "person": "Sam", "public_key": "a2V5", "donor_id": "dnr_a1b2c3", "created_at": 1763800000.5},
  {"id": "app_0d0e0f", "name": "Desk", "person": "Sam", "public_key": "a2V5", "consumer_id": "csm_d4e5f6", "created_at": 1763700000.25}
 ]
}"#;

    #[test]
    fn a_v2_state_file_round_trips() {
        let dir = Scratch::new("v2");
        let path = dir.0.join("state.json");
        std::fs::write(&path, V2_STATE).unwrap();
        let saved = load(&path).unwrap();
        assert_eq!(saved.donors.len(), 1);
        let d = &saved.donors[0];
        let w = &d.windows[&Provider::Codex][&Window::FiveHour];
        assert_eq!(
            (w.base, w.pct, w.floor, w.strong),
            (8.0, 12.0, 2500.0, true)
        );
        assert_eq!(w.recent, vec![(1763800090.0, 1500.0)]);
        assert_eq!(d.windows[&Provider::Codex][&Window::Week].read_at, None);
        let c = &saved.consumers[0];
        assert_eq!(c.app.as_ref().unwrap().id, "app_0d0e0f");
        assert_eq!(c.donor_id.as_deref(), Some("dnr_a1b2c3"));
        assert_eq!(c.flags[1].n, 1);
        assert_eq!(saved.totals["future"], 7);
        assert_eq!(saved.v2.devices.len(), 2);

        write(
            &path,
            &encode(&saved.donors, &saved.consumers, &saved.totals, &saved.v2),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let again = load(&path).unwrap();
        assert_eq!(donor_json(&again.donors[0]), donor_json(d));
        assert_eq!(consumer_json(&again.consumers[0]), consumer_json(c));
        assert_eq!(again.v2, saved.v2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\n \""), "indent=1 like json.dumps");
    }

    #[test]
    fn v1_donors_and_consumers_are_dropped_on_load() {
        let dir = Scratch::new("v1");
        let path = dir.0.join("state.json");
        let mut data: Value = serde_json::from_str(V2_STATE).unwrap();
        // A v1 donor that the v2 consumer prefers, and a v1 consumer with a device secret.
        data["donors"].as_array_mut().unwrap().push(json!({
            "id": "dnr_old000", "name": "Old", "token_sha": "ab", "created_at": 1.0,
            "shares": {"claude": {"5h": 20.0, "week": 10.0}}}));
        data["consumers"][0]["donor_id"] = json!("dnr_old000");
        data["consumers"].as_array_mut().unwrap().push(json!({
            "id": "csm_old000", "name": "Laptop", "token_sha": "cd", "created_at": 1.0,
            "device": {"id": "dev_0a0b0c", "secret": "s3cr3t", "bound_at": 2.0, "ip": "127.0.0.1"},
            "budget": {"hour": 5, "day": 10, "parallel": 1}}));
        // A device that only used the v1 consumer goes with it.
        data["devices"].as_array_mut().unwrap().push(json!({
            "id": "app_0g0h0i", "name": "Old", "person": "Sam", "public_key": "a2V5",
            "consumer_id": "csm_old000", "created_at": 1.0}));
        std::fs::write(&path, data.to_string()).unwrap();
        let saved = load(&path).unwrap();
        let donors: Vec<&str> = saved.donors.iter().map(|d| d.id.as_str()).collect();
        let consumers: Vec<&str> = saved.consumers.iter().map(|c| c.id.as_str()).collect();
        let devices: Vec<&str> = saved.v2.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(donors, ["dnr_a1b2c3"]);
        assert_eq!(consumers, ["csm_d4e5f6"]);
        assert_eq!(devices, ["app_0a0b0c", "app_0d0e0f"]);
        assert_eq!(saved.consumers[0].donor_id, None);
        let text = String::from_utf8(encode(
            &saved.donors,
            &saved.consumers,
            &saved.totals,
            &saved.v2,
        ))
        .unwrap();
        assert!(!text.contains("s3cr3t") && !text.contains("_old000"));
    }
}
