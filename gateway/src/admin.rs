//! The admin API: login and logout, consumer limits, pausing donors, and removals
//! (`Handler.login`, `consumer_limits`, `toggle_donor` and `do_DELETE`). Devices are added
//! with invites (`devices::create_invite`).

use crate::http::{api_error, json_body, json_ok, py_str, send_json, Req};
use crate::relay::Relay;
use axum::response::Response;
use policy::Budget;
use provider::{Provider, Window};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// `data.get(key)` with JSON null read as missing, as Python's `.get()` gives None for both.
fn get<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

fn secure_cookie(relay: &Relay, req: &Req) -> &'static str {
    let https = req.header("x-forwarded-proto") == "https" || relay.public_url.starts_with("https");
    if https {
        "; Secure"
    } else {
        ""
    }
}

pub async fn login(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let ip = req.client_ip();
    let t = crate::now();
    if relay.lock().attempts.blocked(&ip, t) {
        tracing::info!(event = "login_blocked", ip = ip.as_str());
        return api_error(
            429,
            "Too many wrong tokens from this address. Try again later.",
            "relay_error",
        );
    }
    let token = match data.get("token") {
        None => String::new(),
        v => py_str(v),
    };
    if !policy::access::ct_eq(token.as_bytes(), relay.admin_token.as_bytes()) {
        relay.lock().attempts.fail(&ip, crate::now());
        tracing::info!(event = "login_failed", ip = ip.as_str());
        tokio::time::sleep(Duration::from_secs(1)).await;
        return api_error(401, "Wrong admin token", "relay_error");
    }
    let sid = protocol::token_urlsafe(32);
    relay.lock().admin.start(&sid, crate::now());
    let cookie = format!(
        "relay_admin={sid}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        policy::consts::ADMIN_SESSION_SECONDS as i64,
        secure_cookie(&relay, &req)
    );
    send_json(204, None, &[("set-cookie", cookie)])
}

pub fn logout(relay: &Relay, req: &Req) -> axum::response::Response {
    let sid = crate::http::admin_session(req);
    relay.lock().admin.end(&sid);
    send_json(
        204,
        None,
        &[(
            "set-cookie",
            "relay_admin=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict".into(),
        )],
    )
}

/// Python's `float(x)` of a JSON value: numbers, bools and numeric strings.
fn py_float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => provider::py_float(s),
        _ => None,
    }
}

/// The shares of an invite or a device: `{provider: {"5h": pct, "week": pct}}`, or empty if invalid.
pub fn parse_shares(raw: Option<&Value>) -> BTreeMap<Provider, BTreeMap<Window, f64>> {
    let mut shares = BTreeMap::new();
    let Some(Value::Object(raw)) = raw else {
        return shares;
    };
    let providers: Option<Vec<Provider>> = raw.keys().map(|k| Provider::parse(k)).collect();
    let Some(providers) = providers.filter(|p| !p.is_empty()) else {
        return shares;
    };
    for (provider, share) in providers.into_iter().zip(raw.values()) {
        let mut windows = BTreeMap::new();
        for w in Window::ALL {
            let value = share
                .as_object()
                .and_then(|s| s.get(w.as_str()))
                .and_then(py_float_of);
            match value {
                Some(v) => windows.insert(w, v),
                None => return BTreeMap::new(),
            };
        }
        shares.insert(provider, windows);
    }
    shares
}

pub(crate) const ADMIN_SHARE_CAP: f64 = 90.0;

/// Validate new admin caps.
pub fn validated_shares(raw: Option<&Value>) -> Option<BTreeMap<Provider, BTreeMap<Window, f64>>> {
    let shares = parse_shares(raw);
    let valid = !shares.is_empty()
        && shares
            .values()
            .flat_map(|s| s.values())
            .all(|x| (1.0..=ADMIN_SHARE_CAP).contains(x));
    valid.then_some(shares)
}

pub fn invalid_shares() -> Response {
    api_error(
        400,
        &format!("Shares must name an agent and be between 1 and {ADMIN_SHARE_CAP} percent"),
        "relay_error",
    )
}

/// `parse_budget` with Python's `data.get("budget")`: null counts as left out.
fn budget_of(data: &Map<String, Value>, base: Budget) -> Option<Budget> {
    policy::parse_budget(get(data, "budget"), base)
}

/// The id between a route's prefix and suffix, as `removeprefix(...).removesuffix(...)`.
fn item<'a>(path: &'a str, prefix: &str, suffix: &str) -> &'a str {
    let rest = path.strip_prefix(prefix).unwrap_or(path);
    rest.strip_suffix(suffix).unwrap_or(rest)
}

/// The admin's Dismiss: forgets a consumer's flags.
pub async fn dismiss_flags(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    if let Err(r) = json_body(&mut req).await {
        return r;
    }
    let id = item(&req.path, "/api/consumers/", "/flags/dismiss").to_string();
    let public = {
        let mut inner = relay.lock();
        let t = crate::now();
        let public = inner.pool.consumer_mut(&id).map(|c| {
            c.dismiss_flags();
            c.public(t)
        });
        if public.is_some() {
            relay.save(&inner);
        }
        public
    };
    match public {
        None => api_error(404, "Not found", "relay_error"),
        Some(public) => {
            tracing::info!(event = "flags_dismissed", consumer = id.as_str());
            relay.mark_dirty();
            json_ok(200, json!({"consumer": public}))
        }
    }
}

pub async fn consumer_limits(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let id = item(&req.path, "/api/consumers/", "/limits").to_string();
    enum Outcome {
        Missing,
        UnknownDonor,
        BadBudget,
        Done(Value),
    }
    let outcome = {
        let mut inner = relay.lock();
        let t = crate::now();
        match inner.pool.consumer(&id) {
            None => Outcome::Missing,
            Some(c) => {
                let budget = budget_of(&data, c.budget);
                // data.get("donor_id", current): an explicit null unlinks.
                let donor_id = match data.get("donor_id") {
                    None => Ok(c.donor_id.clone()),
                    Some(Value::Null) => Ok(None),
                    Some(Value::String(d)) => inner
                        .pool
                        .donor(d)
                        .map(|account| Some(account.account_of.as_ref().unwrap_or(d).clone()))
                        .ok_or(()),
                    Some(_) => Err(()),
                };
                match (donor_id, budget) {
                    (Err(()), _) => Outcome::UnknownDonor,
                    (Ok(_), None) => Outcome::BadBudget,
                    (Ok(donor_id), Some(budget)) => {
                        let c = inner.pool.consumer_mut(&id).expect("found above");
                        c.budget = budget;
                        c.donor_id = donor_id;
                        let public = c.public(t);
                        relay.save(&inner);
                        Outcome::Done(public)
                    }
                }
            }
        }
    };
    match outcome {
        Outcome::Missing => api_error(404, "Not found", "relay_error"),
        Outcome::UnknownDonor => api_error(400, "Unknown donor", "relay_error"),
        Outcome::BadBudget => api_error(
            400,
            "Limits must be positive, with the hourly limit no more than the daily one",
            "relay_error",
        ),
        Outcome::Done(public) => {
            relay.mark_dirty();
            json_ok(200, json!({"consumer": public}))
        }
    }
}

pub async fn toggle_donor(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    if let Err(r) = json_body(&mut req).await {
        return r;
    }
    let rest = req.path.strip_prefix("/api/donors/").unwrap_or(&req.path);
    let (donor_id, action) = rest.split_once('/').unwrap_or((rest, ""));
    let public = {
        let mut inner = relay.lock();
        let found = inner.pool.donor_mut(donor_id).map(|d| {
            d.paused = action == "pause";
            if action == "resume" {
                d.limited_until.clear();
                d.limit_strikes.clear();
            }
        });
        found.map(|()| {
            let now = crate::now();
            let dup_changed = crate::donor::reconcile_duplicates(&mut inner, now);
            if !dup_changed.is_empty() {
                crate::ws::push_donor_views(&inner, &dup_changed, now);
            }
            relay.save(&inner);
            let pool = &inner.pool;
            pool.donor(donor_id)
                .map(|d| d.public(&pool.cfg, now))
                .unwrap_or(Value::Null)
        })
    };
    let Some(public) = public else {
        return api_error(404, "Not found", "relay_error");
    };
    relay.notify_all();
    relay.mark_dirty();
    json_ok(200, json!({"donor": public}))
}

/// `do_DELETE`: removes a donor or a consumer, its sessions, and links to it.
pub async fn delete(relay: Arc<Relay>, req: Req) -> axum::response::Response {
    if !crate::http::is_admin(&relay, &req) {
        return api_error(401, "Login required", "relay_error");
    }
    if !req.header("content-type").starts_with("application/json") {
        return api_error(415, "JSON required", "relay_error");
    }
    let rest = req.path.strip_prefix("/api/").unwrap_or(&req.path);
    let (kind, item) = rest.split_once('/').unwrap_or((rest, ""));
    let removed = {
        let mut inner = relay.lock();
        if kind == "donors"
            && inner
                .pool
                .donor(item)
                .is_some_and(|d| d.account_of.is_some())
            && inner.conns.values().any(|c| c.dispatches(item))
        {
            return api_error(
                409,
                "This login is still shared by its device",
                "relay_error",
            );
        }
        let pool = &mut inner.pool;
        let removed = match kind {
            "donors" => pool
                .donors
                .iter()
                .position(|d| d.id == item)
                .map(|i| drop(pool.donors.remove(i))),
            "consumers" => pool
                .consumers
                .iter()
                .position(|c| c.id == item)
                .map(|i| drop(pool.consumers.remove(i))),
            "invites" => {
                drop(inner);
                return crate::people::revoke_invite(&relay, item);
            }
            "logs" => {
                drop(inner);
                return crate::logs::delete(&relay, item);
            }
            "devices" => {
                let gone = crate::devices::remove_device(&relay, &mut inner, item);
                drop(inner);
                if !gone {
                    return api_error(404, "Not found", "relay_error");
                }
                relay.notify_all();
                relay.mark_dirty();
                tracing::info!(event = "device_removed", device = item);
                return send_json(204, None, &[]);
            }
            _ => None,
        };
        if removed.is_some() {
            pool.sessions
                .retain(|_, s| s.donor_id != item && s.consumer_id != item);
            for c in &mut pool.consumers {
                if c.donor_id.as_deref() == Some(item) {
                    c.donor_id = None;
                }
            }
            crate::devices::unlink(&mut inner, item);
            relay.save(&inner);
        }
        removed.is_some()
    };
    if !removed {
        return api_error(404, "Not found", "relay_error");
    }
    // Requests waiting on a removed donor are routed again by their own task (see
    // consumer::tend), so they need not wait for the donor to go stale.
    relay.notify_all();
    relay.mark_dirty();
    send_json(204, None, &[])
}
