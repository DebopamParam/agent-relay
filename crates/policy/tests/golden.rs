//! Replays the golden cases that `deprecated/tests/golden/record.py` recorded from the frozen
//! v1 gateway (now `deprecated/gateway/server.py`), and expects the same answers.
//!
//! Where the port differs on purpose (see PORTING.md), the rule is spelled out next to the
//! comparison that allows it, and [`KNOWN`] names the individual cases it covers, so a new
//! mismatch never hides behind an old one.

use base64::Engine as _;
use policy::consts::DEFAULT_OWNER_SHARE;
use policy::donor::clean_owner;
use policy::json::{self, Json, Object};
use policy::relay;
use policy::{
    apply_policy, canonical_body, donor_fault, parse_budget, parse_owner, request::prefix_chain,
    route, session_ids, session_key, Budget, Config, Donor, Fault, FaultState, Provider, Quota,
    Window, WindowState,
};
use provider::{quota_from_meta, Meta, UsageScanner};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

/// Cases where the port answers differently on purpose, with the PORTING.md entry.
const KNOWN: &[(&str, &str)] = &[
    ("utf16", "JSON input: UTF-16 and UTF-32 bodies are refused"),
    (
        "utf16le_no_bom",
        "JSON input: UTF-16 and UTF-32 bodies are refused",
    ),
    (
        "lone_high_surrogate",
        "JSON input: lone surrogates are refused",
    ),
    (
        "lone_low_surrogate",
        "JSON input: lone surrogates are refused",
    ),
    ("deep_300", "JSON input: nesting deeper than 256 is refused"),
    (
        "owner_nan",
        "parse_owner: NaN and 1e400 refuse the whole header",
    ),
    (
        "owner_1e400",
        "parse_owner: NaN and 1e400 refuse the whole header",
    ),
];

fn known(name: &str) -> bool {
    KNOWN.iter().any(|(n, _)| *n == name)
}

fn load(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("golden file is JSON")
}

fn b64(text: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text.as_str().expect("base64 text"))
        .expect("base64")
}

/// Collects mismatches and fails once with all of them.
#[derive(Default)]
struct Report {
    checked: usize,
    failures: Vec<String>,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl FnOnce() -> String) {
        self.checked += 1;
        if !ok {
            self.failures.push(format!("{name}: {}", detail()));
        }
    }

    fn finish(self, file: &str) {
        let n = self.failures.len();
        let shown: Vec<&String> = self.failures.iter().take(25).collect();
        assert!(
            n == 0,
            "{file}: {n} of {} checks differ from server.py:\n{shown:#?}",
            self.checked
        );
        assert!(self.checked > 0, "{file}: nothing checked");
    }
}

/// Numbers equal to 1e-9 relative (or 1e-9 absolute near zero); everything else exactly.
fn same(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
        }
        (Value::Object(a), Value::Number(_)) if a.contains_key("nonfinite") => false,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => want == got,
    }
}

/// A float as record.py writes it: non-finite values as {"nonfinite": ...}.
fn num(x: f64) -> Value {
    if x.is_nan() {
        json!({"nonfinite": "nan"})
    } else if x.is_infinite() {
        json!({"nonfinite": if x > 0.0 { "inf" } else { "-inf" }})
    } else {
        json!(x)
    }
}

fn provider(v: &Value) -> Provider {
    Provider::parse(v.as_str().expect("provider name")).expect("known provider")
}

fn f(v: &Value) -> f64 {
    v.as_f64()
        .unwrap_or_else(|| panic!("number expected, got {v}"))
}

fn opt_f(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

fn object(v: &Value) -> Option<Object> {
    if v.is_null() {
        return None;
    }
    match json::parse(v.to_string().as_bytes()).expect("recorded JSON parses") {
        Json::Object(o) => Some(o),
        _ => None,
    }
}

fn meta(v: &Value) -> Meta {
    v.as_object()
        .expect("meta object")
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str().expect("meta values are strings").to_string(),
            )
        })
        .collect()
}

fn per_provider<T>(v: &Value, each: impl Fn(&Value) -> T) -> BTreeMap<Provider, T> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(p, x)| (Provider::parse(p).unwrap(), each(x)))
        .collect()
}

fn per_window<T>(v: &Value, each: impl Fn(&Value) -> T) -> BTreeMap<Window, T> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(w, x)| (Window::parse(w).unwrap(), each(x)))
        .collect()
}

fn window_state(v: &Value) -> WindowState {
    WindowState {
        base: f(&v["base"]),
        pct: f(&v["pct"]),
        reported_pct: None,
        reset_at: opt_f(v.get("reset_at")),
        read_at: opt_f(v.get("read_at")),
        endpoint: false,
        since: opt_f(v.get("since")),
        pre: opt_f(v.get("pre")).unwrap_or(0.0),
        recent: v
            .get("recent")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|p| (f(&p[0]), f(&p[1])))
            .collect(),
        floor: opt_f(v.get("floor")).unwrap_or(0.0),
        strong: v.get("strong").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// `build_donor` in record.py.
fn build_donor(spec: &Value) -> Donor {
    let id = spec["id"].as_str().unwrap();
    let mut d = Donor::new(
        id,
        id,
        "sha",
        0.0,
        per_provider(&spec["shares"], |ws| per_window(ws, f)),
    );
    d.windows = per_provider(&spec["windows"], |ws| per_window(ws, window_state));
    d.last_seen = f(&spec["last_seen"]);
    d.beats = spec["beats"].as_bool().unwrap();
    d.slots = spec["slots"].as_i64().unwrap();
    d.paused = spec["paused"].as_bool().unwrap();
    d.active_jobs = spec["active_jobs"].as_i64().unwrap();
    d.logins = spec["logins"]
        .as_array()
        .map(|ps| ps.iter().map(provider).collect());
    d.owner = clean_owner(&spec["owner"]);
    // The frozen v1 cases used the admin's full share when the owner left a window unset.
    // Replay those effective limits as explicit choices so the routing comparisons still hold.
    for (&provider, windows) in &d.shares {
        for (&window, &cap) in windows {
            if cap > DEFAULT_OWNER_SHARE {
                d.owner
                    .shares
                    .entry(provider)
                    .or_default()
                    .entry(window)
                    .or_insert(cap);
            }
        }
    }
    d.limited_until = per_provider(&spec["limited_until"], f);
    d.recent = per_provider(&spec["recent"], |r| (f(&r[0]), f(&r[1])));
    d.pending = per_provider(&spec["pending"], f);
    d.inflight = per_provider(&spec["inflight"], f);
    d.faults = per_provider(&spec["faults"], |x| Fault {
        state: match x["state"].as_str().unwrap() {
            "login_rejected" => FaultState::LoginRejected,
            _ => FaultState::Unreachable,
        },
        until: f(&x["until"]),
        dropped: x["dropped"].as_bool().unwrap(),
    });
    for _ in 0..spec["queued"].as_u64().unwrap() {
        d.jobs.push_back("queued".into());
    }
    d
}

fn pair(p: (f64, Option<f64>)) -> Value {
    json!([p.0, p.1])
}

/// `donor_view` in record.py.
fn donor_view(cfg: &Config, d: &Donor, t: f64, cost: f64) -> Value {
    let mut providers = serde_json::Map::new();
    for &p in d.shares.keys() {
        let mut windows = serde_json::Map::new();
        for w in Window::ALL {
            windows.insert(
                w.as_str().into(),
                json!({
                    "donated": d.donated(p, w, t), "tokens_per_pct": d.tokens_per_pct(p, w, t),
                    "predicted": pair(d.predicted(p, w, t, false)), "settled": pair(d.predicted(p, w, t, true)),
                    "share": d.share(p, w),
                }),
            );
        }
        providers.insert(
            p.as_str().into(),
            json!({
                "state": d.provider_state(cfg, p, t, false).as_str(),
                "settled_state": d.provider_state(cfg, p, t, true).as_str(),
                "eligible": d.eligible(cfg, p, t), "eligible_soon": d.eligible_soon(cfg, p, t),
                "headroom": num(d.headroom(p, t, false)), "fits": d.fits(p, cost, t),
                "over_ceiling": d.over_ceiling(cfg, p, t, false), "load": d.load(p, t), "windows": windows,
            }),
        );
    }
    json!({
        "state": d.state(cfg, t).as_str(), "paused_by": d.paused_by(), "alive": d.alive(t),
        "free_slots": d.free_slots(), "providers": providers,
    })
}

/// The first differing path between two values, for failure messages.
fn diff(want: &Value, got: &Value, path: &str) -> Option<String> {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .find_map(|(k, v)| diff(v, b.get(k).unwrap_or(&Value::Null), &format!("{path}.{k}")))
            .or_else(|| (a.len() != b.len()).then(|| format!("{path}: keys differ"))),
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (x, y))| diff(x, y, &format!("{path}[{i}]"))),
        _ => (!same(want, got)).then(|| format!("{path}: want {want}, got {got}")),
    }
}

// --- the replays ------------------------------------------------------------------------

#[test]
fn canonical_body_matches_server_py() {
    let mut r = Report::default();
    for case in load("canonical_body") {
        let name = case["name"].as_str().unwrap();
        let got = canonical_body(&b64(&case["body_b64"]));
        let ok = match (&case["out"], &got) {
            (Value::String(want), Ok((_, out))) => want.as_bytes() == out.as_slice(),
            (Value::Null, Err(_)) => true,
            _ => known(name),
        };
        r.check(name, ok, || {
            format!(
                "want {}, got {:?}",
                case.get("out").unwrap_or(&case["error"]),
                got.map(|g| String::from_utf8_lossy(&g.1).into_owned())
            )
        });
    }
    r.finish("canonical_body");
}

#[test]
fn apply_policy_matches_server_py() {
    let mut r = Report::default();
    for case in load("apply_policy") {
        let name = case["name"].as_str().unwrap();
        let cfg = Config {
            max_effort: case["max_effort"].as_str().unwrap().into(),
            max_output_tokens: case["max_output_tokens"].as_u64().unwrap(),
            ..Config::default()
        };
        let (mut body, _) = canonical_body(case["body"].as_str().unwrap().as_bytes())
            .expect("recorded body parses");
        let got = apply_policy(
            &cfg,
            provider(&case["provider"]),
            case["path"].as_str().unwrap(),
            &mut body,
        );
        let got = match got {
            Ok(adjusted) => json!({"adjusted": adjusted, "out": Json::Object(body).dumps()}),
            Err(e) => json!({"refused": {"code": e.code, "message": e.message, "why": e.why}}),
        };
        let want = match case.get("refused") {
            Some(refused) => json!({ "refused": refused }),
            // v1 passed two Messages fields through to count_tokens. Compare the
            // entire recorded output in its original order, minus just those fields.
            None if case["path"] == "/v1/messages/count_tokens" => {
                let (mut expected, _) =
                    canonical_body(case["out"].as_str().unwrap().as_bytes()).unwrap();
                expected.remove("metadata");
                expected.remove("context_management");
                json!({"adjusted": case["adjusted"], "out": Json::Object(expected).dumps()})
            }
            None => json!({"adjusted": case["adjusted"], "out": case["out"]}),
        };
        r.check(name, same(&want, &got), || {
            diff(&want, &got, "").unwrap_or_default()
        });
    }
    r.finish("apply_policy");
}

#[test]
fn route_and_donor_estimates_match_server_py() {
    // v1 never retried a login kept out by old readings.
    let cfg = Config {
        probe_after_seconds: f64::INFINITY,
        ..Config::default()
    };
    let mut r = Report::default();
    for case in load("route") {
        let name = case["name"].as_str().unwrap();
        let t = f(&case["t"]);
        let donors: Vec<Donor> = case["donors"]
            .as_array()
            .unwrap()
            .iter()
            .map(build_donor)
            .collect();
        let refs: Vec<&Donor> = donors.iter().collect();
        let pinned = case["pinned"].as_u64().map(|i| &donors[i as usize]);
        let cached: HashMap<String, f64> = case["cached"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), f(v)))
            .collect();
        let (donor, how) = route(
            &cfg,
            &refs,
            pinned,
            t,
            provider(&case["provider"]),
            f(&case["size"]),
            &cached,
            case["idle"].as_bool().unwrap(),
        );
        let got = json!({"donor": donor.map(|d| d.id.clone()), "how": how.map(|h| h.as_str())});
        let want = json!({"donor": case["donor"], "how": case["how"]});
        r.check(name, got == want, || {
            format!("route: want {want}, got {got}")
        });
        let cost = f(&case["cost"]);
        for (i, (d, want)) in donors
            .iter()
            .zip(case["views"].as_array().unwrap())
            .enumerate()
        {
            let got = donor_view(&cfg, d, t, cost);
            r.check(&format!("{name} donor {i}"), same(want, &got), || {
                diff(want, &got, "").unwrap_or_default()
            });
        }
    }
    r.finish("route");
}

#[test]
fn estimate_timelines_match_server_py() {
    let cfg = Config::default();
    let mut r = Report::default();
    for case in load("estimate") {
        let name = case["name"].as_str().unwrap();
        let mut d = build_donor(&case["donor"]);
        for (i, (op, want)) in case["ops"]
            .as_array()
            .unwrap()
            .iter()
            .zip(case["views"].as_array().unwrap())
            .enumerate()
        {
            let t = f(&op["t"]);
            match op["op"].as_str().unwrap() {
                "quota" => {
                    let q = &op["quota"];
                    let quota = Quota {
                        primary_pct: q["primary_pct"].as_f64(),
                        secondary_pct: q["secondary_pct"].as_f64(),
                        primary_reset_at: q["primary_reset_at"].as_f64(),
                        secondary_reset_at: q["secondary_reset_at"].as_f64(),
                    };
                    d.note_quota(Provider::Codex, &quota, t);
                }
                "sent" => d.note_sent(Provider::Codex, f(&op["weighted"]), f(&op["started"]), t),
                _ => {
                    d.inflight.insert(Provider::Codex, f(&op["value"]));
                }
            }
            let got = donor_view(&cfg, &d, t, 20000.0);
            r.check(&format!("{name} step {i}"), same(want, &got), || {
                diff(want, &got, "").unwrap_or_default()
            });
        }
    }
    r.finish("estimate");
}

#[test]
fn bench_matches_server_py() {
    let mut r = Report::default();
    for case in load("bench") {
        let name = case["name"].as_str().unwrap();
        let p = provider(&case["provider"]);
        let shares = BTreeMap::from([(
            p,
            BTreeMap::from([(Window::FiveHour, 20.0), (Window::Week, 50.0)]),
        )]);
        let mut d = Donor::new("a", "a", "sha", 0.0, shares);
        if !case["week"].is_null() {
            d.windows.insert(
                p,
                BTreeMap::from([(Window::Week, window_state(&case["week"]))]),
            );
        }
        let strikes = case["strikes"].as_u64().unwrap() as u32;
        if strikes > 0 {
            d.limit_strikes.insert(p, strikes);
        }
        for (i, call) in case["calls"].as_array().unwrap().iter().enumerate() {
            let m = meta(&call["meta"]);
            let until = relay::bench(&mut d, p, &m, 1_800_000_000.0);
            // Number parsing: Python's float() takes "1_0"; the port refuses underscores, so
            // such a retry-after counts as junk and the backoff decides instead.
            let underscore = m.get("retry-after").is_some_and(|v| v.contains('_'));
            let ok_until = underscore || same(&call["until"], &json!(until));
            let got_strikes = d.limit_strikes.get(&p).copied().unwrap_or(0);
            r.check(
                &format!("{name} call {i}"),
                ok_until && call["strikes"] == json!(got_strikes),
                || {
                    format!(
                        "want until {} strikes {}, got {until} {got_strikes}",
                        call["until"], call["strikes"]
                    )
                },
            );
        }
    }
    r.finish("bench");
}

#[test]
fn donor_fault_matches_server_py() {
    let mut r = Report::default();
    for case in load("donor_fault") {
        let status = case["status"].as_u64().unwrap() as u16;
        let got = json!(donor_fault(status, &meta(&case["meta"])).map(|f| f.as_str()));
        r.check(
            &format!("{status} {}", case["meta"]),
            got == case["fault"],
            || format!("want {}, got {got}", case["fault"]),
        );
    }
    r.finish("donor_fault");
}

#[test]
fn quota_parsing_matches_server_py() {
    let mut r = Report::default();
    for case in load("quota") {
        let name = case["name"].as_str().unwrap();
        let got = quota_from_meta(provider(&case["provider"]), &meta(&case["meta"]));
        let got = serde_json::to_value(got).unwrap();
        // Number parsing: underscores and non-finite values are junk to the port. "strict" is
        // server.py's answer with those values replaced by junk; it is recorded only where it
        // differs from the plain answer.
        let want = case.get("strict").unwrap_or(&case["quota"]);
        r.check(name, same(want, &got), || format!("want {want}, got {got}"));
    }
    r.finish("quota");
}

#[test]
fn parse_owner_matches_server_py() {
    let mut r = Report::default();
    for case in load("parse_owner") {
        let raw = case["raw"].as_str().unwrap();
        let name = if raw.contains("NaN") {
            "owner_nan".to_string()
        } else if raw.contains("1e400") {
            "owner_1e400".to_string()
        } else {
            format!("owner {}", &raw[..raw.len().min(60)])
        };
        let got = json!(parse_owner(raw).map(|o| o.to_json()));
        let ok = same(&case["owner"], &got) || (known(&name) && got.is_null());
        r.check(&name, ok, || format!("want {}, got {got}", case["owner"]));
    }
    r.finish("parse_owner");
}

#[test]
fn session_keys_match_server_py() {
    let mut r = Report::default();
    for case in load("session") {
        let name = case["name"].as_str().unwrap();
        let p = provider(&case["provider"]);
        let headers: Vec<(String, String)> = case["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        let body = object(&case["body"]);
        let (raw, sub) = session_ids(p, &headers, body.as_ref());
        let key = session_key("csm_a", p, &headers, body.as_ref());
        let got = json!({"raw": raw, "sub": sub, "key": key});
        let want = json!({"raw": case["raw"], "sub": case["sub"], "key": case["key"]});
        r.check(name, got == want, || {
            diff(&want, &got, "").unwrap_or_default()
        });
    }
    r.finish("session");
}

#[test]
fn prefix_sizes_match_server_py() {
    let mut r = Report::default();
    for case in load("prefix") {
        let name = case["name"].as_str().unwrap();
        let body = object(&case["body"]);
        let sizes: Vec<f64> = prefix_chain(provider(&case["provider"]), body.as_ref())
            .into_iter()
            .map(|(_, s)| s)
            .collect();
        // server.py raises TypeError for an `input` or `messages` that is a number or true;
        // the port treats it as no messages. Either way nothing is cached for it.
        let ok = case.get("crash").is_some() || same(&case["sizes"], &json!(sizes));
        r.check(name, ok, || {
            format!("want {}, got {sizes:?}", case["sizes"])
        });
    }
    r.finish("prefix");
}

#[test]
fn parse_budget_matches_server_py() {
    let mut r = Report::default();
    for case in load("parse_budget") {
        let raw = (!case["raw"].is_null()).then_some(&case["raw"]);
        // server.py's defaults; the gateway's own defaults are higher now.
        let v1 = Budget {
            hour: 5_000_000,
            day: 10_000_000,
            parallel: 30,
        };
        let got = json!(parse_budget(raw, v1));
        r.check(&case["raw"].to_string(), got == case["budget"], || {
            format!("want {}, got {got}", case["budget"])
        });
    }
    r.finish("parse_budget");
}

#[test]
fn usage_scanner_matches_server_py() {
    let mut r = Report::default();
    for case in load("scanner") {
        let name = case["name"].as_str().unwrap();
        let mut scanner = UsageScanner::new(provider(&case["provider"]));
        for chunk in case["chunks_b64"].as_array().unwrap() {
            scanner.feed(&b64(chunk));
        }
        let got = json!(scanner.tokens());
        // A usage count of `true` is 1 to Python too (bool is an int); the port writes 1.
        let want = match case.get("tokens") {
            Some(Value::Array(ts)) => Value::Array(
                ts.iter()
                    .map(|t| {
                        if let Value::Bool(b) = t {
                            json!(u8::from(*b))
                        } else {
                            t.clone()
                        }
                    })
                    .collect(),
            ),
            _ => Value::Null,
        };
        r.check(name, got == want, || format!("want {want}, got {got}"));
    }
    r.finish("scanner");
}

#[test]
fn every_known_difference_is_still_recorded() {
    // A KNOWN entry whose case disappeared from the golden files would be dead weight.
    let names: Vec<String> = load("canonical_body")
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    for (name, _) in KNOWN {
        if name.starts_with("owner_") {
            continue;
        }
        assert!(
            names.iter().any(|n| n == name),
            "{name} is in KNOWN but not recorded"
        );
    }
}
