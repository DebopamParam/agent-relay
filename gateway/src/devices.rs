//! App devices that hold an Ed25519 key, the one-time invites that enroll them
//! (`POST /v2/join`), the admin's minimum app version, and whether the apps show the pool.
//! Kept in `state.json` beside the donors and consumers, under the keys `devices`, `invites`,
//! `min_version`, `models` and `pool_view` (or the matching tables and `relay_meta` rows when
//! the state is in PostgreSQL, `crate::db`).
//!
//! A device with the `shares` role owns a pool `Donor`, and one with `uses` owns a pool
//! `Consumer`, so every member shares one pool and one routing policy. Their key digests are
//! `v2:<device id>`; there are no other keys.

use crate::http::{api_error, json_body, json_ok, py_str, send_json, Req};
use crate::relay::{new_id, Inner, Relay};
use axum::response::Response;
use base64::Engine as _;
use policy::access::{Invite, InviteCheck};
use policy::request::digest;
use policy::{AppLink, Budget, Donor};
use protocol::messages::{
    JoinRequest, JoinResponse, PoolAgent, PoolBudget, PoolDonor, PoolLimit, PoolView, PoolWindow,
    PoolWindows, Role,
};
use protocol::version::Enforce;
use protocol::{MinVersion, Version};
use provider::{Provider, Window};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Invites that are used or expired stay this long (for the dashboard), then go.
const INVITE_KEEP_SECONDS: f64 = 86400.0;

/// Account display details from the latest sharing status, kept in memory.
#[derive(Clone, PartialEq)]
pub struct SharedAccount {
    pub key: Option<String>,
    pub provider: Provider,
    pub folder: String,
    pub email: Option<String>,
    pub renew_failed: bool,
}

impl std::fmt::Debug for SharedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedAccount([redacted])")
    }
}

impl SharedAccount {
    pub fn donor_id(&self, base: &str) -> String {
        self.key.as_ref().map_or_else(
            || base.to_owned(),
            |key| format!("{base}~{}~{key}", self.provider.as_str()),
        )
    }
}

/// One app device.
#[derive(Clone, Debug, PartialEq)]
pub struct AppDevice {
    pub id: String,
    pub name: String,
    pub person: String,
    /// The Ed25519 public key, base64.
    pub public_key: String,
    pub consumer_id: Option<String>,
    pub donor_id: Option<String>,
    pub created_at: f64,
    pub last_seen: Option<f64>,
    pub version: Option<String>,
    pub os: Option<String>,
    /// Logins the app tried to renew and could not (the expiry did not move).
    pub renew_failed: Vec<Provider>,
    pub accounts: Vec<SharedAccount>,
}

impl AppDevice {
    pub fn roles(&self) -> Vec<Role> {
        let mut roles = Vec::new();
        if self.donor_id.is_some() {
            roles.push(Role::Shares);
        }
        if self.consumer_id.is_some() {
            roles.push(Role::Uses);
        }
        roles
    }

    /// The device in `/api/state`. Never the key.
    pub fn public(&self, online: bool) -> Value {
        let mut view = json!({
            "id": self.id, "name": self.name, "person": self.person, "roles": self.roles(),
            "consumer_id": self.consumer_id, "donor_id": self.donor_id,
            "created_at": self.created_at, "last_seen": self.last_seen,
            "version": self.version, "os": self.os, "online": online,
            "renew_failed": self.renew_failed,
        });
        if let Some(base) = &self.donor_id {
            view["accounts"] = json!(self
                .accounts
                .iter()
                .map(|a| json!({
                    "provider": a.provider, "donor_id": a.donor_id(base),
                    "folder": a.folder, "email": a.email, "renew_failed": a.renew_failed,
                }))
                .collect::<Vec<_>>());
        }
        view
    }
}

/// An unused (or recently used) invite.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInvite {
    pub id: String,
    pub invite: Invite,
    pub name: String,
    pub person: String,
    pub uses: bool,
    /// Empty: the device does not share.
    pub shares: BTreeMap<Provider, BTreeMap<Window, f64>>,
    pub budget: Budget,
    pub created_at: f64,
    /// The device it enrolled.
    pub device_id: Option<String>,
    /// When the invite page first showed it (`POST /v2/invite`).
    pub opened_at: Option<f64>,
}

impl PendingInvite {
    pub fn public(&self) -> Value {
        let mut roles = Vec::new();
        if !self.shares.is_empty() {
            roles.push("shares");
        }
        if self.uses {
            roles.push("uses");
        }
        json!({
            "id": self.id, "name": self.name, "person": self.person, "roles": roles,
            "shares": shares_json(&self.shares), "budget": self.budget,
            "created_at": self.created_at, "expires_at": self.invite.expires_at,
            "used": self.invite.used, "device_id": self.device_id, "opened_at": self.opened_at,
        })
    }
}

/// Everything v2 keeps in the state file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct V2 {
    pub hosted: BTreeMap<String, crate::hosted::Grant>,
    pub devices: Vec<AppDevice>,
    pub invites: Vec<PendingInvite>,
    pub min_version: Option<MinVersion>,
    /// Model allowlists the admin set in the dashboard, over `RELAY_*_MODELS`. An empty list
    /// allows the whole family.
    pub models: BTreeMap<Provider, Vec<String>>,
    /// Slack alerts: each person's Slack user, last ask and mute, and the last "login could
    /// not be renewed" per device and agent.
    pub slack: crate::slack::Book,
    /// "Show the pool in the apps": every app gets the read-only `pool` summary.
    pub pool_view: bool,
    /// Global maintenance pause: refuses all new consumer requests while keeping the dashboard up.
    pub paused: bool,
}

impl V2 {
    pub fn device(&self, id: &str) -> Option<&AppDevice> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub fn device_mut(&mut self, id: &str) -> Option<&mut AppDevice> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    /// The device whose consumer this is.
    pub fn device_of_consumer(&self, consumer_id: &str) -> Option<&AppDevice> {
        self.devices
            .iter()
            .find(|d| d.consumer_id.as_deref() == Some(consumer_id))
    }
}

pub fn shares_json(shares: &BTreeMap<Provider, BTreeMap<Window, f64>>) -> Value {
    let mut out = Map::new();
    for (p, windows) in shares {
        let w: Map<String, Value> = windows
            .iter()
            .map(|(w, v)| (w.as_str().to_string(), json!(v)))
            .collect();
        out.insert(p.as_str().to_string(), Value::Object(w));
    }
    Value::Object(out)
}

// --- State file -----------------------------------------------------------------------

fn s(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(String::from)
}

fn f(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

fn providers(v: Option<&Value>) -> Vec<Provider> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| p.as_str().and_then(Provider::parse))
                .collect()
        })
        .unwrap_or_default()
}

pub fn load(data: &Value) -> V2 {
    let list = |key: &str| {
        data.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut v2 = V2::default();
    for d in list("devices") {
        let (Some(id), Some(public_key)) = (s(d.get("id")), s(d.get("public_key"))) else {
            continue;
        };
        v2.devices.push(AppDevice {
            id,
            name: s(d.get("name")).unwrap_or_default(),
            person: s(d.get("person")).unwrap_or_default(),
            public_key,
            consumer_id: s(d.get("consumer_id")),
            donor_id: s(d.get("donor_id")),
            created_at: f(d.get("created_at")).unwrap_or(0.0),
            last_seen: f(d.get("last_seen")),
            version: s(d.get("version")),
            os: s(d.get("os")),
            renew_failed: providers(d.get("renew_failed")),
            accounts: Vec::new(),
        });
    }
    for i in list("invites") {
        let (Some(id), Some(sha)) = (s(i.get("id")), s(i.get("sha"))) else {
            continue;
        };
        let budget = policy::parse_budget(i.get("budget"), Budget::default()).unwrap_or_default();
        v2.invites.push(PendingInvite {
            id,
            invite: Invite {
                sha,
                expires_at: f(i.get("expires_at")).unwrap_or(0.0),
                used: i.get("used").and_then(Value::as_bool).unwrap_or(true),
            },
            name: s(i.get("name")).unwrap_or_default(),
            person: s(i.get("person")).unwrap_or_default(),
            uses: i.get("uses").and_then(Value::as_bool).unwrap_or(false),
            shares: crate::admin::parse_shares(i.get("shares")),
            budget,
            created_at: f(i.get("created_at")).unwrap_or(0.0),
            device_id: s(i.get("device_id")),
            opened_at: f(i.get("opened_at")),
        });
    }
    v2.min_version = data.get("min_version").and_then(min_version_from);
    v2.pool_view = data
        .get("pool_view")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    v2.hosted = serde_json::from_value(data["hosted_grants"].clone()).unwrap_or_default();
    v2.paused = data
        .get("relay_paused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    v2.slack = crate::slack::load(data.get("slack"));
    if let Some(models) = data.get("model_allowlist").and_then(Value::as_object) {
        for (p, list) in models {
            let (Some(p), Some(list)) = (Provider::parse(p), list.as_array()) else {
                continue;
            };
            let names: Vec<String> = list
                .iter()
                .filter_map(|m| m.as_str().map(String::from))
                .collect();
            // Only lists that still read as an allowlist; a bad one is dropped, not guessed.
            if policy::ModelAllowlist::parse(&names.join(",")).is_ok() {
                v2.models.insert(p, names);
            }
        }
    }
    v2
}

fn min_version_from(v: &Value) -> Option<MinVersion> {
    let min = Version::parse(v.get("version")?.as_str()?)?;
    let enforce = match v.get("enforce")? {
        Value::String(s) if s == "now" => Enforce::Now,
        Value::String(s) if s == "never" => Enforce::Never,
        Value::Number(n) => Enforce::Deadline(n.as_i64()?),
        _ => return None,
    };
    Some(MinVersion { min, enforce })
}

fn min_version_json(m: &MinVersion) -> Value {
    let enforce = match m.enforce {
        Enforce::Now => json!("now"),
        Enforce::Never => json!("never"),
        Enforce::Deadline(at) => json!(at),
    };
    json!({"version": m.min.to_string(), "enforce": enforce})
}

/// The v2 keys of the state file.
pub fn saved(v2: &V2) -> Map<String, Value> {
    let mut out = Map::new();
    let devices: Vec<Value> = v2
        .devices
        .iter()
        .map(|d| {
            json!({
                "id": d.id, "name": d.name, "person": d.person, "public_key": d.public_key,
                "consumer_id": d.consumer_id, "donor_id": d.donor_id,
                "created_at": d.created_at, "last_seen": d.last_seen,
                "version": d.version, "os": d.os, "renew_failed": d.renew_failed,
            })
        })
        .collect();
    let invites: Vec<Value> = v2
        .invites
        .iter()
        .map(|i| {
            json!({
                "id": i.id, "sha": i.invite.sha, "expires_at": i.invite.expires_at,
                "used": i.invite.used, "name": i.name, "person": i.person, "uses": i.uses,
                "shares": shares_json(&i.shares), "budget": i.budget,
                "created_at": i.created_at, "device_id": i.device_id, "opened_at": i.opened_at,
            })
        })
        .collect();
    out.insert("devices".into(), Value::Array(devices));
    out.insert("invites".into(), Value::Array(invites));
    out.insert(
        "min_version".into(),
        v2.min_version
            .as_ref()
            .map_or(Value::Null, min_version_json),
    );
    if !v2.models.is_empty() {
        let models: Map<String, Value> = v2
            .models
            .iter()
            .map(|(p, l)| (p.as_str().to_string(), json!(l)))
            .collect();
        out.insert("model_allowlist".into(), Value::Object(models));
    }
    if v2.slack != crate::slack::Book::default() {
        out.insert("slack".into(), crate::slack::saved(&v2.slack));
    }
    if v2.pool_view {
        out.insert("pool_view".into(), json!(true));
    }
    if !v2.hosted.is_empty() {
        out.insert("hosted_grants".into(), json!(v2.hosted));
    }
    if v2.paused {
        out.insert("relay_paused".into(), json!(true));
    }
    out
}

/// The `v2` part of `/api/state`.
pub fn snapshot(inner: &Inner, t: f64) -> Value {
    let online = |id: &str| inner.conns.values().any(|c| c.device_id == id);
    let devices: Vec<Value> = inner
        .v2
        .devices
        .iter()
        .map(|d| d.public(online(&d.id)))
        .collect();
    let invites: Vec<Value> = inner
        .v2
        .invites
        .iter()
        .filter(|i| !i.invite.used && t <= i.invite.expires_at)
        .map(PendingInvite::public)
        .collect();
    // Used and expired invites too, for the People view and the Add person dialog, which
    // follow an invite from sent to opened, joined and connected.
    let history: Vec<Value> = inner
        .v2
        .invites
        .iter()
        .filter(|i| i.invite.used || t > i.invite.expires_at)
        .map(|i| {
            let mut v = i.public();
            v["expired"] = json!(!i.invite.used && t > i.invite.expires_at);
            v
        })
        .collect();
    json!({
        "devices": devices,
        "invites": invites,
        "invite_history": history,
        "min_version": inner.v2.min_version.as_ref().map(min_version_json),
        "pool_view": inner.v2.pool_view,
        "paused": inner.v2.paused,
        "usage": inner.usage.usage_view(t),
        "models": inner.usage.models_view(t),
        "slack": crate::slack::snapshot(inner, t),
    })
}

// --- Admin API ------------------------------------------------------------------------

/// `str(data.get(key, "")).strip()[:limit]`.
fn text_of(data: &Map<String, Value>, key: &str, limit: usize) -> String {
    let raw = match data.get(key) {
        None | Some(Value::Null) => String::new(),
        v => py_str(v),
    };
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

/// The join link of an invite: the token rides in the fragment, so it never reaches a
/// server log on the way to the page.
pub fn join_link(public_url: &str, token: &str) -> String {
    format!("{public_url}/join#{token}")
}

/// `POST /api/invites`: a one-time invite for one device.
///
/// Body: `{"name": "Ana's laptop", "person": "Ana", "uses": true,
/// "shares": {"claude": {"5h": 50, "week": 30}}, "budget": {...}}`. At least one of `uses`
/// and `shares` is required.
pub async fn create_invite(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let name = text_of(&data, "name", 40);
    let person = {
        let p = text_of(&data, "person", 40);
        if p.is_empty() {
            name.clone()
        } else {
            p
        }
    };
    let uses = data.get("uses").and_then(Value::as_bool).unwrap_or(false);
    let shares = match data.get("shares") {
        None | Some(Value::Null) => BTreeMap::new(),
        raw => match crate::admin::validated_shares(raw) {
            Some(shares) => shares,
            None => return crate::admin::invalid_shares(),
        },
    };
    let budget = policy::parse_budget(
        data.get("budget").filter(|v| !v.is_null()),
        Budget::default(),
    );
    let (false, Some(budget)) = (name.is_empty(), budget) else {
        return api_error(
            400,
            "A name is required, and limits must be positive, with the hourly limit no more than the daily one",
            "relay_error",
        );
    };
    if !uses && shares.is_empty() {
        return api_error(
            400,
            "An invite needs a role: uses, shares, or both",
            "relay_error",
        );
    }
    let token = format!("inv_{}", protocol::token_urlsafe(32));
    let t = crate::now();
    let public = {
        let mut inner = relay.lock();
        let seconds = inner.pool.cfg.setup_key_seconds;
        let mut invite = Invite::new(digest(&token), t);
        invite.expires_at = (t + seconds).round_ties_even();
        let pending = PendingInvite {
            id: new_id("inv"),
            invite,
            name,
            person,
            uses,
            shares,
            budget,
            created_at: provider::py_round(t, 3),
            device_id: None,
            opened_at: None,
        };
        let public = pending.public();
        inner.v2.invites.retain(|i| {
            !(i.invite.used || t > i.invite.expires_at) || t - i.created_at < INVITE_KEEP_SECONDS
        });
        inner.v2.invites.push(pending);
        relay.save(&inner);
        public
    };
    relay.mark_dirty();
    tracing::info!(
        event = "invite_added",
        invite = public["id"].as_str().unwrap_or("")
    );
    let link = join_link(&relay.public_url, &token);
    json_ok(
        201,
        json!({"invite": public, "token": token, "link": link,
               "commands": [format!("relay join '{link}'"), "relay share   # or: relay codex, relay claude"]}),
    )
}

/// `POST /api/min-version`: `{"version": "2.1.0", "enforce": "now" | "24h" | "never"}`, or
/// `{"version": null}` to clear it. Sockets of older apps close with 4426 when it applies.
pub async fn set_min_version(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let min = match data.get("version") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) => {
            let Some(min) = Version::parse(v) else {
                return api_error(400, "Not a version (major.minor.patch)", "relay_error");
            };
            let now = crate::now() as i64;
            let enforce = match data.get("enforce").and_then(Value::as_str).unwrap_or("24h") {
                "now" => Enforce::Now,
                "never" => Enforce::Never,
                "24h" => MinVersion::in_24h(min.clone(), now).enforce,
                _ => return api_error(400, "enforce is now, 24h or never", "relay_error"),
            };
            Some(MinVersion { min, enforce })
        }
        Some(_) => return api_error(400, "Not a version (major.minor.patch)", "relay_error"),
    };
    let view = {
        let mut inner = relay.lock();
        inner.v2.min_version = min;
        relay.save(&inner);
        let connected: std::collections::BTreeSet<String> =
            inner.conns.values().map(|c| c.device_id.clone()).collect();
        for id in connected {
            crate::ws::rewelcome(&mut inner, &id);
        }
        inner.v2.min_version.as_ref().map(min_version_json)
    };
    // Apps already connected get an updated `welcome` immediately (or close with 4426 on
    // their next standing check when enforcement applies).
    relay.notify_all();
    relay.mark_dirty();
    tracing::info!(event = "min_version", x_json = %json!(view));
    json_ok(200, json!({"min_version": view}))
}

/// `POST /api/pool-view`: `{"on": true}` shows the pool in every app, `{"on": false}` hides
/// it. Apps learn it at once.
pub async fn set_pool_view(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(on) = data.get("on").and_then(Value::as_bool) else {
        return api_error(400, "on is true or false", "relay_error");
    };
    {
        let mut inner = relay.lock();
        inner.v2.pool_view = on;
        relay.save(&inner);
        crate::ws::push_pool(&mut inner);
    }
    relay.mark_dirty();
    tracing::info!(event = "pool_view", on = on);
    json_ok(200, json!({"pool_view": on}))
}

/// `POST /api/relay/pause`: `{"paused": true}` stops routing new consumer requests across the
/// whole relay while keeping the admin dashboard reachable; `{"paused": false}` resumes routing.
pub async fn set_relay_paused(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(paused) = data.get("paused").and_then(Value::as_bool) else {
        return api_error(400, "paused is true or false", "relay_error");
    };
    {
        let mut inner = relay.lock();
        inner.v2.paused = paused;
        relay.save(&inner);
    }
    relay.mark_dirty();
    tracing::info!(event = "relay_paused", paused = paused);
    json_ok(200, json!({"paused": paused}))
}

// --- The pool in the apps -----------------------------------------------------------------

/// One donor of one agent in the `pool` summary, before it is told whose device it goes to.
pub struct PoolEntry {
    pub base_donor_id: String,
    pub donor: PoolDonor,
}

/// The donors online per agent, from the numbers `/api/state` shows (`Donor::public`):
/// names, a state and percentages, nothing else. Built once per push for every app.
pub fn pool_donors(inner: &Inner, t: f64) -> Vec<(Provider, Vec<PoolEntry>)> {
    let pool = &inner.pool;
    let round = |x: f64| provider::py_round(x.max(0.0), 1);
    Provider::ALL
        .iter()
        .map(|p| {
            let mut list: Vec<PoolEntry> = Vec::new();
            for d in &pool.donors {
                if !d.shares.contains_key(p) || !d.available(*p, t) {
                    continue;
                }
                // Only app devices' donors, under the names the dashboard shows.
                let base = d.account_of.as_deref().unwrap_or(&d.id);
                let Some(dev) = inner
                    .v2
                    .devices
                    .iter()
                    .find(|x| x.donor_id.as_deref() == Some(base))
                else {
                    continue;
                };
                let public = d.public(&pool.cfg, t);
                let a = &public["providers"][p.as_str()];
                if a["state"].as_str() == Some("duplicate") {
                    continue;
                }
                let num = |v: &Value| v.as_f64().unwrap_or(0.0);
                let window = |w: Window| {
                    let don = &a["donation"][w.as_str()];
                    let share = num(&don["share"]);
                    let resets = if *p == Provider::Codex && d.codex_polling {
                        d.current(*p, w, t).and_then(|x| x.reset_at)
                    } else {
                        d.quota
                            .get(p)
                            .and_then(|q| q.reset_at(w))
                            .or_else(|| d.current(*p, w, t).and_then(|x| x.reset_at))
                    }
                    .filter(|r| *r > t);
                    PoolWindow {
                        share: round(share),
                        left: round(share - num(&don["donated"])),
                        resets_at: resets.map(|r| r as i64),
                    }
                };
                let limited = d.limited_until.get(p).copied().filter(|u| *u > t);
                let owner_off = Window::ALL
                    .iter()
                    .any(|w| a["donation"][w.as_str()]["owner_share"].as_f64() == Some(0.0));
                let state = match a["state"].as_str().unwrap_or("") {
                    _ if d.paused_by().is_some() => "paused",
                    "paused" => "paused",
                    "ok" if num(&a["inflight_tokens"]) > 0.0 => "busy",
                    "ok" => "ready",
                    "exhausted" if limited.is_some() => "limited",
                    "exhausted" if owner_off => "owner_off",
                    "exhausted" => "exhausted",
                    "ceiling" => "ceiling",
                    _ => "unavailable",
                };
                let name = |s: &str| s.chars().take(protocol::messages::MAX_SHORT).collect();
                list.push(PoolEntry {
                    base_donor_id: base.to_owned(),
                    donor: PoolDonor {
                        hosted: d.hosted.contains_key(p),
                        name: name(&dev.person),
                        device: name(&dev.name),
                        state: state.into(),
                        until: limited.filter(|_| state == "limited").map(|u| u as i64),
                        mine: false,
                        windows: PoolWindows {
                            five_hour: window(Window::FiveHour),
                            week: window(Window::Week),
                        },
                    },
                });
            }
            // Ready first, then busy, then the rest; by name within each.
            let rank = |s: &str| match s {
                "ready" => 0,
                "busy" => 1,
                _ => 2,
            };
            list.sort_by(|x, y| {
                (rank(&x.donor.state), &x.donor.name, &x.donor.device).cmp(&(
                    rank(&y.donor.state),
                    &y.donor.name,
                    &y.donor.device,
                ))
            });
            (*p, list)
        })
        .collect()
}

/// The `pool` summary for one device: the donors, the person's own marked and left out of the
/// sums, and the device's budget if it uses the pool.
pub fn pool_view(
    donors: &[(Provider, Vec<PoolEntry>)],
    inner: &Inner,
    device: &AppDevice,
    t: f64,
) -> PoolView {
    let own = crate::people::own_donors(inner, device);
    let agents = donors
        .iter()
        .map(|(p, list)| {
            let mut sum = PoolWindows::default();
            let mut donors: Vec<PoolDonor> = list
                .iter()
                .map(|e| {
                    let mut d = e.donor.clone();
                    d.mine = own.contains(&e.base_donor_id);
                    if !d.mine && matches!(d.state.as_str(), "ready" | "busy") {
                        for (s, w) in [
                            (&mut sum.five_hour, &d.windows.five_hour),
                            (&mut sum.week, &d.windows.week),
                        ] {
                            s.share += w.share;
                            s.left += w.left;
                        }
                    }
                    d
                })
                .collect();
            donors.truncate(protocol::messages::MAX_POOL_DONORS);
            for w in [&mut sum.five_hour, &mut sum.week] {
                w.share = provider::py_round(w.share, 1);
                w.left = provider::py_round(w.left, 1);
            }
            PoolAgent {
                agent: p.as_str().into(),
                pool: sum,
                donors,
            }
        })
        .collect();
    let budget = device
        .consumer_id
        .as_deref()
        .and_then(|c| inner.pool.consumer(c))
        .map(|c| PoolBudget {
            hour: PoolLimit {
                limit: c.budget.hour,
                used: c.used(policy::consumer::BudgetWindow::Hour, t),
            },
            day: PoolLimit {
                limit: c.budget.day,
                used: c.used(policy::consumer::BudgetWindow::Day, t),
            },
            parallel: PoolLimit {
                limit: c.budget.parallel,
                used: c.active,
            },
        });
    PoolView {
        agents,
        budget,
        board: Value::Null,
    }
}

/// Most devices, sessions and events in the `pool` board.
const MAX_BOARD: usize = 200;

/// An alias for a donor, consumer or request id in the `pool` board: stable while the
/// gateway runs, and no use for anything but telling the board's items apart.
fn alias(kind: char, id: &str) -> String {
    static SALT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let salt = SALT.get_or_init(|| protocol::token_hex(16));
    format!("{kind}{}", &digest(&format!("{salt}:{id}"))[..12])
}

/// The dashboard's main view for the apps: `/api/state` in its shape, built field by field
/// from an allowlist. Names, states, counts, percentages, times and model names per agent;
/// ids are aliases. Never an account email or folder, key, token, device id, address,
/// invite, Slack setting, flag detail, session key, or model of a request.
pub fn pool_board(inner: &Inner, t: f64) -> Value {
    let pool = &inner.pool;
    let cfg = &pool.cfg;
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let total = |k: &str| inner.totals.get(k).and_then(Value::as_u64).unwrap_or(0);
    let person_of = |id: &str| {
        inner
            .v2
            .devices
            .iter()
            .find(|d| d.donor_id.as_deref() == Some(id) || d.consumer_id.as_deref() == Some(id))
            .map(|d| d.person.clone())
    };
    let mut fb: Vec<i64> = inner.first_bytes.iter().copied().collect();
    fb.sort_unstable();
    let window = |w: &Value| {
        json!({"share": w["share"], "admin_share": w["admin_share"], "owner_share": w["owner_share"],
               "donated": w["donated"], "base": w["base"]})
    };
    let donors: Vec<Value> = pool
        .donors
        .iter()
        .take(MAX_BOARD)
        .map(|d| {
            let public = d.public(cfg, t);
            let providers: Map<String, Value> = public["providers"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(p, a)| {
                            let q = &a["quota"];
                            (
                                p.clone(),
                                json!({
                                    "state": a["state"], "hosted": a["hosted"], "used_tokens": a["used_tokens"],
                                    "donation": {"5h": window(&a["donation"]["5h"]),
                                                 "week": window(&a["donation"]["week"])},
                                    "quota": if q.is_null() { Value::Null } else {
                                        json!({"primary_pct": q["primary_pct"], "secondary_pct": q["secondary_pct"],
                                               "primary_reset_at": q["primary_reset_at"],
                                               "secondary_reset_at": q["secondary_reset_at"]})
                                    },
                                }),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "id": alias('d', &d.id), "name": public["name"],
                "person": person_of(d.account_of.as_deref().unwrap_or(&d.id)),
                "account_of": d.account_of.as_deref().map(|id| alias('d', id)),
                "state": public["state"], "paused_by": public["paused_by"], "providers": providers,
                "used_tokens": public["used_tokens"], "last_seen": public["last_seen"],
                "active_jobs": public["active_jobs"], "slots": public["slots"],
                "requests": public["requests"],
            })
        })
        .collect();
    let consumers: Vec<Value> = pool
        .consumers
        .iter()
        .take(MAX_BOARD)
        .map(|c| {
            let public = c.public(t);
            let flags: Vec<Value> = c
                .flags
                .iter()
                .take(1)
                .map(|f| json!({"kind": f.kind, "n": f.n, "at": f.at}))
                .collect();
            json!({
                "id": alias('c', &c.id), "name": public["name"], "person": person_of(&c.id),
                "device": !public["device"].is_null(), "requests": public["requests"],
                "budget": public["budget"], "used": public["used"], "active": public["active"],
                "flag_count": public["flag_count"], "flags": flags, "last_seen": public["last_seen"],
                "recent_flags": public["recent_flags"], "budget_reached": public["budget_reached"],
            })
        })
        .collect();
    let mut sessions: Vec<&policy::Session> = pool.sessions.values().collect();
    sessions.sort_by(|a, b| b.last_at.total_cmp(&a.last_at));
    let sessions: Vec<Value> = sessions
        .iter()
        .take(MAX_BOARD)
        .map(|s| {
            json!({
                "consumer_id": alias('c', &s.consumer_id), "donor_id": alias('d', &s.donor_id),
                "provider": s.provider, "sub": s.sub, "turns": s.turns,
                "input_tokens": s.input_tokens, "cached_tokens": s.cached_tokens,
                "output_tokens": s.output_tokens, "last_at": s.last_at,
            })
        })
        .collect();
    let event_ids = |e: &Value, key: &str, kind: char| {
        e[key]
            .as_str()
            .map_or(Value::Null, |id| json!(alias(kind, id)))
    };
    let recent: Vec<Value> = inner
        .recent
        .iter()
        .map(|e| {
            json!({
                "id": event_ids(e, "id", 'r'), "phase": e["phase"], "at": e["at"],
                "consumer_id": event_ids(e, "consumer_id", 'c'),
                "donor_id": event_ids(e, "donor_id", 'd'), "provider": e["provider"],
                "route": e["route"], "status": e["status"], "input_tokens": e["input_tokens"],
                "cached_tokens": e["cached_tokens"], "output_tokens": e["output_tokens"],
                "ms": e["ms"],
            })
        })
        .collect();
    // Requests in flight, as the dashboard's event stream would show them.
    let mut inflight: Vec<&policy::Job> = pool.jobs.values().filter(|j| !j.cancelled).collect();
    inflight.sort_by(|a, b| a.arrived.total_cmp(&b.arrived));
    let inflight: Vec<Value> = inflight
        .iter()
        .take(MAX_BOARD)
        .map(|j| {
            json!({
                "id": alias('r', &j.id), "consumer_id": alias('c', &j.consumer_id),
                "donor_id": j.donor.as_deref().map(|d| alias('d', d)), "provider": j.provider,
                "at": j.arrived,
            })
        })
        .collect();
    // Models seen in the last 7 days, per agent: names and counts, not who used them.
    let models = inner.usage.models_view(t);
    let models: Map<String, Value> = Provider::ALL
        .iter()
        .map(|p| {
            let seen: Vec<Value> = models[p.as_str()]
                .as_array()
                .map(|l| {
                    l.iter()
                        .take(20)
                        .map(|m| json!({"model": m["model"], "requests": n(&m["requests"])}))
                        .collect()
                })
                .unwrap_or_default();
            (p.as_str().to_string(), Value::Array(seen))
        })
        .collect();
    // Each device's use for the last hour and day, as the People view adds it up.
    let usage = inner.usage.usage_view(t);
    let counts = |ids: &[&str]| {
        let one = |w: &str| {
            let (requests, failed, tokens) = ids.iter().fold((0, 0, 0), |(r, f, tok), id| {
                let c = &usage[*id][w];
                (
                    r + n(&c["requests"]),
                    f + n(&c["failed"]),
                    tok + n(&c["input_tokens"]) + n(&c["output_tokens"]),
                )
            });
            json!({"requests": requests, "failed": failed, "tokens": tokens})
        };
        json!({"hour": one("hour"), "day": one("day")})
    };
    let online = |id: &str| inner.conns.values().any(|c| c.device_id == id);
    let people: Vec<Value> = inner
        .v2
        .devices
        .iter()
        .take(MAX_BOARD)
        .map(|d| {
            let gave = d.donor_id.as_deref().map(|base| {
                let mut ids = vec![base];
                ids.extend(
                    pool.donors
                        .iter()
                        .filter(|a| a.account_of.as_deref() == Some(base))
                        .map(|a| a.id.as_str()),
                );
                counts(&ids)
            });
            json!({
                "person": d.person, "name": d.name, "online": online(&d.id),
                "roles": d.roles(), "last_seen": d.last_seen,
                "used": d.consumer_id.as_deref().map(|id| counts(&[id])),
                "gave": gave,
            })
        })
        .collect();
    let providers: Map<String, Value> = Provider::ALL
        .iter()
        .map(|p| (p.as_str().into(), json!(p.name())))
        .collect();
    json!({
        "gateway": {"queued": pool.waiting.len(),
                    "providers": providers,
                    "policy": {"cache_seconds": cfg.policy_view()["cache_seconds"]}},
        "donors": donors, "consumers": consumers, "sessions": sessions, "recent": recent,
        "inflight": inflight,
        "totals": {"requests": total("requests"), "failed": total("failed"),
                   "input_tokens": total("input_tokens"), "cached_tokens": total("cached_tokens"),
                   "output_tokens": total("output_tokens"), "first_byte_ms_p50": fb.get(fb.len() / 2)},
        "models": models, "people": people,
    })
}

/// Removes a device, its donor and consumer, and closes its sockets. With the lock held.
pub fn remove_device(relay: &Relay, inner: &mut Inner, device_id: &str) -> bool {
    let Some(i) = inner.v2.devices.iter().position(|d| d.id == device_id) else {
        return false;
    };
    crate::hosted::remove_device(inner, device_id);
    let device = inner.v2.devices.remove(i);
    let pool = &mut inner.pool;
    let extras: Vec<String> = pool
        .donors
        .iter()
        .filter(|d| d.account_of.is_some() && d.account_of == device.donor_id)
        .map(|d| d.id.clone())
        .collect();
    for item in [device.donor_id.as_deref(), device.consumer_id.as_deref()]
        .into_iter()
        .flatten()
        .chain(extras.iter().map(String::as_str))
    {
        pool.donors.retain(|d| d.id != item);
        pool.consumers.retain(|c| c.id != item);
        pool.sessions
            .retain(|_, s| s.donor_id != item && s.consumer_id != item);
        for c in &mut pool.consumers {
            if c.donor_id.as_deref() == Some(item) {
                c.donor_id = None;
            }
        }
    }
    crate::ws::close_device(inner, device_id, protocol::close::REVOKED, "device removed");
    relay.save(inner);
    true
}

/// A donor or consumer was removed or reset by the admin: the device loses that role, and
/// goes when it has none left. With the lock held.
pub fn unlink(inner: &mut Inner, item: &str) {
    if let Some(id) = inner
        .v2
        .devices
        .iter()
        .find(|d| d.donor_id.as_deref() == Some(item))
        .map(|d| d.id.clone())
    {
        crate::hosted::remove_device(inner, &id);
    }
    let extras: Vec<String> = inner
        .pool
        .donors
        .iter()
        .filter(|d| d.account_of.as_deref() == Some(item))
        .map(|d| d.id.clone())
        .collect();
    inner.pool.donors.retain(|d| !extras.contains(&d.id));
    inner
        .pool
        .sessions
        .retain(|_, s| !extras.contains(&s.donor_id));
    let mut gone = Vec::new();
    for d in &mut inner.v2.devices {
        if d.donor_id.as_deref() == Some(item) {
            d.donor_id = None;
            d.accounts.clear();
            d.renew_failed.clear();
        }
        if d.consumer_id.as_deref() == Some(item) {
            d.consumer_id = None;
        }
        if d.donor_id.is_none() && d.consumer_id.is_none() {
            gone.push(d.id.clone());
        }
    }
    for id in &gone {
        inner.v2.devices.retain(|d| &d.id != id);
        crate::ws::close_device(inner, id, protocol::close::REVOKED, "device removed");
    }
    for id in inner
        .v2
        .devices
        .iter()
        .map(|d| d.id.clone())
        .collect::<Vec<_>>()
    {
        // A device that lost its donor stops sharing; its other sockets stay.
        crate::ws::refresh_roles(inner, &id);
    }
}

/// `DELETE /api/devices/<id>`.
pub fn delete_device(relay: &Relay, device_id: &str) -> Response {
    let removed = {
        let mut inner = relay.lock();
        remove_device(relay, &mut inner, device_id)
    };
    if !removed {
        return api_error(404, "Not found", "relay_error");
    }
    relay.notify_all();
    relay.mark_dirty();
    tracing::info!(event = "device_removed", device = device_id);
    send_json(204, None, &[])
}

// --- Join -----------------------------------------------------------------------------

/// `POST /v2/join`: an app trades a one-time invite for a device id, proving it holds the
/// key it enrolls. Wrong invites count toward the same per-address lockout as setup keys.
pub async fn join(relay: Arc<Relay>, mut req: Req) -> Response {
    if !req.header("content-type").starts_with("application/json") {
        return api_error(415, "JSON required", "relay_error");
    }
    let ip = req.client_ip();
    let raw = crate::http::read_body(&mut req, 16 * 1024)
        .await
        .unwrap_or_default();
    if relay.lock().attempts.blocked(&ip, crate::now()) {
        return api_error(
            429,
            "Too many wrong invites from this address. Try again later.",
            "rate_limit_error",
        );
    }
    let Ok(join) = serde_json::from_slice::<JoinRequest>(&raw) else {
        return api_error(400, "Body must be a join request", "relay_error");
    };
    let fail = |relay: &Relay| relay.lock().attempts.fail(&ip, crate::now());
    let key = match join.verify() {
        Ok(k) => k,
        Err(_) => {
            fail(&relay);
            return api_error(
                400,
                "The join request is malformed or its proof does not check",
                "relay_error",
            );
        }
    };
    let sha = digest(&join.invite);
    let t = crate::now();
    enum Outcome {
        Unknown,
        Used,
        Expired,
        Full(usize),
        Joined(JoinResponse),
    }
    let outcome = {
        let mut inner = relay.lock();
        let inner = &mut *inner;
        let mut found = None;
        for (n, i) in inner.v2.invites.iter().enumerate() {
            if policy::access::ct_eq(i.invite.sha.as_bytes(), sha.as_bytes()) && found.is_none() {
                found = Some(n);
            }
        }
        match found {
            None => Outcome::Unknown,
            Some(n) => {
                let full = !inner.v2.invites[n].shares.is_empty()
                    && inner.pool.cfg.max_donors != 0
                    && inner
                        .pool
                        .donors
                        .iter()
                        .filter(|d| d.account_of.is_none())
                        .count()
                        >= inner.pool.cfg.max_donors;
                if full
                    && !inner.v2.invites[n].invite.used
                    && t <= inner.v2.invites[n].invite.expires_at
                {
                    Outcome::Full(inner.pool.cfg.max_donors)
                } else {
                    match inner.v2.invites[n].invite.redeem(t) {
                        InviteCheck::Used => Outcome::Used,
                        InviteCheck::Expired => Outcome::Expired,
                        InviteCheck::Ok => {
                            let invite = inner.v2.invites[n].clone();
                            let device_id = new_id("app");
                            inner.v2.invites[n].device_id = Some(device_id.clone());
                            let name: String = join.name.trim().chars().take(40).collect();
                            let donor_id = (!invite.shares.is_empty()).then(|| {
                                let donor = Donor::new(
                                    new_id("dnr"),
                                    invite.name.clone(),
                                    format!("v2:{device_id}"),
                                    t,
                                    invite.shares.clone(),
                                );
                                let id = donor.id.clone();
                                inner.pool.add_donor(donor);
                                id
                            });
                            let consumer_id = invite.uses.then(|| {
                                let id = new_id("csm");
                                inner.pool.add_consumer(
                                    id.clone(),
                                    invite.name.clone(),
                                    format!("v2:{device_id}"),
                                    invite.budget,
                                    donor_id.clone(),
                                    t,
                                );
                                if let Some(c) = inner.pool.consumer_mut(&id) {
                                    c.key_expires = None;
                                    c.last_ip = Some(ip.clone());
                                    c.app = Some(AppLink {
                                        id: device_id.clone(),
                                        bound_at: provider::py_round(t, 3),
                                    });
                                }
                                id
                            });
                            let device = AppDevice {
                                id: device_id.clone(),
                                name,
                                person: invite.person.clone(),
                                public_key: base64::engine::general_purpose::STANDARD
                                    .encode(key.as_bytes()),
                                consumer_id,
                                donor_id: donor_id.clone(),
                                created_at: provider::py_round(t, 3),
                                last_seen: None,
                                version: None,
                                os: None,
                                renew_failed: Vec::new(),
                                accounts: Vec::new(),
                            };
                            let roles = device.roles();
                            inner.v2.devices.push(device);
                            relay.save(inner);
                            Outcome::Joined(JoinResponse {
                                device_id,
                                person: invite.person,
                                roles,
                                own_donor: donor_id,
                            })
                        }
                    }
                }
            }
        }
    };
    match outcome {
        Outcome::Unknown => {
            fail(&relay);
            tokio::time::sleep(Duration::from_secs(1)).await;
            api_error(401, "Unknown invite", "invalid_api_key")
        }
        Outcome::Used => {
            tracing::info!(event = "invite_reused", ip = ip.as_str());
            api_error(
                409,
                "This invite was already used. Ask the admin for a new one.",
                "invalid_api_key",
            )
        }
        Outcome::Expired => api_error(
            401,
            "This invite has expired. Ask the admin for a new one.",
            "invalid_api_key",
        ),
        Outcome::Full(max) => json_ok(
            409,
            json!({"error": "pool_limit",
                   "message": format!("The pool is limited to {max} donor accounts (RELAY_MAX_DONORS).")}),
        ),
        Outcome::Joined(resp) => {
            relay.mark_dirty();
            tracing::info!(event = "device_joined", device = resp.device_id.as_str());
            json_ok(200, serde_json::to_value(&resp).unwrap_or(Value::Null))
        }
    }
}
