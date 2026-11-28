//! A dev-only stand-in for the gateway behind the dashboard.
//!
//! Serves `gateway/web` at the gateway's routes and fakes the dashboard API of docs/API.md
//! (snapshot with its `v2` block, event stream, invites, limits, pause and resume, removal,
//! login) with a small simulation that sends believable request phases every few seconds.
//!
//!     cargo run -p relay-tests --bin ui-fixture                  # http://127.0.0.1:8765, token relay-dev
//!     cargo run -p relay-tests --bin ui-fixture -- --empty       # first run: nobody yet
//!     cargo run -p relay-tests --bin ui-fixture -- --donors 2 --max-donors 3 --consumers 3
//!     cargo run -p relay-tests --bin ui-fixture -- --quiet       # no simulated traffic
//!     cargo run -p relay-tests --bin ui-fixture -- --no-auth     # skip the admin cookie check
//!
//! Other flags: `--port`, `--host`, `--token`, `--every <seconds>`, `--seed <n>`. Test
//! tooling only, not part of the gateway.

use rand::rngs::StdRng;
use rand::{Rng as _, SeedableRng as _};
use relay_tests::http::{serve, Request, Responder};
use relay_tests::{now, root};
use serde_json::{json, Value};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CSP: &str = "default-src 'self'; script-src 'self'; \
    style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
    font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; \
    connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
const DONOR_NAMES: [&str; 4] = [
    "Studio MacBook",
    "Render box",
    "Mini at home",
    "Spare ThinkPad",
];
const CONSUMER_NAMES: [&str; 4] = ["Desk PC", "Office iMac", "Travel Air", "Build server"];
const PEOPLE: [&str; 4] = ["Ana", "Ben", "Chen", "Dana"];
const AGENTS: [(&str, &str); 2] = [("claude", "Claude Code"), ("codex", "Codex")];

fn model_of(provider: &str) -> &'static str {
    if provider == "codex" {
        "gpt-6.1-sol"
    } else {
        "claude-opus-5-5"
    }
}

struct Args {
    port: u16,
    host: String,
    token: String,
    empty: bool,
    quiet: bool,
    auth: bool,
    donors: usize,
    consumers: usize,
    max_donors: usize,
    every: f64,
    seed: Option<u64>,
}

fn args() -> Args {
    let all: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| all.iter().any(|a| a == name);
    let value = |name: &str| {
        all.iter()
            .position(|a| a == name)
            .and_then(|i| all.get(i + 1))
            .cloned()
    };
    let num = |name: &str, default: f64| {
        value(name).map_or(default, |v| {
            v.parse().unwrap_or_else(|_| {
                eprintln!("{name} takes a number");
                std::process::exit(2)
            })
        })
    };
    if flag("--help") || flag("-h") {
        println!("ui-fixture [--port 8765] [--host 127.0.0.1] [--token relay-dev] [--empty] [--quiet] [--no-auth]");
        println!(
            "           [--donors 1] [--consumers 2] [--max-donors 1] [--every 4.0] [--seed N]"
        );
        std::process::exit(0);
    }
    Args {
        port: num("--port", 8765.0) as u16,
        host: value("--host").unwrap_or_else(|| "127.0.0.1".into()),
        token: value("--token").unwrap_or_else(|| "relay-dev".into()),
        empty: flag("--empty"),
        quiet: flag("--quiet"),
        auth: !flag("--no-auth"),
        donors: num("--donors", 1.0) as usize,
        consumers: num("--consumers", 2.0) as usize,
        max_donors: num("--max-donors", 1.0) as usize,
        every: num("--every", 4.0),
        seed: value("--seed").and_then(|s| s.parse().ok()),
    }
}

/// One simulated request: its event so far, and the phases still to apply.
struct Planned {
    ev: Value,
    phases: Vec<(&'static str, f64, Value)>,
    dispatched: bool,
}

struct Sim {
    rng: StdRng,
    gateway: Value,
    donors: Vec<Value>,
    consumers: Vec<Value>,
    sessions: Vec<Value>,
    recent: Vec<Value>,
    totals: Value,
    fb: Vec<i64>,
    v2: Value,
    last_state: f64,
    state_pending: bool,
}

struct Fixture {
    sim: Mutex<Sim>,
    clients: Mutex<Vec<Sender<Vec<u8>>>>,
    token: String,
    cookie: String,
    auth: bool,
    every: f64,
}

impl Sim {
    fn id(&mut self, prefix: &str) -> String {
        let n: u32 = self.rng.gen_range(0..0x100_0000);
        format!("{prefix}{n:06x}")
    }

    fn new_donor(&mut self, name: &str, shares: &Value) -> Value {
        let mut providers = serde_json::Map::new();
        for (p, share) in shares.as_object().into_iter().flatten() {
            let label = AGENTS.iter().find(|(k, _)| k == p).map_or("", |(_, v)| *v);
            let donation = |w: &str| {
                let cap = share[w].as_f64().unwrap();
                json!({"share": cap.min(70.0), "admin_share": cap, "owner_share": null,
                       "donated": 0.0, "base": null})
            };
            providers.insert(
                p.clone(),
                json!({"name": label, "state": "ok", "used_tokens": 0, "quota": null,
                       "donation": {"5h": donation("5h"), "week": donation("week")}}),
            );
        }
        let logins: Vec<&String> = providers.keys().collect();
        let id = format!("dnr_{}", &self.id("")[..6]);
        json!({"id": id, "name": name, "state": "ready", "used_tokens": 0, "providers": providers,
               "logins": logins, "last_seen": now(), "active_jobs": 0, "slots": 2, "queued": 0,
               "requests": 0, "token_sha": format!("v2:app_{}", &self.id("")[..6])})
    }

    fn new_consumer(&mut self, name: &str, budget: Option<Value>) -> Value {
        let id = self.id("csm_");
        json!({"id": id, "name": name, "created_at": now() as i64, "last_seen": null,
               "requests": 0, "device": null,
               "budget": budget.unwrap_or(json!({"hour": 5_000_000, "day": 10_000_000, "parallel": 30})),
               "used": {"hour": 0, "day": 0}, "active": 0, "flags": [], "flag_count": 0,
               "recent_flags": 0, "budget_reached": null, "last_ip": null})
    }

    /// The app device behind a donor or a consumer, as the People view shows it.
    fn device(
        &mut self,
        name: &str,
        person: &str,
        donor: Option<&str>,
        consumer: Option<&str>,
    ) -> Value {
        let id = self.id("app_");
        let mut roles = Vec::new();
        if donor.is_some() {
            roles.push("shares");
        }
        if consumer.is_some() {
            roles.push("uses");
        }
        let t = now();
        json!({"id": id, "name": name, "person": person, "roles": roles, "consumer_id": consumer,
               "donor_id": donor, "created_at": (t - 86400.0) as i64, "last_seen": t as i64,
               "version": "2.0.0", "os": "linux", "online": true, "renew_failed": []})
    }

    fn share_left(d: &Value, p: &str) -> f64 {
        let Some(a) = d["providers"].get(p) else {
            return 0.0;
        };
        a["donation"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, w)| w["share"].as_f64().unwrap_or(0.0) - w["donated"].as_f64().unwrap_or(0.0))
            .fold(f64::INFINITY, f64::min)
    }

    /// Overall donor state from its agents, as the gateway's.
    fn settle(d: &mut Value) {
        if d["state"] == "paused" || d["state"] == "offline" {
            return;
        }
        let all_out = d["providers"]
            .as_object()
            .is_some_and(|p| p.values().all(|a| a["state"] != "ok"));
        d["state"] = json!(if all_out {
            "exhausted"
        } else if d["active_jobs"].as_i64().unwrap_or(0) > 0 {
            "busy"
        } else {
            "ready"
        });
    }

    fn new(args: &Args) -> Sim {
        let t = now();
        let mut sim = Sim {
            rng: args
                .seed
                .map_or_else(StdRng::from_entropy, StdRng::seed_from_u64),
            gateway: json!({"name": "Agent Relay", "started_at": (t - 3.0 * 3600.0 - 640.0) as i64,
                            "max_donors": args.max_donors, "public_url": "https://relay.example",
                            "providers": {"codex": "Codex", "claude": "Claude Code"},
                            "policy": {"max_effort": "high", "max_output_tokens": 64000, "models": {},
                                       "cache_weight": 0.1, "cache_seconds": 300},
                            "queued": 0}),
            donors: Vec::new(),
            consumers: Vec::new(),
            sessions: Vec::new(),
            recent: Vec::new(),
            totals: json!({"requests": 0, "failed": 0, "input_tokens": 0, "cached_tokens": 0,
                           "output_tokens": 0, "first_byte_ms_p50": null}),
            fb: Vec::new(),
            v2: json!({"devices": [], "invites": [], "invite_history": [], "min_version": null,
                       "usage": {}, "models": {"codex": [], "claude": []}, "release": null,
                       "logs": [], "errors": false}),
            last_state: 0.0,
            state_pending: false,
        };
        if args.empty {
            return sim;
        }
        let mut devices = Vec::new();
        for i in 0..args.donors {
            let (h, w) = [(20, 10), (40, 20), (10, 5)][i % 3];
            let name = DONOR_NAMES.get(i).map_or_else(
                || format!("Lab PC {:02}", i - DONOR_NAMES.len() + 1),
                |n| s(n),
            );
            let both = i < DONOR_NAMES.len() || i % 4 != 0;
            let mut shares = json!({"codex": {"5h": h, "week": w}});
            if both {
                shares["claude"] = json!({"5h": h, "week": w});
            }
            let d = sim.new_donor(&name, &shares);
            let person = PEOPLE[i % PEOPLE.len()];
            devices.push(sim.device(&name, person, d["id"].as_str(), None));
            sim.donors.push(d);
        }
        // The first device also shares a second Codex login (a colleague's, signed in on the
        // same computer); its default Codex login has used its share.
        if let (Some(base), Some(dev)) = (sim.donors.first().cloned(), devices.first_mut()) {
            let base_id = base["id"].as_str().unwrap_or_default().to_string();
            let mut extra = sim.new_donor(
                base["name"].as_str().unwrap_or_default(),
                &json!({"codex": {"5h": 30, "week": 20}}),
            );
            extra["id"] = json!(format!("{base_id}~codex~{}", sim.id("")));
            extra["account_of"] = json!(base_id);
            dev["accounts"] = json!([
                {"donor_id": base_id, "provider": "codex", "folder": ".codex", "email": "owner@example.com", "renew_failed": false},
                {"donor_id": base_id, "provider": "claude", "folder": ".claude", "email": "owner@example.com", "renew_failed": false},
                {"donor_id": extra["id"], "provider": "codex", "folder": ".codex-colleague", "email": "colleague@example.com", "renew_failed": false}]);
            sim.donors[0]["providers"]["codex"]["state"] = json!("exhausted");
            sim.donors.push(extra);
        }
        // With a large pool, a few donors are in the states an operator has to notice.
        for (i, state) in [
            (7, "offline"),
            (11, "paused"),
            (17, "login_rejected"),
            (23, "offline"),
        ] {
            if let Some(d) = sim.donors.get_mut(i) {
                d["state"] = json!(state);
            }
        }
        for i in 0..args.consumers {
            let name = CONSUMER_NAMES.get(i).map_or_else(
                || format!("Workstation {:02}", i - CONSUMER_NAMES.len() + 1),
                |n| s(n),
            );
            let mut c = sim.new_consumer(&name, None);
            let created = (t - 86400.0) as i64 + i as i64 * 3600;
            c["created_at"] = json!(created);
            let person = PEOPLE[(i + 1) % PEOPLE.len()];
            let dev = sim.device(&name, person, None, c["id"].as_str());
            c["device"] = json!({"id": dev["id"], "bound_at": created + 120,
                                 "ip": format!("203.0.113.{}", 10 + i), "app": true});
            c["token_sha"] = json!(format!("v2:{}", dev["id"].as_str().unwrap_or("")));
            devices.push(dev);
            sim.consumers.push(c);
        }
        sim.v2["devices"] = json!(devices);
        sim.seed_history();
        if let Some(c) = sim.consumers.get_mut(1) {
            // One consumer tried things a modified client would.
            c["flags"] = json!([
                {"at": t - 340.0, "kind": "refused_model",
                 "detail": "Codex through Agent Relay can only use OpenAI models", "n": 2},
                {"at": t - 1900.0, "kind": "refused_field", "detail": "mcp_servers", "n": 1},
                {"at": t - 3.0 * 86400.0, "kind": "new_network", "detail": "", "n": 1}]);
            c["flag_count"] = json!(4);
            c["recent_flags"] = json!(3);
        }
        if let Some(c) = sim.consumers.get_mut(2) {
            // And one used up its daily budget.
            c["flags"] = json!([{"at": t - 120.0, "kind": "budget_day", "detail": "", "n": 4}]);
            c["flag_count"] = json!(4);
            c["budget_reached"] = json!("day");
        }
        sim
    }

    /// A short believable past, made the way live traffic is.
    fn seed_history(&mut self) {
        if self.donors.is_empty() || self.consumers.is_empty() {
            return;
        }
        let mut t = now() - 900.0;
        for _ in 0..14 {
            let Some(mut req) = self.plan_request(t) else {
                break;
            };
            for (phase, at, data) in std::mem::take(&mut req.phases) {
                self.apply(&mut req, phase, data, at);
            }
            t += self.rng.gen_range(25.0..70.0);
        }
    }

    fn snapshot(&self) -> Value {
        json!({"gateway": self.gateway, "donors": self.donors, "consumers": self.consumers,
               "sessions": self.sessions.iter().take(200).collect::<Vec<_>>(),
               "recent": self.recent.iter().take(30).collect::<Vec<_>>(),
               "totals": self.totals, "v2": self.v2})
    }

    /// The donor for a request, and its route.
    fn pick_donor(&self, session: Option<&Value>, p: &str) -> Option<(usize, &'static str)> {
        let live: Vec<usize> = (0..self.donors.len())
            .filter(|i| {
                let d = &self.donors[*i];
                (d["state"] == "ready" || d["state"] == "busy") && Self::share_left(d, p) > 0.0
            })
            .collect();
        let left = |i: &usize| Self::share_left(&self.donors[*i], p);
        if let Some(session) = session {
            if let Some(i) = live
                .iter()
                .find(|i| self.donors[**i]["id"] == session["donor_id"])
            {
                return Some((*i, "pinned"));
            }
            return live
                .iter()
                .max_by(|a, b| left(a).total_cmp(&left(b)))
                .map(|i| (*i, "switched"));
        }
        live.iter()
            .min_by_key(|i| self.donors[**i]["active_jobs"].as_i64().unwrap_or(0))
            .map(|i| (*i, "new"))
    }

    fn plan_request(&mut self, t0: f64) -> Option<Planned> {
        if self.consumers.is_empty() {
            return None;
        }
        let consumer = self.consumers[self.rng.gen_range(0..self.consumers.len())].clone();
        let mut offered: Vec<String> = self
            .donors
            .iter()
            .flat_map(|d| {
                d["providers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k.clone())
            })
            .collect();
        offered.sort();
        offered.dedup();
        if offered.is_empty() {
            offered.push("codex".into());
        }
        let provider = offered[self.rng.gen_range(0..offered.len())].clone();
        let mine: Vec<Value> = self
            .sessions
            .iter()
            .filter(|s| s["consumer_id"] == consumer["id"] && s["provider"] == provider.as_str())
            .take(2)
            .cloned()
            .collect();
        let session = if !mine.is_empty() && self.rng.gen_bool(0.82) {
            Some(mine[self.rng.gen_range(0..mine.len())].clone())
        } else {
            None
        };
        let picked = self.pick_donor(session.as_ref(), &provider);
        let key = session.as_ref().map_or_else(
            || format!("{:08x}", self.rng.gen::<u32>()),
            |s| s["key"].as_str().unwrap_or("").to_string(),
        );
        let turns = session
            .as_ref()
            .map_or(0, |s| s["turns"].as_i64().unwrap_or(0));
        let fresh: i64 = self.rng.gen_range(500..=2600);
        let input = 7200 + turns.min(14) * 1300 + fresh;
        let route = picked.map(|p| p.1);
        let cached = if matches!(route, Some("new" | "switched") | None) {
            0
        } else {
            (input - fresh - self.rng.gen_range(0..=400)).max(0)
        };
        let output: i64 = self.rng.gen_range(140..=1400);
        let ev = json!({"id": self.id("req_"), "consumer_id": consumer["id"], "provider": provider,
                        "donor_id": null, "session": key, "route": null, "model": model_of(&provider),
                        "input_tokens": null, "cached_tokens": null, "output_tokens": null,
                        "first_byte_ms": null, "ms": null, "status": null, "reason": null});
        let mut phases = vec![("received", t0, json!({}))];
        let Some((donor, route)) = picked else {
            phases.push((
                "failed",
                t0 + 0.05,
                json!({"status": 429, "reason": "No donor capacity", "ms": 50}),
            ));
            return Some(Planned {
                ev,
                phases,
                dispatched: false,
            });
        };
        let mut t = t0 + self.rng.gen_range(0.01..0.05);
        phases.push((
            "routed",
            t,
            json!({"donor_id": self.donors[donor]["id"], "route": route}),
        ));
        t += self.rng.gen_range(0.15..0.6);
        phases.push(("dispatched", t, json!({})));
        let ms = |t: f64| ((t - t0) * 1000.0) as i64;
        if self.rng.gen_bool(0.05) {
            let (status, reason) = if self.rng.gen_bool(0.5) {
                (502, "Donor unreachable")
            } else {
                (429, "Provider rate limit")
            };
            t += self.rng.gen_range(0.4..1.2);
            phases.push((
                "failed",
                t,
                json!({"status": status, "reason": reason, "ms": ms(t)}),
            ));
            return Some(Planned {
                ev,
                phases,
                dispatched: false,
            });
        }
        t += self.rng.gen_range(0.55..1.3);
        phases.push(("streaming", t, json!({"first_byte_ms": ms(t)})));
        if self.rng.gen_bool(0.04) {
            // The person interrupted the agent mid-answer.
            t += self.rng.gen_range(0.5..2.0);
            phases.push((
                "cancelled",
                t,
                json!({"status": 200, "reason": "Cancelled by the client", "ended": "client",
                       "ms": ms(t)}),
            ));
            return Some(Planned {
                ev,
                phases,
                dispatched: false,
            });
        }
        t += self.rng.gen_range(1.6..4.8) * (0.6 + output as f64 / 1400.0);
        phases.push((
            "done",
            t,
            json!({"input_tokens": input, "cached_tokens": cached, "output_tokens": output,
                   "status": 200, "ms": ms(t)}),
        ));
        Some(Planned {
            ev,
            phases,
            dispatched: false,
        })
    }

    /// Applies one phase; returns the event as sent.
    fn apply(&mut self, req: &mut Planned, phase: &str, data: Value, at: f64) -> Value {
        if let (Value::Object(ev), Value::Object(data)) = (&mut req.ev, data) {
            ev.extend(data);
        }
        req.ev["phase"] = json!(phase);
        req.ev["at"] = json!((at * 1000.0).round() / 1000.0);
        let ev = req.ev.clone();
        let donor = self.donors.iter().position(|d| d["id"] == ev["donor_id"]);
        let consumer = self
            .consumers
            .iter()
            .position(|c| c["id"] == ev["consumer_id"]);
        let int = |v: &Value| v.as_i64().unwrap_or(0);
        if phase == "received" {
            if let Some(c) = consumer {
                let c = &mut self.consumers[c];
                c["active"] = json!(int(&c["active"]) + 1);
            }
        }
        if phase == "dispatched" {
            req.dispatched = true;
            if let Some(d) = donor {
                let d = &mut self.donors[d];
                d["active_jobs"] = json!(int(&d["active_jobs"]) + 1);
                d["state"] = json!("busy");
                d["last_seen"] = json!(at);
            }
        }
        if phase != "done" && phase != "failed" && phase != "cancelled" {
            return ev;
        }
        if phase != "cancelled" {
            self.totals["requests"] = json!(int(&self.totals["requests"]) + 1);
        }
        if let Some(c) = consumer {
            let c = &mut self.consumers[c];
            c["requests"] = json!(int(&c["requests"]) + 1);
            c["last_seen"] = json!(at as i64);
            c["active"] = json!((int(&c["active"]) - 1).max(0));
            if phase == "done" {
                let weighted = int(&ev["input_tokens"]) as f64
                    - int(&ev["cached_tokens"]) as f64 * 0.9
                    + int(&ev["output_tokens"]) as f64;
                for w in ["hour", "day"] {
                    c["used"][w] = json!(int(&c["used"][w]) + weighted as i64);
                }
            }
        }
        if let (Some(d), true) = (donor, req.dispatched) {
            let d = &mut self.donors[d];
            let jobs = (int(&d["active_jobs"]) - 1).max(0);
            d["active_jobs"] = json!(jobs);
            if jobs > 0 {
                d["state"] = json!("busy");
            } else if d["state"] == "busy" {
                d["state"] = json!("ready");
            }
            d["requests"] = json!(int(&d["requests"]) + 1);
            d["last_seen"] = json!(at);
        }
        if phase == "failed" {
            self.totals["failed"] = json!(int(&self.totals["failed"]) + 1);
        } else if phase == "done" {
            for k in ["input_tokens", "cached_tokens", "output_tokens"] {
                self.totals[k] = json!(int(&self.totals[k]) + int(&ev[k]));
            }
            self.fb.push(int(&ev["first_byte_ms"]));
            let keep = self.fb.len().saturating_sub(200);
            self.fb.drain(..keep);
            let mut sorted = self.fb.clone();
            sorted.sort_unstable();
            let mid = sorted.len() / 2;
            let median = if sorted.len() % 2 == 1 {
                sorted[mid]
            } else {
                (sorted[mid - 1] + sorted[mid]) / 2
            };
            self.totals["first_byte_ms_p50"] = json!(median);
            let provider = ev["provider"].as_str().unwrap_or("codex").to_string();
            if let Some(di) = donor {
                self.note_quota(di, &provider, &ev, at);
            }
            self.note_session(&ev, at);
            self.note_usage(&ev, at);
        }
        self.recent.insert(0, ev.clone());
        self.recent.truncate(30);
        ev
    }

    fn note_quota(&mut self, di: usize, provider: &str, ev: &Value, at: f64) {
        let tok =
            ev["input_tokens"].as_i64().unwrap_or(0) + ev["output_tokens"].as_i64().unwrap_or(0);
        let (up5, upw) = (
            self.rng.gen_range(0.04..0.12),
            self.rng.gen_range(0.005..0.02),
        );
        let d = &mut self.donors[di];
        if d["providers"].get(provider).is_none() {
            return;
        }
        d["used_tokens"] = json!(d["used_tokens"].as_i64().unwrap_or(0) + tok);
        let a = &mut d["providers"][provider];
        a["used_tokens"] = json!(a["used_tokens"].as_i64().unwrap_or(0) + tok);
        let start = if provider == "codex" {
            (3.0, 11.0)
        } else {
            (6.0, 18.0)
        };
        if a["quota"].is_null() {
            a["quota"] = json!({"primary_pct": start.0, "secondary_pct": start.1,
                                "primary_reset_at": (at + 4.0 * 3600.0) as i64,
                                "secondary_reset_at": (at + 5.0 * 86400.0) as i64});
        }
        let round2 = |x: f64| (x * 100.0).round() / 100.0;
        let q = &mut a["quota"];
        q["primary_pct"] = json!(round2(
            (q["primary_pct"].as_f64().unwrap_or(0.0) + up5).min(100.0)
        ));
        q["secondary_pct"] = json!(round2(
            (q["secondary_pct"].as_f64().unwrap_or(0.0) + upw).min(100.0)
        ));
        let q = q.clone();
        for (w, key) in [("5h", "primary_pct"), ("week", "secondary_pct")] {
            let don = &mut a["donation"][w];
            if don["base"].is_null() {
                don["base"] = q[key].clone();
            }
            don["donated"] = json!(round2(
                q[key].as_f64().unwrap_or(0.0) - don["base"].as_f64().unwrap_or(0.0)
            ));
        }
        if Self::share_left(d, provider) <= 0.0 {
            d["providers"][provider]["state"] = json!("exhausted");
            Self::settle(d);
        }
    }

    fn note_session(&mut self, ev: &Value, at: f64) {
        let found = self.sessions.iter().position(|s| s["key"] == ev["session"]);
        let mut s = match found {
            Some(i) => self.sessions.remove(i),
            None => json!({"key": ev["session"], "consumer_id": ev["consumer_id"],
                           "donor_id": ev["donor_id"], "provider": ev["provider"], "turns": 0,
                           "input_tokens": 0, "cached_tokens": 0, "output_tokens": 0,
                           "last_at": at as i64}),
        };
        s["donor_id"] = ev["donor_id"].clone();
        s["turns"] = json!(s["turns"].as_i64().unwrap_or(0) + 1);
        for k in ["input_tokens", "cached_tokens", "output_tokens"] {
            s[k] = json!(s[k].as_i64().unwrap_or(0) + ev[k].as_i64().unwrap_or(0));
        }
        s["last_at"] = json!(at as i64);
        self.sessions.insert(0, s);
        self.sessions.truncate(20);
    }

    /// The People view's usage and the models seen.
    fn note_usage(&mut self, ev: &Value, at: f64) {
        for id in [&ev["consumer_id"], &ev["donor_id"]] {
            let Some(id) = id.as_str() else { continue };
            let usage = &mut self.v2["usage"][id];
            for w in ["hour", "day", "week", "month"] {
                let u = &mut usage[w];
                u["requests"] = json!(u["requests"].as_i64().unwrap_or(0) + 1);
                for k in ["input_tokens", "cached_tokens", "output_tokens"] {
                    u[k] = json!(u[k].as_i64().unwrap_or(0) + ev[k].as_i64().unwrap_or(0));
                }
                for k in ["failed", "refused"] {
                    if u[k].is_null() {
                        u[k] = json!(0);
                    }
                }
            }
        }
        let provider = ev["provider"].as_str().unwrap_or("codex");
        let list = &mut self.v2["models"][provider];
        if !list.is_array() {
            *list = json!([]);
        }
        let list = list.as_array_mut().expect("an array");
        match list.iter_mut().find(|m| m["model"] == ev["model"]) {
            Some(m) => {
                m["requests"] = json!(m["requests"].as_i64().unwrap_or(0) + 1);
                m["last_at"] = json!(at as i64);
            }
            None => list.push(json!({"model": ev["model"], "requests": 1, "last_at": at as i64})),
        }
    }
}

fn s(v: &str) -> String {
    v.to_string()
}

impl Fixture {
    fn broadcast(&self, event: &str, data: &Value) {
        let msg = format!("event: {event}\ndata: {data}\n\n").into_bytes();
        self.clients
            .lock()
            .unwrap()
            .retain(|c| c.send(msg.clone()).is_ok());
    }

    /// A state event at most every 500 ms.
    fn state_changed(self: &Arc<Self>) {
        let wait = {
            let mut sim = self.sim.lock().unwrap();
            if sim.state_pending {
                return;
            }
            sim.state_pending = true;
            (0.5 - (now() - sim.last_state)).max(0.0)
        };
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(wait));
            let snap = {
                let mut sim = me.sim.lock().unwrap();
                sim.state_pending = false;
                sim.last_state = now();
                sim.snapshot()
            };
            me.broadcast("state", &snap);
        });
    }

    fn run_request(self: &Arc<Self>, mut req: Planned) {
        for (phase, at, data) in std::mem::take(&mut req.phases) {
            let delay = at - now();
            if delay > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(delay));
            }
            let ev = self.sim.lock().unwrap().apply(&mut req, phase, data, at);
            self.broadcast("request", &ev);
            if matches!(phase, "done" | "failed" | "dispatched") {
                self.state_changed();
            }
        }
    }

    fn start(self: &Arc<Self>) {
        let me = self.clone();
        let spawn = |me: &Arc<Self>, req: Planned| {
            let me = me.clone();
            std::thread::spawn(move || me.run_request(req));
        };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            loop {
                let planned = me.sim.lock().unwrap().plan_request(now());
                if let Some(req) = planned {
                    spawn(&me, req);
                    let overlap = me.sim.lock().unwrap().rng.gen_bool(0.22);
                    if overlap {
                        // An overlapping second request.
                        let gap = me.sim.lock().unwrap().rng.gen_range(0.4..1.2);
                        std::thread::sleep(Duration::from_secs_f64(gap));
                        if let Some(second) = me.sim.lock().unwrap().plan_request(now()) {
                            spawn(&me, second);
                        }
                    }
                }
                let wait = me
                    .sim
                    .lock()
                    .unwrap()
                    .rng
                    .gen_range(me.every * 0.6..me.every * 1.4);
                std::thread::sleep(Duration::from_secs_f64(wait));
            }
        });
    }

    fn is_admin(&self, req: &Request) -> bool {
        !self.auth
            || req.header("cookie").is_some_and(|raw| {
                raw.replace(' ', "")
                    .split(';')
                    .any(|c| c == format!("relay_admin={}", self.cookie))
            })
    }

    fn handle(self: &Arc<Self>, req: Request, out: &mut Responder) {
        let path = req.path().to_string();
        match req.method.as_str() {
            "GET" => self.get(&req, &path, out),
            "POST" => self.post(&req, &path, out),
            "DELETE" => self.delete(&req, &path, out),
            _ => error(out, 405, "Method not allowed"),
        }
    }

    fn get(self: &Arc<Self>, req: &Request, path: &str, out: &mut Responder) {
        if path == "/health" {
            return send_json(out, 200, &json!({"ok": true}), &[]);
        }
        if path == "/login" {
            return file(out, "login.html");
        }
        if path == "/join" || path == "/get/app" {
            return file(out, "join.html");
        }
        if let Some(name) = path.strip_prefix("/assets/") {
            if !name.contains('/') && !name.starts_with('.') {
                return file(out, name);
            }
        }
        if !self.is_admin(req) {
            if path.starts_with("/api/") {
                return error(out, 401, "Login required");
            }
            return send(out, 302, b"", "text/plain", &[("Location", "/login")]);
        }
        match path {
            "/" => file(out, "index.html"),
            "/present" => file(out, "present.html"),
            "/api/state" => {
                let snap = self.sim.lock().unwrap().snapshot();
                send_json(out, 200, &snap, &[])
            }
            "/api/events" => self.events(out),
            _ => error(out, 404, "Not found"),
        }
    }

    fn events(&self, out: &mut Responder) {
        let (tx, rx) = channel();
        self.clients.lock().unwrap().push(tx);
        let head = [
            ("Content-Type", "text/event-stream"),
            ("Cache-Control", "no-store"),
            ("Content-Security-Policy", CSP),
        ];
        if out.head(200, &head).is_err() {
            return;
        }
        let hello = self.sim.lock().unwrap().snapshot();
        if out
            .write(format!("event: hello\ndata: {hello}\n\n").as_bytes())
            .is_err()
        {
            return;
        }
        loop {
            let msg = rx
                .recv_timeout(Duration::from_secs(15))
                .unwrap_or_else(|_| b": ping\n\n".to_vec());
            if out.write(&msg).is_err() {
                return;
            }
        }
    }

    fn post(self: &Arc<Self>, req: &Request, path: &str, out: &mut Responder) {
        if path == "/api/login" {
            let Some(data) = body(req, out) else { return };
            if data["token"].as_str().unwrap_or("") != self.token {
                std::thread::sleep(Duration::from_millis(600));
                return error(out, 401, "Wrong admin token");
            }
            let cookie = format!(
                "relay_admin={}; Path=/; HttpOnly; SameSite=Strict",
                self.cookie
            );
            return send(out, 204, b"", "", &[("Set-Cookie", &cookie)]);
        }
        if !self.is_admin(req) {
            return error(out, 401, "Login required");
        }
        let Some(data) = body(req, out) else { return };
        if path == "/api/logout" {
            return send(
                out,
                204,
                b"",
                "",
                &[("Set-Cookie", "relay_admin=; Path=/; Max-Age=0")],
            );
        }
        if path == "/api/invites" {
            return self.invite(&data, out);
        }
        let rest = |prefix: &str| path.strip_prefix(prefix).and_then(|r| r.split_once('/'));
        if let Some((cid, "flags/dismiss")) = rest("/api/consumers/") {
            let mut sim = self.sim.lock().unwrap();
            let Some(c) = sim.consumers.iter_mut().find(|c| c["id"] == cid) else {
                return error(out, 404, "Not found");
            };
            c["flags"] = json!([]);
            c["flag_count"] = json!(0);
            c["recent_flags"] = json!(0);
            let c = c.clone();
            drop(sim);
            self.state_changed();
            return send_json(out, 200, &json!({"consumer": c}), &[]);
        }
        if let Some((cid, "limits")) = rest("/api/consumers/") {
            let mut sim = self.sim.lock().unwrap();
            let Some(c) = sim.consumers.iter_mut().find(|c| c["id"] == cid) else {
                return error(out, 404, "Not found");
            };
            let Some(budget) = parse_budget(&data["budget"], &c["budget"]) else {
                return error(
                    out,
                    400,
                    "Limits must be positive, with the hourly limit no more than the daily one",
                );
            };
            c["budget"] = budget;
            if let Some(d) = data.get("donor_id") {
                c["donor_id"] = d.clone();
            }
            let c = c.clone();
            drop(sim);
            self.state_changed();
            return send_json(out, 200, &json!({"consumer": c}), &[]);
        }
        if let Some((donor_id, action @ ("pause" | "resume"))) = rest("/api/donors/") {
            let mut sim = self.sim.lock().unwrap();
            let Some(d) = sim.donors.iter_mut().find(|d| d["id"] == donor_id) else {
                return error(out, 404, "Not found");
            };
            if action == "pause" {
                d["state"] = json!("paused");
            } else {
                let providers: Vec<String> = d["providers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k.clone())
                    .collect();
                for p in providers {
                    let state = if Sim::share_left(d, &p) <= 0.0 {
                        "exhausted"
                    } else {
                        "ok"
                    };
                    d["providers"][&p]["state"] = json!(state);
                }
                d["state"] = json!("ready");
                Sim::settle(d);
            }
            let d = d.clone();
            drop(sim);
            self.state_changed();
            return send_json(out, 200, &json!({"donor": d}), &[]);
        }
        error(out, 404, "Not found")
    }

    /// `POST /api/invites`, checked as the gateway does; the invite waits in `v2.invites`.
    fn invite(self: &Arc<Self>, data: &Value, out: &mut Responder) {
        let text = |k: &str| {
            data[k]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(40)
                .collect::<String>()
        };
        let name = text("name");
        let person = Some(text("person"))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| name.clone());
        let uses = data["uses"] == true;
        let mut shares = serde_json::Map::new();
        if !data["shares"].is_null() {
            for (p, v) in data["shares"].as_object().into_iter().flatten() {
                if AGENTS.iter().any(|(k, _)| k == p) {
                    shares.insert(p.clone(), json!({"5h": v["5h"], "week": v["week"]}));
                }
            }
            let in_range = shares.values().all(|v| {
                ["5h", "week"]
                    .iter()
                    .all(|w| v[w].as_f64().is_some_and(|x| (1.0..=90.0).contains(&x)))
            });
            if shares.is_empty() || !in_range {
                return error(
                    out,
                    400,
                    "Shares must name an agent and be between 1 and 90 percent",
                );
            }
        }
        let default = json!({"hour": 20_000_000, "day": 100_000_000, "parallel": 50});
        let budget = if data["budget"].is_null() {
            Some(default.clone())
        } else {
            parse_budget(&data["budget"], &default)
        };
        let (false, Some(budget)) = (name.is_empty(), budget) else {
            return error(out, 400, "A name is required, and limits must be positive, with the hourly limit no more than the daily one");
        };
        if !uses && shares.is_empty() {
            return error(out, 400, "An invite needs a role: uses, shares, or both");
        }
        std::thread::sleep(Duration::from_millis(400));
        let t = now();
        let (invite, link) = {
            let mut sim = self.sim.lock().unwrap();
            let mut roles = Vec::new();
            if uses {
                roles.push("uses");
            }
            if !shares.is_empty() {
                roles.push("shares");
            }
            let invite = json!({"id": sim.id("inv_"), "name": name, "person": person, "roles": roles,
                                "shares": shares, "budget": budget, "created_at": t,
                                "expires_at": t + 7.0 * 86400.0, "used": false, "device_id": null,
                                "opened_at": null});
            let token = format!(
                "inv_{:016x}{:016x}",
                sim.rng.gen::<u64>(),
                sim.rng.gen::<u64>()
            );
            if let Some(list) = sim.v2["invites"].as_array_mut() {
                list.push(invite.clone());
            }
            let url = sim.gateway["public_url"].as_str().unwrap_or("").to_string();
            (invite, (format!("{url}/join#{token}"), token))
        };
        self.state_changed();
        let (link, token) = link;
        send_json(
            out,
            201,
            &json!({"invite": invite, "token": token, "link": link,
                    "commands": [format!("relay join '{link}'"), "relay share   # or: relay codex, relay claude"]}),
            &[],
        );
    }

    fn delete(self: &Arc<Self>, req: &Request, path: &str, out: &mut Responder) {
        if !self.is_admin(req) {
            return error(out, 401, "Login required");
        }
        if !req
            .header("content-type")
            .unwrap_or("")
            .starts_with("application/json")
        {
            return error(out, 415, "JSON required");
        }
        let (kind, item) = path
            .strip_prefix("/api/")
            .and_then(|r| r.split_once('/'))
            .unwrap_or(("", ""));
        let mut sim = self.sim.lock().unwrap();
        let found = match kind {
            "donors" | "consumers" => {
                let table = if kind == "donors" {
                    &mut sim.donors
                } else {
                    &mut sim.consumers
                };
                let before = table.len();
                table.retain(|x| x["id"] != item);
                let found = table.len() < before;
                if found {
                    sim.sessions
                        .retain(|s| s["donor_id"] != item && s["consumer_id"] != item);
                    // The device keeps its other role, or goes.
                    let role = if kind == "donors" {
                        "donor_id"
                    } else {
                        "consumer_id"
                    };
                    if let Some(devices) = sim.v2["devices"].as_array_mut() {
                        for d in devices.iter_mut().filter(|d| d[role] == item) {
                            d[role] = Value::Null;
                        }
                        devices.retain(|d| !d["donor_id"].is_null() || !d["consumer_id"].is_null());
                    }
                }
                found
            }
            "devices" | "invites" | "logs" => {
                let list = &mut sim.v2[kind];
                let before = list.as_array().map_or(0, Vec::len);
                if let Some(l) = list.as_array_mut() {
                    l.retain(|x| x["id"] != item);
                }
                list.as_array().map_or(0, Vec::len) < before
            }
            _ => false,
        };
        drop(sim);
        if !found {
            return error(out, 404, "Not found");
        }
        self.state_changed();
        send(out, 204, b"", "", &[]);
    }
}

/// `parse_budget`: positive whole numbers, the hourly no more than the daily, at most 1000
/// in parallel.
fn parse_budget(raw: &Value, base: &Value) -> Option<Value> {
    let mut budget = base.clone();
    for k in ["hour", "day", "parallel"] {
        if let Some(v) = raw.get(k) {
            let n = v.as_f64().filter(|n| *n >= 1.0 && !v.is_boolean())?;
            budget[k] = json!(n as i64);
        }
    }
    let n = |k: &str| budget[k].as_i64().unwrap_or(0);
    (n("hour") <= n("day") && n("parallel") <= 1000).then_some(budget)
}

fn send(out: &mut Responder, code: u16, body: &[u8], ctype: &str, extra: &[(&str, &str)]) {
    let mut head = vec![
        ("Content-Security-Policy", CSP),
        ("X-Content-Type-Options", "nosniff"),
        ("Cache-Control", "no-store"),
    ];
    if code != 204 && !ctype.is_empty() {
        head.push(("Content-Type", ctype));
    }
    head.extend_from_slice(extra);
    out.send(code, &head, body);
}

fn send_json(out: &mut Responder, code: u16, data: &Value, extra: &[(&str, &str)]) {
    send(
        out,
        code,
        data.to_string().as_bytes(),
        "application/json",
        extra,
    );
}

fn error(out: &mut Responder, code: u16, message: &str) {
    send_json(
        out,
        code,
        &json!({"error": {"message": message, "type": "relay_error"}}),
        &[],
    );
}

/// The JSON body, or an answer already sent.
fn body(req: &Request, out: &mut Responder) -> Option<Value> {
    if !req
        .header("content-type")
        .unwrap_or("")
        .starts_with("application/json")
    {
        error(out, 415, "JSON required");
        return None;
    }
    if req.body.is_empty() {
        return Some(json!({}));
    }
    match serde_json::from_slice(&req.body) {
        Ok(v) => Some(v),
        Err(_) => {
            error(out, 400, "Bad JSON");
            None
        }
    }
}

fn file(out: &mut Responder, name: &str) {
    let path = root().join("gateway/web").join(name);
    let Ok(bytes) = std::fs::read(&path) else {
        return error(out, 404, "Not found");
    };
    let ctype = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    send(out, 200, &bytes, ctype, &[]);
}

fn main() {
    let args = args();
    let cookie: [u8; 16] = rand::random();
    let fixture = Arc::new(Fixture {
        sim: Mutex::new(Sim::new(&args)),
        clients: Mutex::default(),
        token: args.token.clone(),
        cookie: cookie.iter().map(|b| format!("{b:02x}")).collect(),
        auth: args.auth,
        every: args.every.max(0.1),
    });
    if !args.quiet {
        fixture.start();
    }
    let me = fixture.clone();
    if let Err(e) = serve(
        &args.host,
        args.port,
        Arc::new(move |req, out: &mut Responder| me.handle(req, out)),
    ) {
        eprintln!(
            "ui-fixture: cannot listen on {}:{}: {e}",
            args.host, args.port
        );
        std::process::exit(1);
    }
    println!(
        "Agent Relay UI fixture on http://{}:{}  (admin token: {})",
        args.host, args.port, args.token
    );
    loop {
        std::thread::park();
    }
}
