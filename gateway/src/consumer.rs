//! Relayed requests: the checks every request from a device passes (`admit`), then its
//! `Flow` from routing to the last byte (`consumer_request`, `relay_job` and `stream_back` in
//! server.py, which this follows).
//!
//! A request runs in a task of its own. The device's socket carries the answer
//! (`ws::WsReply`); when the device cancels or its socket drops, the task sees it
//! (server.py's `client_gone`).

use crate::relay::{Live, Piece, Relay};
use crate::ws::WsReply;
use bytes::Bytes;
use policy::consts::{MAX_FAILOVERS, STREAM_IDLE_SECONDS, STREAM_LIMIT_SECONDS};
use policy::request::{prefix_chain, session_ids, session_key, vet_request, Vetted};
use policy::spec::spec;
use policy::{donor_fault, DonorFault, FaultState, How, Job, Limit};
use provider::{quota_from_meta, Provider, UsageScanner};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

// --- Relayed requests -----------------------------------------------------------------

/// A consumer's parallel slot, given back once: before the stream's last chunk, or when the
/// request ends some other way.
struct Slot {
    relay: Arc<Relay>,
    consumer_id: String,
    held: bool,
}

impl Slot {
    fn free(&mut self) {
        if self.held {
            self.held = false;
            self.relay.lock().pool.free_slot(&self.consumer_id);
            self.relay.mark_dirty();
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.free();
    }
}

/// The checks every relayed request passes, then its `Flow`: the consumer's address, the
/// policy and re-encoding (`vet_request`), the budget, then routing. Errors are answered
/// through `reply`.
#[allow(clippy::too_many_arguments)]
pub async fn admit(
    relay: Arc<Relay>,
    consumer_id: String,
    ip: String,
    rid: Option<String>,
    provider: Provider,
    upstream: String,
    headers: Vec<(String, String)>,
    body: Bytes,
    reply: WsReply,
) {
    let errors = &spec(provider).errors;
    // The request id the app's proxy made, unless it is malformed or a
    // request with that id is still open: then a new one, logged so the two can be joined.
    let rid = {
        let inner = relay.lock();
        match rid {
            Some(r) if protocol::valid_request_id(&r) && !inner.live.contains_key(&r) => r,
            other => {
                let new = protocol::new_request_id();
                if let Some(old) = other.filter(|r| protocol::valid_request_id(r)) {
                    tracing::info!(
                        event = "rid_replaced",
                        rid = new.as_str(),
                        was = old.as_str()
                    );
                }
                new
            }
        }
    };
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    if header(CHECK_HEADER) == "client" {
        return check_client(&relay, &rid, provider, &headers, header, reply).await;
    }
    let moved = {
        let mut inner = relay.lock();
        inner.pool.consumer_mut(&consumer_id).is_some_and(|c| {
            let moved = c
                .last_ip
                .as_deref()
                .is_some_and(|l| !l.is_empty() && l != ip);
            c.last_ip = Some(ip.clone());
            moved
        })
    };
    if moved {
        relay.flag(&consumer_id, "new_network", &ip);
    }

    // The consumer controls its own machine, so nothing here trusts the client. The provider
    // gets the gateway's re-encoding of a checked body, a fixed path, allowlisted headers, and
    // capped values.
    let cfg = relay.lock().pool.cfg.clone();
    let vetted = match vet_request(&cfg, provider, &upstream, &headers, &body) {
        Ok(v) => v,
        Err(r) => {
            if r.why == "client" {
                // Name the client (not secret) so a new CLI release that changes it is easy to spot.
                let originator = client_text(header("originator"), 40);
                let agent = client_text(header("user-agent").split(' ').next().unwrap_or(""), 60);
                tracing::info!(
                    event = "client_unknown",
                    rid = rid.as_str(),
                    provider = provider.as_str(),
                    originator = originator.as_str(),
                    agent = agent.as_str()
                );
            }
            tracing::info!(
                event = "request_refused",
                rid = rid.as_str(),
                consumer = consumer_id.as_str(),
                provider = provider.as_str(),
                why = r.why,
                detail = client_text(&r.field, 60).as_str()
            );
            relay.flag(
                &consumer_id,
                &format!("refused_{}", r.why),
                &client_text(&r.message, 120),
            );
            refused(&relay, &consumer_id);
            reply
                .error(r.code, &r.message, "invalid_request_error")
                .await;
            return;
        }
    };
    for kind in &vetted.anomalies {
        relay.flag(&consumer_id, kind, &vetted.model);
    }
    relay
        .lock()
        .usage
        .saw_model(provider, &vetted.model, crate::now());
    let taken = relay.lock().pool.take_slot(&consumer_id, crate::now());
    if let Err(limit) = taken {
        let message =
            match limit {
                Limit::Parallel => {
                    let parallel = relay
                        .lock()
                        .pool
                        .consumer(&consumer_id)
                        .map_or(0, |c| c.budget.parallel);
                    format!("This consumer has {parallel} requests running; that is its limit.")
                }
                Limit::Window(w) => {
                    format!(
                "This consumer has used its {} budget. It frees up as older usage ages out.",
                if w.as_str() == "hour" { "hourly" } else { "daily" }
            )
                }
            };
        let why = format!("budget_{}", limit.as_str());
        tracing::info!(
            event = "request_refused",
            rid = rid.as_str(),
            consumer = consumer_id.as_str(),
            provider = provider.as_str(),
            why = why.as_str()
        );
        relay.flag(&consumer_id, &why, "");
        refused(&relay, &consumer_id);
        reply.error(429, &message, errors.limit).await;
        return;
    }
    let slot = Slot {
        relay: relay.clone(),
        consumer_id: consumer_id.clone(),
        held: true,
    };
    let sub = session_ids(provider, &headers, Some(&vetted.parsed))
        .1
        .is_some();
    let session = session_key(&consumer_id, provider, &headers, Some(&vetted.parsed));
    match Flow::new(relay, rid, slot, provider, upstream, session, sub, vetted) {
        Some(mut flow) => {
            flow.watch = Some(reply.ctl.clone());
            flow.reply = Some(reply);
            tokio::spawn(flow.run());
        }
        // The consumer was removed meanwhile.
        None => reply.error(404, "Not found", "relay_error").await,
    }
}

/// `x-relay-check: client` (`relay account check`): does the gateway accept this client for
/// `provider`? Answered before the body, budget and routing, so it spends nothing, counts
/// nothing and flags nothing. It tells a device only what a refused request would.
pub const CHECK_HEADER: &str = "x-relay-check";

async fn check_client<'a>(
    relay: &Relay,
    rid: &str,
    provider: Provider,
    headers: &'a [(String, String)],
    header: impl Fn(&str) -> &'a str,
    reply: WsReply,
) {
    let cfg = relay.lock().pool.cfg.clone();
    let ok = policy::client_allowed(&cfg, provider, headers);
    let client: String = match provider {
        Provider::Codex => header("originator").chars().take(40).collect(),
        Provider::Claude | Provider::Antigravity => header("user-agent")
            .split('/')
            .next()
            .unwrap_or("")
            .chars()
            .take(40)
            .collect(),
    };
    tracing::info!(
        event = "client_check",
        rid = rid,
        provider = provider.as_str(),
        client = client.as_str(),
        ok = ok
    );
    if ok {
        reply
            .json(
                200,
                &json!({"ok": true, "provider": provider.as_str(), "client": client}),
            )
            .await;
    } else {
        let message = format!("This route only serves the {} client.", spec(provider).name);
        reply.error(403, &message, "invalid_request_error").await;
    }
}

/// Counts a request the gateway refused before routing, for the People view.
fn refused(relay: &Relay, consumer_id: &str) {
    let c = crate::usage::Counts {
        refused: 1,
        ..Default::default()
    };
    relay.lock().usage.note(consumer_id, crate::now(), &c);
}

/// What `next_chunk` gives the stream.
enum Next {
    Data(Bytes),
    /// The donor's last part arrived.
    End,
    /// The provider stream broke or the donor's socket closed: end the answer cleanly.
    Abort(Cut),
    /// The consumer left, the donor went silent or the stream ran too long: cut it short.
    Empty(Cut),
}

/// Which side ended an answer before its end (`ended` in the request event and log).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    /// The consumer cancelled the request or its socket closed.
    Client,
    /// The donor ended the answer broken (`res_abort`, a `cancel`, or a window breach).
    Donor,
    Truncated,
    /// The donor's socket closed, or it stopped sending its status.
    DonorLost,
    /// Nothing arrived for `STREAM_IDLE_SECONDS`.
    Idle,
    /// The answer ran past `STREAM_LIMIT_SECONDS`.
    Limit,
}

impl Cut {
    fn as_str(self) -> &'static str {
        match self {
            Cut::Client => "client",
            Cut::Donor | Cut::Truncated => "donor",
            Cut::DonorLost => "donor_lost",
            Cut::Idle => "idle",
            Cut::Limit => "limit",
        }
    }
}

/// One relayed request from routing to the last byte (`relay_job` and `stream_back`).
struct Flow {
    relay: Arc<Relay>,
    slot: Slot,
    /// Where the answer goes; taken when the answer starts.
    reply: Option<WsReply>,
    job_id: String,
    provider: Provider,
    model: String,
    route: Option<How>,
    /// The donor's pieces; acked to the donor as they are passed on.
    wrx: mpsc::UnboundedReceiver<Piece>,
    /// Window cost taken from `wrx` and not yet acked.
    unacked: u64,
    /// The consumer's cancel flag, watched while the answer streams.
    watch: Option<Arc<crate::ws::ReqCtl>>,
    started: Arc<tokio::sync::Notify>,
    began: Instant,
}

impl Flow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        relay: Arc<Relay>,
        job_id: String,
        slot: Slot,
        provider: Provider,
        upstream: String,
        session: String,
        sub: bool,
        vetted: Vetted,
    ) -> Option<Flow> {
        let (live, wrx) = Live::new(vetted.headers, Bytes::from(vetted.body));
        let started = live.started.clone();
        {
            let mut inner = relay.lock();
            let consumer = inner.pool.consumer(&slot.consumer_id)?;
            let mut job = Job::new(
                job_id.clone(),
                consumer,
                provider,
                upstream,
                session,
                live.body.len(),
                sub,
                crate::now(),
            );
            job.chain = prefix_chain(provider, Some(&vetted.parsed));
            job.adjusted = vetted.adjusted;
            if let Some(device) = inner.v2.device_of_consumer(&slot.consumer_id) {
                job.own_donors = crate::people::own_donors(&inner, device);
            }
            inner.pool.add_job(job);
            inner.live.insert(job_id.clone(), live);
        }
        Some(Flow {
            relay,
            slot,
            reply: None,
            job_id,
            provider,
            model: vetted.model,
            route: None,
            wrx,
            unacked: 0,
            watch: None,
            started,
            began: Instant::now(),
        })
    }

    async fn run(mut self) {
        self.relay_job().await;
        // The request is over: forget it.
        let mut inner = self.relay.lock();
        if let Some(job) = inner.pool.job_mut(&self.job_id) {
            job.cancelled = true;
        }
        crate::ws::drop_wire(&mut inner, &self.job_id, "request over");
        inner.pool.release(&self.job_id);
        inner.pool.remove_job(&self.job_id);
        inner.live.remove(&self.job_id);
    }

    fn client_gone(&self) -> bool {
        self.reply
            .as_ref()
            .is_none_or(|w| w.ctl.is_gone() || w.out.is_closed())
    }

    /// `Relay.emit`: a request event for the dashboards.
    fn emit(&self, phase: &str, extra: Value) {
        let event = {
            let inner = self.relay.lock();
            let Some(job) = inner.pool.job(&self.job_id) else {
                return;
            };
            let mut event = json!({
                "hosted": inner.live.get(&job.id).is_some_and(|l|l.direct.is_some()),
                "id": job.id, "phase": phase, "at": provider::py_round(crate::now(), 3),
                "consumer_id": job.consumer_id, "provider": job.provider,
                "donor_id": job.donor, "session": policy::json::py_prefix(&job.session, 8),
                "route": self.route.map(How::as_str), "model": Value::Null,
                "input_tokens": Value::Null, "cached_tokens": Value::Null,
                "output_tokens": Value::Null, "first_byte_ms": Value::Null, "ms": Value::Null,
                "status": Value::Null, "reason": Value::Null, "ended": Value::Null,
                "adjusted": job.adjusted,
            });
            if let (Value::Object(e), Value::Object(x)) = (&mut event, extra) {
                e.extend(x);
            }
            event
        };
        self.relay.publish("request", &event);
        log_request(&event);
        if matches!(phase, "done" | "failed" | "cancelled") {
            let mut inner = self.relay.lock();
            inner.recent.push_front(event);
            inner.recent.truncate(30);
            drop(inner);
            self.relay.mark_dirty();
        }
    }

    fn model(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("model".into(), json!(self.model));
        m
    }

    fn emit_with(&self, phase: &str, extra: Value) {
        let mut m = self.model();
        if let Value::Object(x) = extra {
            m.extend(x);
        }
        self.emit(phase, Value::Object(m));
    }

    /// `Relay.release`: the request is over on its donor, or taken back from it.
    fn release(&self) {
        let mut inner = self.relay.lock();
        inner.pool.release(&self.job_id);
        let waiting =
            !inner.pool.waiting.is_empty() || inner.pool.donors.iter().any(|d| !d.jobs.is_empty());
        drop(inner);
        if waiting {
            self.relay.notify_all(); // a slot or some share came free for a waiting request
        }
        self.relay.mark_dirty();
    }

    /// `Relay.failed`.
    fn failed(&self) {
        let mut inner = self.relay.lock();
        let failed = total(&inner.totals, "failed") + 1;
        inner.totals.insert("failed".into(), json!(failed));
        let t = crate::now();
        let c = crate::usage::Counts {
            failed: 1,
            ..Default::default()
        };
        let donor = inner.pool.job(&self.job_id).and_then(|j| j.donor.clone());
        inner.usage.note(&self.slot.consumer_id, t, &c);
        if let Some(d) = donor {
            inner.usage.note(&d, t, &c);
        }
        inner.pool.failed(&self.job_id, t);
    }

    /// `fail()` in `relay_job`: the request ends with an error the gateway makes.
    async fn fail(&mut self, code: u16, message: &str, reason: &str, kind: &str) {
        self.release();
        self.failed();
        self.emit_with("failed", json!({"status": code, "reason": reason}));
        if let Some(w) = &mut self.reply {
            w.error(code, message, kind).await;
        }
    }

    /// The donor's socket dropped before the first byte (`Live::lost`); clears the mark.
    fn take_lost(&self) -> bool {
        let mut inner = self.relay.lock();
        inner
            .live
            .get_mut(&self.job_id)
            .is_some_and(|l| std::mem::take(&mut l.lost))
    }

    /// Takes the request back from its donor for another attempt: fresh queues, and the
    /// donor (if still sending) told to stop.
    fn retake(&mut self, donor_id: String) {
        if let Some(job) = self.relay.lock().pool.job_mut(&self.job_id) {
            job.avoid = Some(donor_id);
        }
        self.release();
        let mut inner = self.relay.lock();
        crate::ws::drop_wire(&mut inner, &self.job_id, "failover");
        if let Some(job) = inner.pool.job_mut(&self.job_id) {
            job.reset();
        }
        if let Some(live) = inner.live.get_mut(&self.job_id) {
            self.wrx = live.reset();
        }
        self.unacked = 0;
    }

    fn assign(&self) -> Option<How> {
        let how = self.relay.lock().pool.assign(&self.job_id, crate::now());
        if how.is_some() {
            self.relay.notify_all();
        }
        how
    }

    /// `Relay.tend`, plus one case server.py meets only after a donor goes stale: the donor
    /// holding the request was removed by the admin. It is routed again at once.
    fn tend(&self) -> bool {
        let t = crate::now();
        let mut inner = self.relay.lock();
        let Some(job) = inner.pool.job(&self.job_id) else {
            return false;
        };
        if job.started {
            return false;
        }
        let claimed = job.claimed;
        let donor_id = job.donor.clone();
        let alive = donor_id
            .as_deref()
            .and_then(|d| inner.pool.donor(d))
            .map(|d| d.available(self.provider, t));
        let taken = match (&donor_id, alive) {
            (Some(d), None) => {
                inner.pool.release(&self.job_id);
                if let Some(job) = inner.pool.job_mut(&self.job_id) {
                    job.avoid = Some(d.clone());
                }
                true
            }
            _ => inner.pool.tend(&self.job_id, t),
        };
        drop(inner);
        if taken && claimed {
            tracing::info!(
                event = "donor_lost",
                donor = donor_id.as_deref().unwrap_or(""),
                rid = self.job_id.as_str(),
                alive = alive.unwrap_or(false)
            );
            self.relay.mark_dirty();
        }
        taken
    }

    fn withdraw(&self) -> bool {
        self.relay.lock().pool.withdraw(&self.job_id)
    }

    /// `Relay.mark_fault`.
    fn mark_fault(&self, donor_id: &str, state: FaultState) {
        self.relay
            .lock()
            .pool
            .mark_fault(donor_id, self.provider, state, crate::now());
        self.relay.notify_all();
        tracing::info!(
            event = "donor_fault",
            donor = donor_id,
            provider = self.provider.as_str(),
            state = state.as_str()
        );
        self.relay.mark_dirty();
    }

    async fn relay_job(&mut self) {
        let errors = &spec(self.provider).errors;
        let name = spec(self.provider).name;
        self.emit_with("received", json!({}));
        let busy = format!("Agent Relay has no {name} capacity right now. Try again later.");
        // A request waits for a free slot up to QUEUE_SECONDS. It moves to another donor when
        // its donor goes silent, or when the donor fails before the first byte (limit, login,
        // network), at most MAX_FAILOVERS times. Nothing has reached the consumer until then.
        let queue_seconds = self.relay.lock().pool.cfg.queue_seconds;
        let deadline = Instant::now() + Duration::from_secs_f64(queue_seconds);
        let mut failovers = 0;
        let mut suspect: Option<String> = None;
        let mut how = self.assign();
        let (status, meta) = loop {
            let Some(h) = how else {
                self.fail(429, &busy, "No donor capacity", errors.limit)
                    .await;
                return;
            };
            self.route = Some(h);
            self.emit_with("routed", json!({}));
            let started = loop {
                let _ = tokio::time::timeout(Duration::from_secs(1), self.started.notified()).await;
                if self.take_lost() {
                    // The donor went away before the first byte: as a failover.
                    let donor_id = self
                        .relay
                        .lock()
                        .pool
                        .job(&self.job_id)
                        .and_then(|j| j.donor.clone())
                        .unwrap_or_default();
                    failovers += 1;
                    tracing::info!(
                        event = "failover",
                        rid = self.job_id.as_str(),
                        donor = donor_id.as_str(),
                        provider = self.provider.as_str(),
                        fault = "disconnected"
                    );
                    if failovers > MAX_FAILOVERS {
                        self.fail(
                            503,
                            "No donor could serve the request right now. Try again.",
                            "Donor failed",
                            errors.server,
                        )
                        .await;
                        return;
                    }
                    self.retake(donor_id);
                    break false;
                }
                if self.is_started() {
                    break true;
                }
                if self.client_gone() {
                    if let Some(job) = self.relay.lock().pool.job_mut(&self.job_id) {
                        job.cancelled = true;
                    }
                    self.fail(499, "Client went away", "Client went away", errors.server)
                        .await;
                    return;
                }
                if self.tend() {
                    break false;
                }
                let claimed = self
                    .relay
                    .lock()
                    .pool
                    .job(&self.job_id)
                    .is_some_and(|j| j.claimed);
                if !claimed && Instant::now() > deadline && self.withdraw() {
                    self.fail(429, &busy, "Queue timeout", errors.limit).await;
                    return;
                }
            };
            if !started {
                crate::ws::drop_wire(&mut self.relay.lock(), &self.job_id, "taken back");
                how = self.assign(); // taken back from a lost or unsuitable donor
                continue;
            }
            let (status, meta, donor_id, others) = {
                let inner = self.relay.lock();
                let Some(job) = inner.pool.job(&self.job_id) else {
                    return;
                };
                let others = inner.pool.others(&self.job_id, crate::now());
                (
                    job.status,
                    job.meta.clone(),
                    job.donor.clone().unwrap_or_default(),
                    others,
                )
            };
            let mut fault = donor_fault(status, &meta);
            if fault == Some(DonorFault::Forbidden) && (suspect.is_some() || !others) {
                // A second donor refused it too, or there is no other to ask: pass the answer on.
                fault = None;
            }
            if fault == Some(DonorFault::Limit) && failovers >= MAX_FAILOVERS {
                let mut inner = self.relay.lock();
                inner
                    .pool
                    .bench(&donor_id, self.provider, &meta, crate::now());
                self.relay.save(&inner);
            }
            let Some(fault) = fault.filter(|_| failovers < MAX_FAILOVERS) else {
                break (status, meta);
            };
            // The donor failed before streaming anything: take the request to another donor.
            failovers += 1;
            tracing::info!(
                event = "failover",
                rid = self.job_id.as_str(),
                donor = donor_id.as_str(),
                provider = self.provider.as_str(),
                fault = fault.as_str()
            );
            match fault {
                DonorFault::Paused => {} // the donor's next poll carries the pause
                DonorFault::Limit => {
                    let inner = &mut *self.relay.lock();
                    inner
                        .pool
                        .bench(&donor_id, self.provider, &meta, crate::now());
                    self.relay.save(inner);
                    self.relay.mark_dirty();
                }
                DonorFault::Forbidden => suspect = Some(donor_id.clone()), // blamed only if another donor then serves it
                DonorFault::Unreachable => self.mark_fault(&donor_id, FaultState::Unreachable),
                _ => self.mark_fault(&donor_id, FaultState::LoginRejected),
            }
            self.retake(donor_id);
            how = self.assign();
        };
        if status == 200 {
            if let Some(s) = &suspect {
                self.mark_fault(s, FaultState::LoginRejected);
            }
        }
        if matches!(
            donor_fault(status, &meta),
            Some(
                DonorFault::LoginRejected | DonorFault::LoginUnavailable | DonorFault::Unreachable
            )
        ) {
            // Never pass on an error about a donor's login or network: it is not the consumer's.
            self.fail(
                503,
                "No donor could serve the request right now. Try again.",
                "Donor failed",
                errors.server,
            )
            .await;
            return;
        }
        self.stream_back(status, meta).await;
    }

    fn is_started(&self) -> bool {
        self.relay
            .lock()
            .pool
            .job(&self.job_id)
            .is_some_and(|j| j.started)
    }

    fn donor_alive(&self) -> bool {
        let inner = self.relay.lock();
        let t = crate::now();
        inner
            .pool
            .job(&self.job_id)
            .and_then(|j| j.donor.as_deref())
            .and_then(|d| inner.pool.donor(d))
            .is_some_and(|d| d.available(self.provider, t))
    }

    /// The next piece of the donor's answer (`next_chunk`). `Empty` when the consumer left,
    /// the donor went silent (no heartbeat), sent nothing until `idle_until`, or the stream ran
    /// past `deadline`.
    async fn next_chunk(&mut self, idle_until: Instant, deadline: Instant) -> Next {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Next::Empty(Cut::Limit);
            }
            if now >= idle_until {
                return Next::Empty(Cut::Idle);
            }
            let end = idle_until.min(deadline);
            let wait = (end - now).min(Duration::from_secs(5));
            if self.unacked > 0 && (self.unacked >= crate::ws::ACK_BATCH || self.wrx.is_empty()) {
                self.ack_donor().await;
            }
            let ctl = self.watch.clone();
            let gone = async {
                match &ctl {
                    Some(c) => c.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            // What the donor already sent comes first: an end that arrived with the consumer's
            // cancel still ends the answer.
            let piece = tokio::select! {
                biased;
                p = self.wrx.recv() => {
                    if let Some(Piece::Data(b)) = &p {
                        self.unacked += protocol::frame::cost(b.len());
                    }
                    Ok(p)
                }
                _ = gone => return Next::Empty(Cut::Client),
                _ = tokio::time::sleep(wait) => Err(()),
            };
            match piece {
                Ok(Some(Piece::Direct(b, _permit))) => return Next::Data(b),
                Ok(Some(Piece::Data(b))) => return Next::Data(b),
                Ok(Some(Piece::End)) => return Next::End,
                Ok(Some(Piece::Abort)) => return Next::Abort(Cut::Donor),
                Ok(Some(Piece::Truncated)) => return Next::Abort(Cut::Truncated),
                Ok(Some(Piece::Lost)) => return Next::Abort(Cut::DonorLost),
                Ok(None) => return Next::Empty(Cut::DonorLost),
                Err(()) => {
                    if !self.donor_alive() {
                        return Next::Empty(Cut::DonorLost);
                    }
                }
            }
        }
    }

    /// Frees what the consumer side took from the donor's window.
    async fn ack_donor(&mut self) {
        let bytes = std::mem::take(&mut self.unacked);
        let wid = self
            .relay
            .lock()
            .live
            .get(&self.job_id)
            .and_then(|l| l.donor_wire);
        if let Some(wid) = wid {
            crate::ws::ack_donor(&self.relay, wid, bytes).await;
        }
    }

    /// `stream_back`: the donor's answer, as it arrives, to the consumer.
    async fn stream_back(&mut self, status: u16, meta: provider::Meta) {
        self.emit_with("dispatched", json!({}));
        let (adjusted, streaming) = {
            let mut inner = self.relay.lock();
            let t = crate::now();
            let donor_id = inner.pool.job(&self.job_id).and_then(|j| j.donor.clone());
            if let (Some(q), Some(d)) = (
                if policy::routing::provider_failure(status, &meta) {
                    None
                } else {
                    quota_from_meta(self.provider, &meta)
                },
                donor_id.and_then(|d| inner.pool.donor_mut(&d)),
            ) {
                d.quota.insert(self.provider, q);
                d.note_quota(self.provider, &q, t);
            }
            inner
                .pool
                .job(&self.job_id)
                .map(|j| {
                    (
                        j.adjusted.clone(),
                        provider::streams(
                            self.provider,
                            &j.path,
                            meta.get("content-type").map_or("", String::as_str),
                        ),
                    )
                })
                .unwrap_or_default()
        };
        let ok = status == 200;
        let content_type = meta.get("content-type").cloned().unwrap_or_else(|| {
            if ok {
                "text/event-stream"
            } else {
                "application/json"
            }
            .to_string()
        });
        let (mut sink, mut sent) = match self.reply.take() {
            Some(w) => Sink::open(w, status, &content_type, &adjusted).await,
            None => (Sink::None, false),
        };

        let mut scanner = UsageScanner::new(self.provider);
        let mut first_byte_ms: Option<i64> = None;
        let mut complete = false;
        let deadline = Instant::now() + Duration::from_secs_f64(STREAM_LIMIT_SECONDS);
        let idle = Duration::from_secs_f64(STREAM_IDLE_SECONDS);
        let mut idle_until = Instant::now() + idle;
        let mut cut = (!sent).then_some(Cut::Client);
        // The socket has its own pings, so a quiet answer needs no keep-alive comments.
        while sent {
            match self.next_chunk(idle_until, deadline).await {
                Next::Data(chunk) => {
                    if first_byte_ms.is_none() {
                        let ms = (self.began.elapsed().as_secs_f64() * 1000.0).round() as i64;
                        first_byte_ms = Some(ms);
                        self.emit_with("streaming", json!({"first_byte_ms": ms}));
                    }
                    if ok {
                        scanner.feed(&chunk);
                    }
                    idle_until = Instant::now() + idle;
                    sent = sink.data(chunk).await;
                    if !sent {
                        cut = Some(Cut::Client);
                    }
                    if ok && streaming && scanner.failed() {
                        break;
                    }
                }
                Next::End => {
                    complete = true;
                    break;
                }
                Next::Abort(c) => {
                    cut = Some(c);
                    break;
                }
                Next::Empty(c) => {
                    // Cut the answer short: no last chunk, so the consumer sees a broken stream.
                    cut = Some(c);
                    sink.broken().await;
                    sent = false;
                }
            }
        }
        if self.unacked > 0 {
            self.ack_donor().await;
        }
        if !sent {
            complete = false;
        }
        // The consumer may send its next request as soon as this one ends: free its slot first.
        self.slot.free();
        if ok
            && complete
            && self.provider == Provider::Antigravity
            && content_type.starts_with("application/json")
        {
            scanner.finish_json();
        }
        // Also check older donors that send res_end on a clean but premature EOF.
        // The response head is committed. Abort this stream without another dispatch.
        if ok && streaming && scanner.failed() {
            complete = false;
            cut = Some(Cut::Donor);
        } else if ok && streaming && complete && !scanner.finished() {
            complete = false;
            cut = Some(Cut::Truncated);
        }
        let usage = scanner.tokens();
        sink.finish(sent, complete, usage, first_byte_ms).await;
        let ms = (self.began.elapsed().as_secs_f64() * 1000.0).round() as i64;
        let ended = cut.map(Cut::as_str);
        // Codex hangs up as soon as `response.completed` arrives, often before the donor's
        // end: the client has the whole answer, so the request is done and its tokens count.
        let client = cut == Some(Cut::Client);
        if ok && (complete || (client && scanner.finished())) {
            self.finish(usage, first_byte_ms);
            self.emit_with(
                "done",
                json!({"status": 200, "ms": ms, "first_byte_ms": first_byte_ms,
                       "input_tokens": usage.0, "cached_tokens": usage.1, "output_tokens": usage.2,
                       "ended": ended}),
            );
        } else if ok && client {
            // The client stopped the answer itself (an interrupt, a timeout of its own): not
            // a failure of the relay or the donor.
            self.relay.lock().pool.failed(&self.job_id, crate::now());
            self.emit_with(
                "cancelled",
                json!({"status": status, "ms": ms, "first_byte_ms": first_byte_ms,
                       "reason": "Cancelled by the client", "ended": ended}),
            );
        } else {
            self.failed();
            let reason = if ok && streaming && scanner.failed() {
                "Provider stream error".to_string()
            } else if cut == Some(Cut::Truncated) {
                "Stream truncated".to_string()
            } else if ok {
                "Stream interrupted".to_string()
            } else {
                format!("Provider returned {status}")
            };
            self.emit_with(
                "failed",
                json!({"status": status, "ms": ms, "first_byte_ms": first_byte_ms,
                       "reason": reason, "ended": ended}),
            );
        }
    }

    /// `Relay.finish`: counts a completed request.
    fn finish(&self, usage: (i64, i64, i64), first_byte_ms: Option<i64>) {
        let inner = &mut *self.relay.lock();
        let t = crate::now();
        let c = crate::usage::counts(usage);
        let donor = inner.pool.job(&self.job_id).and_then(|j| j.donor.clone());
        inner.usage.note(&self.slot.consumer_id, t, &c);
        if let Some(d) = donor {
            inner.usage.note(&d, t, &c);
        }
        inner.pool.finish(&self.job_id, usage, t);
        for (key, n) in [
            ("requests", 1),
            ("input_tokens", usage.0),
            ("cached_tokens", usage.1),
            ("output_tokens", usage.2),
        ] {
            let v = total(&inner.totals, key) + n;
            inner.totals.insert(key.into(), json!(v));
        }
        if let Some(ms) = first_byte_ms {
            inner.first_bytes.push_back(ms);
            while inner.first_bytes.len() > 200 {
                inner.first_bytes.pop_front();
            }
        }
        self.relay.save(inner);
    }
}

/// One log line per request event, with the request id as `rid`: the line VictoriaLogs
/// finds by id. Ids, counts and timings only, as every log line.
/// Text the consumer sent (a field name, a client name), made fit for a log line or a flag:
/// printable ASCII only, scrubbed of anything that looks secret, at most `cap` characters.
fn client_text(text: &str, cap: usize) -> String {
    let ascii: String = text
        .chars()
        .take(4 * cap)
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect();
    provider::scrub_text(&ascii).chars().take(cap).collect()
}

fn log_request(e: &Value) {
    let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
    let n = |k: &str| e.get(k).and_then(Value::as_i64).unwrap_or(-1);
    tracing::info!(
        event = "request",
        rid = s("id"),
        phase = s("phase"),
        consumer = s("consumer_id"),
        donor = s("donor_id"),
        provider = s("provider"),
        route = s("route"),
        model = provider::scrub_text(&s("model").chars().take(80).collect::<String>()).as_str(),
        status = n("status"),
        ms = n("ms"),
        first_byte_ms = n("first_byte_ms"),
        input_tokens = n("input_tokens"),
        output_tokens = n("output_tokens"),
        reason = s("reason"),
        ended = s("ended")
    );
}

fn total(totals: &Map<String, Value>, key: &str) -> i64 {
    totals
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

/// Where `stream_back` writes: `res_head`, frames and `res_end` on the device's socket.
enum Sink {
    Ws(WsReply),
    None,
}

impl Sink {
    /// Sends the head. The bool is whether the consumer is still there.
    async fn open(
        w: WsReply,
        status: u16,
        content_type: &str,
        adjusted: &[String],
    ) -> (Sink, bool) {
        let mut meta = provider::Meta::new();
        meta.insert(
            "content-type".into(),
            content_type.chars().take(200).collect(),
        );
        if !adjusted.is_empty() {
            meta.insert(
                "x-relay-adjusted".into(),
                adjusted.join(", ").chars().take(1000).collect(),
            );
        }
        let head = protocol::Control::ResHead {
            id: w.id,
            status: status.clamp(100, 599),
            meta,
        };
        let sent = w.send(head).await;
        (Sink::Ws(w), sent)
    }

    async fn data(&mut self, chunk: Bytes) -> bool {
        match self {
            Sink::Ws(w) => w.data(&chunk).await,
            Sink::None => false,
        }
    }

    /// The donor went silent: the consumer must see a broken stream, not an end.
    async fn broken(&mut self) {
        if let Sink::Ws(w) = self {
            w.send(protocol::Control::ResAbort {
                id: w.id,
                reason: "donor went silent".into(),
            })
            .await;
            *self = Sink::None;
        }
    }

    /// `res_end`, or `res_abort` when the answer did not complete.
    async fn finish(
        self,
        sent: bool,
        complete: bool,
        usage: (i64, i64, i64),
        first_byte_ms: Option<i64>,
    ) {
        if let Sink::Ws(w) = self {
            if !sent {
                return;
            }
            let msg = if complete {
                protocol::Control::ResEnd {
                    id: w.id,
                    usage: protocol::messages::Usage {
                        input: usage.0.max(0) as u64,
                        cached: usage.1.max(0) as u64,
                        output: usage.2.max(0) as u64,
                    },
                    first_byte_ms: first_byte_ms.map(|m| m.max(0) as u64),
                }
            } else {
                protocol::Control::ResAbort {
                    id: w.id,
                    reason: "stream interrupted".into(),
                }
            };
            w.send(msg).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_text_is_ascii_scrubbed_and_capped() {
        let secret = "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123456789";
        let got = client_text(&format!("x\u{1b}[31m\u{e9}\n{secret} ada@example.com"), 60);
        assert!(
            got.is_ascii() && got.chars().all(|c| !c.is_ascii_control()),
            "{got}"
        );
        assert!(
            !got.contains(secret) && !got.contains("ada@example.com"),
            "{got}"
        );
        assert!(got.starts_with("x?[31m??"), "{got}");
        assert_eq!(client_text(&"a".repeat(500), 60).len(), 60);
        assert_eq!(client_text("safeguards", 60), "safeguards");
    }
}
