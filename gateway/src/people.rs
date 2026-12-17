//! The admin's people (M5): what the dashboard's Add person and People views call beside
//! `POST /api/invites` and `DELETE /api/devices/<id>`, the model allowlist, and the one
//! public call of the invite page.
//!
//! A person is the `person` name their invites and devices carry. Each computer joins with
//! its own invite; their consumers are never routed to any donor of the same person.

use crate::devices::{shares_json, AppDevice, PendingInvite};
use crate::http::{api_error, json_body, json_ok, send_json, Req};
use crate::relay::{Inner, Relay};
use axum::response::Response;
use policy::config::ModelAllowlist;
use policy::request::digest;
use provider::Provider;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// The original donor IDs of a device and its person's other devices.
pub fn own_donors(inner: &Inner, me: &AppDevice) -> Vec<String> {
    inner
        .v2
        .devices
        .iter()
        .filter(|d| d.id == me.id || (!me.person.is_empty() && d.person == me.person))
        .filter_map(|d| d.donor_id.clone())
        .collect()
}

/// `DELETE /api/invites/<id>`: an unused invite stops working at once.
pub fn revoke_invite(relay: &Relay, id: &str) -> Response {
    enum Outcome {
        Missing,
        Used,
        Done,
    }
    let outcome = {
        let mut inner = relay.lock();
        match inner.v2.invites.iter().position(|i| i.id == id) {
            None => Outcome::Missing,
            Some(n) if inner.v2.invites[n].invite.used => Outcome::Used,
            Some(n) => {
                inner.v2.invites.remove(n);
                relay.save(&inner);
                Outcome::Done
            }
        }
    };
    match outcome {
        Outcome::Missing => api_error(404, "Not found", "relay_error"),
        Outcome::Used => api_error(
            409,
            "This invite was already used. Remove the device instead.",
            "relay_error",
        ),
        Outcome::Done => {
            relay.mark_dirty();
            tracing::info!(event = "invite_revoked", invite = id);
            send_json(204, None, &[])
        }
    }
}

/// `POST /api/devices/<id>/shares`: `{"shares": {"claude": {"5h": 20, "week": 10}}}`, the
/// admin's share cap for a computer that shares. Takes effect on the next request; the app hears
/// it in a new `welcome`, so its sliders stop at the new mark.
pub async fn set_shares(relay: Arc<Relay>, mut req: Req, device_id: &str) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(shares) = crate::admin::validated_shares(data.get("shares")) else {
        return crate::admin::invalid_shares();
    };
    enum Outcome {
        Missing,
        NotSharing,
        Done(Value),
    }
    let outcome = {
        let mut inner = relay.lock();
        let inner = &mut *inner;
        match inner.v2.device(device_id).map(|d| d.donor_id.clone()) {
            None => Outcome::Missing,
            Some(None) => Outcome::NotSharing,
            Some(Some(donor_id)) => {
                let pool = &mut inner.pool;
                match pool.donor_mut(&donor_id) {
                    None => Outcome::Missing,
                    Some(d) => {
                        d.shares = shares.clone();
                        for account in pool
                            .donors
                            .iter_mut()
                            .filter(|d| d.account_of.as_ref() == Some(&donor_id))
                        {
                            let agent = account.id.split('~').nth(1).and_then(Provider::parse);
                            account.shares = agent
                                .and_then(|p| Some((p, shares.get(&p)?.clone())))
                                .into_iter()
                                .collect();
                        }
                        crate::hosted::reconcile(inner, device_id);
                        let now = crate::now();
                        let dup_changed = crate::donor::reconcile_duplicates(inner, now);
                        if !dup_changed.is_empty() {
                            crate::ws::push_donor_views(inner, &dup_changed, now);
                        }
                        let public = inner
                            .pool
                            .donor(&donor_id)
                            .map(|d| d.public(&inner.pool.cfg, now))
                            .unwrap_or(Value::Null);
                        relay.save(inner);
                        crate::ws::rewelcome(inner, device_id);
                        Outcome::Done(public)
                    }
                }
            }
        }
    };
    match outcome {
        Outcome::Missing => api_error(404, "Not found", "relay_error"),
        Outcome::NotSharing => api_error(400, "This computer does not share", "relay_error"),
        Outcome::Done(public) => {
            relay.notify_all();
            relay.mark_dirty();
            tracing::info!(event = "shares_changed", device = device_id);
            json_ok(
                200,
                json!({"donor": public, "shares": shares_json(&shares)}),
            )
        }
    }
}

/// `POST /api/models`: `{"provider": "claude", "models": ["claude-opus-*"]}`. Exact names
/// or a prefix with a trailing `*`; an empty list allows the provider's whole family again.
/// Saved, and used over `RELAY_*_MODELS` from then on.
pub async fn set_models(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(provider) = data
        .get("provider")
        .and_then(Value::as_str)
        .and_then(Provider::parse)
    else {
        return api_error(
            400,
            "provider is codex, claude or antigravity",
            "relay_error",
        );
    };
    let Some(list) = data.get("models").and_then(Value::as_array) else {
        return api_error(400, "models is a list of names", "relay_error");
    };
    let mut names = Vec::new();
    for m in list {
        match m.as_str().map(str::trim) {
            Some("") => {}
            Some(s) if s.len() <= 100 && !s.contains(',') => names.push(s.to_string()),
            _ => return api_error(400, "models is a list of names", "relay_error"),
        }
    }
    if names.len() > 50 {
        return api_error(400, "At most 50 models", "relay_error");
    }
    let allow = match ModelAllowlist::parse(&names.join(",")) {
        Ok(a) => a,
        Err(e) => return api_error(400, &e.to_string(), "relay_error"),
    };
    let wrong_family = allow.patterns.iter().find(|p| {
        let stem = p.trim_end_matches('*');
        if stem.is_empty() {
            return false;
        }
        let lower = stem.to_ascii_lowercase();
        match provider {
            Provider::Claude => !stem.starts_with("claude"),
            Provider::Antigravity => !stem.starts_with("gemini"),
            Provider::Codex => lower.starts_with("claude") || lower.starts_with("gemini"),
        }
    });
    if let Some(p) = wrong_family {
        let message = format!(
            "{p} is not a {} model: Claude Code takes claude-*, Antigravity takes gemini-*, and Codex takes OpenAI models",
            provider.name()
        );
        return api_error(400, &message, "relay_error");
    }
    let view = {
        let mut inner = relay.lock();
        inner.v2.models.insert(provider, allow.patterns.clone());
        inner.pool.cfg.models.insert(provider, allow.clone());
        relay.save(&inner);
        inner.pool.cfg.policy_view()
    };
    relay.mark_dirty();
    tracing::info!(
        event = "models_set",
        provider = provider.as_str(),
        n = allow.patterns.len()
    );
    json_ok(200, json!({"policy": view}))
}

/// `POST /v2/invite`: `{"invite": "inv_…"}` from the invite page, which reads the token from
/// its address's fragment, so the token travels in a body and never in a logged URL.
/// Answers who the invite is for and what it lets the computer do, or that it can no longer
/// be used. Unknown tokens count toward the same lockout as wrong invites at join.
pub async fn invite_info(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let ip = req.client_ip();
    if relay.lock().attempts.blocked(&ip, crate::now()) {
        return api_error(
            429,
            "Too many wrong invites from this address. Try again later.",
            "rate_limit_error",
        );
    }
    let token = data.get("invite").and_then(Value::as_str).unwrap_or("");
    if !token.starts_with("inv_") || token.len() > 128 {
        return api_error(400, "Not an invite", "relay_error");
    }
    let sha = digest(token);
    let t = crate::now();
    let found: Option<Value> = {
        let mut inner = relay.lock();
        let n = inner
            .v2
            .invites
            .iter()
            .position(|i| policy::access::ct_eq(i.invite.sha.as_bytes(), sha.as_bytes()));
        n.map(|n| {
            let i = &mut inner.v2.invites[n];
            let state = if i.invite.used {
                "used"
            } else if t > i.invite.expires_at {
                "expired"
            } else {
                "ok"
            };
            if state == "ok" && i.opened_at.is_none() {
                i.opened_at = Some(provider::py_round(t, 3));
            }
            page_view(i, state)
        })
    };
    match found {
        Some(v) => {
            relay.mark_dirty();
            json_ok(200, v)
        }
        None => {
            relay.lock().attempts.fail(&ip, crate::now());
            tokio::time::sleep(Duration::from_secs(1)).await;
            api_error(404, "Unknown invite", "invalid_api_key")
        }
    }
}

/// What the invite page may show: the person and computer, the roles with their limits,
/// and the expiry. Nothing about anyone else.
fn page_view(i: &PendingInvite, state: &str) -> Value {
    if state != "ok" {
        return json!({"state": state});
    }
    json!({
        "state": state, "person": i.person, "name": i.name,
        "shares": if i.shares.is_empty() { Value::Null } else { shares_json(&i.shares) },
        "uses": i.uses, "budget": if i.uses { json!(i.budget) } else { Value::Null },
        "expires_at": i.invite.expires_at,
    })
}
