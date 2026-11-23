//! The admin API: login and logout, donors and consumers (`Handler.login`, `create_donor`,
//! `create_consumer`, `reset_consumer`, `consumer_limits`, `toggle_donor` and `do_DELETE`).

use crate::http::{api_error, json_body, json_ok, py_str, send_json, Req};
use crate::relay::{new_id, Relay};
use policy::request::digest;
use policy::{Budget, Donor};
use provider::{Provider, Window};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// `str(data.get(key, "")).strip()[:40]`.
fn name_of(data: &Map<String, Value>) -> String {
    let raw = match data.get("name") {
        None => String::new(),
        v => py_str(v),
    };
    raw.trim().chars().take(40).collect()
}

/// `data.get(key)` with JSON null read as missing, as Python's `.get()` gives None for both.
fn get<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

/// The setup lines the dashboard shows after creating a key.
fn commands(public_url: &str, role: &str, token: &str) -> Value {
    let url = public_url;
    let mut lines = vec![
        "mkdir -p ~/agent-relay && cd ~/agent-relay".to_string(),
        format!("curl -fsSLO {url}/get/{role}.py"),
    ];
    if role == "donor" {
        lines.push(format!(
            "python3 donor.py enroll --gateway {url} --token {token}"
        ));
        lines.push("python3 donor.py".into());
    } else {
        lines.push(format!(
            "python3 consumer.py setup --gateway {url} --token {token}"
        ));
        lines.push("python3 consumer.py codex   # or: claude".into());
    }
    json!(lines)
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

/// The shares of a new donor: `{provider: {"5h": pct, "week": pct}}`, or empty if invalid.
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

pub async fn create_donor(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let name = name_of(&data);
    let shares = parse_shares(data.get("shares"));
    let in_range = shares
        .values()
        .flat_map(|s| s.values())
        .all(|x| *x > 0.0 && *x <= 100.0);
    if name.is_empty() || shares.is_empty() || !in_range {
        return api_error(
            400,
            "A name, at least one provider, and shares between 1 and 100 percent are required",
            "relay_error",
        );
    }
    let token = format!("dnr_{}", protocol::token_urlsafe(32));
    let t = crate::now();
    let public = {
        let mut inner = relay.lock();
        let donor = Donor::new(new_id("dnr"), name, digest(&token), t, shares);
        let added = inner.pool.add_donor(donor).map(|d| d.id.clone()).map(|id| {
            let pool = &inner.pool;
            let public = pool.donor(&id).map(|d| d.public(&pool.cfg, crate::now()));
            (id, public.unwrap_or(Value::Null))
        });
        if added.is_some() {
            relay.save(&inner);
        }
        added
    };
    let Some((id, public)) = public else {
        let max = relay.lock().pool.cfg.max_donors;
        return json_ok(
            409,
            json!({"error": "pool_limit",
                   "message": format!("The pool is limited to {max} donor accounts (RELAY_MAX_DONORS).")}),
        );
    };
    relay.mark_dirty();
    tracing::info!(event = "donor_added", donor = id.as_str());
    json_ok(
        201,
        json!({"donor": public, "token": token,
               "commands": commands(&relay.public_url, "donor", &token)}),
    )
}

/// `parse_budget` with Python's `data.get("budget")`: null counts as left out.
fn budget_of(data: &Map<String, Value>, base: Budget) -> Option<Budget> {
    policy::parse_budget(get(data, "budget"), base)
}

pub async fn create_consumer(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let name = name_of(&data);
    let budget = budget_of(&data, Budget::default());
    let (false, Some(budget)) = (name.is_empty(), budget) else {
        return api_error(
            400,
            "A name is required, and limits must be positive, with the hourly limit no more than the daily one",
            "relay_error",
        );
    };
    let token = format!("csm_{}", protocol::token_urlsafe(32));
    let public = {
        let mut inner = relay.lock();
        let donor_id = match get(&data, "donor_id") {
            None => None,
            Some(Value::String(id)) if inner.pool.donor(id).is_some() => Some(id.clone()),
            Some(_) => {
                drop(inner);
                return api_error(400, "Unknown donor", "relay_error");
            }
        };
        let t = crate::now();
        let consumer =
            inner
                .pool
                .add_consumer(new_id("csm"), name, digest(&token), budget, donor_id, t);
        let out = (consumer.id.clone(), consumer.public(t));
        relay.save(&inner);
        out
    };
    relay.mark_dirty();
    let (id, public) = public;
    tracing::info!(event = "consumer_added", consumer = id.as_str());
    json_ok(
        201,
        json!({"consumer": public, "token": token,
               "commands": commands(&relay.public_url, "consumer", &token)}),
    )
}

/// The id between a route's prefix and suffix, as `removeprefix(...).removesuffix(...)`.
fn item<'a>(path: &'a str, prefix: &str, suffix: &str) -> &'a str {
    let rest = path.strip_prefix(prefix).unwrap_or(path);
    rest.strip_suffix(suffix).unwrap_or(rest)
}

pub async fn reset_consumer(relay: Arc<Relay>, mut req: Req) -> axum::response::Response {
    if let Err(r) = json_body(&mut req).await {
        return r;
    }
    let id = item(&req.path, "/api/consumers/", "/reset").to_string();
    let token = format!("csm_{}", protocol::token_urlsafe(32));
    let public = {
        let mut inner = relay.lock();
        let t = crate::now();
        if inner.pool.reset_device(&id, &digest(&token), t) {
            // A v2 device using this consumer loses that role.
            crate::devices::unlink(&mut inner, &id);
            relay.save(&inner);
            inner.pool.consumer(&id).map(|c| c.public(t))
        } else {
            None
        }
    };
    let Some(public) = public else {
        return api_error(404, "Not found", "relay_error");
    };
    relay.mark_dirty();
    tracing::info!(event = "consumer_reset", consumer = id.as_str());
    json_ok(
        200,
        json!({"consumer": public, "token": token,
               "commands": commands(&relay.public_url, "consumer", &token)}),
    )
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
                    Some(Value::String(d)) if inner.pool.donor(d).is_some() => Ok(Some(d.clone())),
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
            relay.save(&inner);
            let pool = &inner.pool;
            pool.donor(donor_id)
                .map(|d| d.public(&pool.cfg, crate::now()))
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
