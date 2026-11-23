//! The donor side of the v1 API: `/donor/poll` (long poll), `/donor/heartbeat` and
//! `/donor/result/<id>` (`Handler.donor_poll`, `donor_heartbeat`, `donor_result` and
//! `donor_report` in server.py).

use crate::http::{api_error, json_ok, send_json, Req};
use crate::relay::{Piece, Relay};
use axum::response::Response;
use base64::Engine as _;
use futures_util::StreamExt as _;
use policy::consts::{MAX_SLOTS, POLL_SECONDS};
use policy::donor::parse_logins;
use policy::{parse_owner, Owner};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Seconds a full chunk queue may hold a result part up before the part counts as broken.
const PUT_TIMEOUT: Duration = Duration::from_secs(60);

fn authenticate(relay: &Relay, req: &Req) -> Option<String> {
    relay.donor_by_key(&req.header("authorization"))
}

fn unknown_donor() -> Response {
    api_error(401, "Unknown donor key", "relay_error")
}

/// What every donor request says about the donor: its logins, its slots, its owner's
/// settings, that it is alive.
fn report(relay: &Relay, donor_id: &str, req: &Req) {
    let logins = crate::http::header_text(&req.headers, "x-donor-logins").map(|l| parse_logins(&l));
    let slots = req.header("x-donor-slots");
    let slots = (!slots.is_empty() && slots.bytes().all(|b| b.is_ascii_digit()))
        .then(|| slots.parse::<i64>().unwrap_or(MAX_SLOTS));
    let owner: Option<Owner> = match crate::http::header_text(&req.headers, "x-donor-owner") {
        None => Some(Owner::default()),
        Some(raw) => parse_owner(&raw),
    };
    apply_report(relay, donor_id, logins, slots, owner);
}

/// A donor's report, from v1 headers or a v2 `status`: what it can serve, how many slots it
/// has, its owner's settings. None leaves a value as it was.
pub fn apply_report(
    relay: &Relay,
    donor_id: &str,
    logins: Option<Vec<provider::Provider>>,
    slots: Option<i64>,
    owner: Option<Owner>,
) {
    let t = crate::now();
    let mut notify = false;
    let mut dirty = false;
    let mut owner_log = None;
    {
        let mut inner = relay.lock();
        let pool = &mut inner.pool;
        let cfg = &pool.cfg;
        let Some(donor) = pool.donors.iter_mut().find(|d| d.id == donor_id) else {
            return;
        };
        let was = donor.state(cfg, t);
        donor.last_seen = t;
        if let Some(logins) = logins {
            if donor.note_logins(logins, t) {
                notify = true;
            }
        }
        if let Some(n) = slots {
            donor.slots = n.clamp(1, MAX_SLOTS);
        }
        if let Some(owner) = owner {
            if owner != donor.owner {
                let view = owner.to_json();
                let limited: Vec<&String> = view["shares"]
                    .as_object()
                    .map(|m| m.keys().collect())
                    .unwrap_or_default();
                owner_log = Some((view["paused"].to_string(), json!(limited).to_string()));
                donor.owner = owner;
                notify = true; // a resume or a higher limit can take waiting requests
                dirty = true;
            }
        }
        if donor.state(cfg, t) != was {
            dirty = true;
        }
    }
    if let Some((paused, limited)) = owner_log {
        tracing::info!(
            event = "donor_owner",
            donor = donor_id,
            paused_json = paused.as_str(),
            limited_json = limited.as_str()
        );
    }
    if notify {
        relay.notify_all();
    }
    if dirty {
        relay.mark_dirty();
    }
}

/// A donor says it is alive, every few seconds, even while all its slots are busy.
pub fn heartbeat(relay: Arc<Relay>, req: Req) -> Response {
    let Some(id) = authenticate(&relay, &req) else {
        return unknown_donor();
    };
    if let Some(d) = relay.lock().pool.donor_mut(&id) {
        d.beats = true;
    }
    report(&relay, &id, &req);
    // The donor's own view of itself, for the owner's page on the device.
    let view = {
        let inner = relay.lock();
        let pool = &inner.pool;
        pool.donor(&id)
            .map(|d| d.public(&pool.cfg, crate::now()))
            .unwrap_or(Value::Null)
    };
    json_ok(200, json!({"donor": view}))
}

/// The long poll: the next request for this donor, or 204 after `POLL_SECONDS`.
pub async fn poll(relay: Arc<Relay>, req: Req) -> Response {
    let Some(id) = authenticate(&relay, &req) else {
        return unknown_donor();
    };
    // The donor reports which logins it can use, so routing skips the others.
    report(&relay, &id, &req);
    let deadline = Instant::now() + Duration::from_secs_f64(POLL_SECONDS);
    let mut first = true;
    loop {
        let changed = relay.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let job = {
            let mut inner = relay.lock();
            let t = crate::now();
            let found = if first {
                let pool = &mut inner.pool;
                let was = pool.donor(&id).map(|d| d.state(&pool.cfg, t));
                let found = pool.poll(&id, t);
                if pool.donor(&id).map(|d| d.state(&pool.cfg, t)) != was {
                    relay.mark_dirty();
                }
                found
            } else {
                let found = inner.pool.next_for(&id, t);
                if let Some(job_id) = &found {
                    inner.pool.claim(&id, job_id, t);
                }
                found
            };
            found.and_then(|job_id| {
                let job = inner.pool.job(&job_id)?;
                let live = inner.live.get(&job_id)?;
                let headers: Map<String, Value> = live
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                Some(json!({
                    "id": job.id, "provider": job.provider, "path": job.path,
                    "headers": headers,
                    "body_b64": base64::engine::general_purpose::STANDARD.encode(&live.body),
                }))
            })
        };
        first = false;
        if let Some(payload) = job {
            return json_ok(200, payload);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return send_json(204, None, &[]);
        }
        let _ = tokio::time::timeout(left.min(Duration::from_secs(5)), changed).await;
        let mut inner = relay.lock();
        if let Some(d) = inner.pool.donor_mut(&id) {
            if !d.beats {
                // An older donor shows it is alive only by polling. A current one sends
                // heartbeats, so a poll left open by a donor that died does not count.
                d.last_seen = crate::now();
            }
        }
    }
}

/// `int(text)` as Python reads a header: surrounding spaces allowed, else an error.
fn py_int(text: &str) -> Option<i64> {
    let t = text.trim();
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
        return None;
    }
    if digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    t.replace('_', "").parse().ok()
}

fn cancelled(relay: &Relay, job_id: &str) -> bool {
    relay.lock().pool.job(job_id).is_none_or(|j| j.cancelled)
}

/// Takes one part of a donor's result. Parts arrive in order on one connection. Proxies such
/// as Cloudflare hold a streamed request body until it ends, so the donor sends each piece of
/// the provider stream as its own short POST.
pub async fn result(relay: Arc<Relay>, req: Req, job_id: String) -> Response {
    let Some(donor_id) = authenticate(&relay, &req) else {
        return unknown_donor();
    };
    let part = py_int(&req.header_or("x-result-part", "0")).unwrap_or(-1);
    let chunks = {
        let mut inner = relay.lock();
        // A donor sending its answer is alive, heartbeat or not.
        inner.pool.seen(&donor_id, crate::now());
        if inner.pool.claimed_by(&donor_id, &job_id).is_none() {
            drop(inner);
            return api_error(404, "Unknown request", "relay_error");
        }
        let Some(live) = inner.live.get(&job_id) else {
            drop(inner);
            return api_error(404, "Unknown request", "relay_error");
        };
        if part != live.next_part {
            drop(inner);
            return api_error(409, "Result part out of order", "relay_error");
        }
        // Once part 0 is in, the request may move to another donor (failover) and get a fresh
        // queue, so this part writes only to the queue of the attempt it belongs to.
        live.chunks.clone()
    };
    if part == 0 {
        let status = py_int(&req.header_or("x-upstream-status", "502"))
            .and_then(|s| u16::try_from(s).ok())
            .filter(|s| (100..=999).contains(s));
        let meta = serde_json::from_str::<Value>(&req.header_or("x-upstream-meta", "{}"))
            .ok()
            .and_then(|v| provider::meta_from_json(&v));
        let (status, meta) = match (status, meta) {
            (Some(s), Some(m)) => (s, m),
            _ => (502, provider::Meta::new()),
        };
        let started = {
            let mut inner = relay.lock();
            if inner.pool.start(&donor_id, &job_id, status, meta) {
                inner.live.get_mut(&job_id).map(|live| {
                    live.next_part = 1;
                    live.started.clone()
                })
            } else {
                None
            }
        };
        let Some(started) = started else {
            return api_error(404, "Unknown request", "relay_error");
        };
        started.notify_one();
    } else if let Some(live) = relay.lock().live.get_mut(&job_id) {
        live.next_part += 1;
    }
    let mut more = req.header("x-result-more") == "1";
    let mut intact = req.header("x-result-abort") != "1";
    let mut body = req.body.into_data_stream();
    while let Some(frame) = body.next().await {
        let Ok(data) = frame else {
            intact = false;
            more = false;
            break;
        };
        if data.is_empty() || cancelled(&relay, &job_id) {
            continue;
        }
        if chunks
            .send_timeout(Piece::Data(data), PUT_TIMEOUT)
            .await
            .is_err()
        {
            intact = false;
            more = false;
            break;
        }
    }
    if !intact {
        let _ = chunks.send_timeout(Piece::Abort, PUT_TIMEOUT).await;
    } else if !more {
        let _ = chunks.send_timeout(Piece::End, PUT_TIMEOUT).await;
    }
    if !intact || cancelled(&relay, &job_id) {
        // Tells the donor to stop sending.
        send_json(410, None, &[("connection", "close".into())])
    } else {
        send_json(204, None, &[])
    }
}
