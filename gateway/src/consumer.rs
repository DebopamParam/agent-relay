//! The consumer side of the v1 API: `/v1/enroll`, `/v1/whoami`, and the relayed requests on
//! `/v1/responses` (Codex) and `/anthropic/...` (Claude Code). `Handler.enroll`,
//! `consumer_request`, `relay_job` and `stream_back` in server.py.
//!
//! A relayed request runs in a task of its own; the HTTP handler waits for the response head
//! it sends. When the consumer hangs up before then, hyper drops the handler, and the task
//! sees its reply channel closed (server.py's `client_gone`).

use crate::http::{api_error, json_body, json_ok, read_body, Req};
use crate::relay::{new_id, Live, Piece, Relay};
use crate::ws::WsReply;
use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use policy::consts::{MAX_BODY, MAX_FAILOVERS, STREAM_IDLE_SECONDS, STREAM_LIMIT_SECONDS};
use policy::request::{prefix_chain, session_ids, session_key, vet_request, Vetted};
use policy::spec::spec;
use policy::{donor_fault, DonorFault, Enrolled, FaultState, How, Job, Limit};
use protocol::v1::{self, Signed};
use provider::{quota_from_meta, Provider, Secret, UsageScanner};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// After this long without a byte from the donor, a streamed answer gets an SSE comment, so
/// a proxy in front (Cloudflare cuts at 100 s) does not take the wait for a dead origin.
const KEEPALIVE: Duration = Duration::from_secs(30);
const KEEPALIVE_TEXT: &[u8] = b": keep-alive\n\n";

// --- Signatures -----------------------------------------------------------------------

/// `Relay.verify`: (the consumer whose device this is, if any; why the request is refused).
fn verify(
    relay: &Relay,
    method: &str,
    target: &str,
    req: &Req,
    body: &[u8],
) -> (Option<String>, Option<&'static str>) {
    let (device, time, nonce, signature) = (
        req.header("x-relay-device"),
        req.header("x-relay-time"),
        req.header("x-relay-nonce"),
        req.header("x-relay-signature"),
    );
    let signed = Signed {
        device: &device,
        time: &time,
        nonce: &nonce,
        signature: &signature,
    };
    let mut inner = relay.lock();
    let inner = &mut *inner;
    let owner = inner.pool.consumer_by_device(&device).map(|c| c.id.clone());
    let secret = inner
        .pool
        .consumer_by_device(&device)
        .and_then(|c| c.device.as_ref())
        .map(|d| d.secret.expose().to_string());
    match v1::verify(
        &signed,
        |_| secret,
        method,
        target,
        body,
        crate::now(),
        &mut inner.nonces,
    ) {
        Ok(()) => (owner, None),
        Err(refusal) => {
            let owner = match refusal {
                v1::Refusal::Unsigned | v1::Refusal::UnknownDevice => None,
                _ => owner,
            };
            (owner, Some(refusal.as_str()))
        }
    }
}

/// `GET /v1/whoami`: the consumer behind a signed request, for `consumer.py setup`.
pub fn whoami(relay: &Relay, req: &Req) -> Response {
    let (consumer, why) = verify(relay, "GET", &req.target, req, b"");
    let view = consumer.filter(|_| why.is_none()).and_then(|id| {
        let inner = relay.lock();
        let c = inner.pool.consumer(&id)?;
        let public = c.public(crate::now());
        Some(json!({"consumer": c.name, "id": c.id, "budget": c.budget, "used": public["used"]}))
    });
    match view {
        Some(v) => json_ok(200, v),
        None => api_error(401, "This device is not enrolled", "invalid_api_key"),
    }
}

/// `POST /v1/enroll`: a consumer device trades its one-time setup key for a device secret.
pub async fn enroll(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let ip = req.client_ip();
    if relay.lock().attempts.blocked(&ip, crate::now()) {
        return api_error(
            429,
            "Too many wrong setup keys from this address. Try again later.",
            "rate_limit_error",
        );
    }
    let token = match data.get("token") {
        None => String::new(),
        v => crate::http::py_str(v),
    };
    let device_id = new_id("dev");
    let secret = protocol::token_urlsafe(32);
    let outcome = if token.starts_with("csm_") {
        let mut inner = relay.lock();
        let sha = policy::request::digest(&token);
        let got = inner.pool.enroll(
            &sha,
            &ip,
            crate::now(),
            &device_id,
            Secret::new(secret.clone()),
        );
        if let Enrolled::Bound(..) = got {
            relay.save(&inner);
        }
        got
    } else {
        Enrolled::Unknown
    };
    match outcome {
        Enrolled::Unknown => {
            relay.lock().attempts.fail(&ip, crate::now());
            tokio::time::sleep(Duration::from_secs(1)).await;
            api_error(401, "Unknown setup key", "invalid_api_key")
        }
        Enrolled::Expired(_) => api_error(
            401,
            "This setup key has expired. Ask the admin for a new one.",
            "invalid_api_key",
        ),
        Enrolled::Used(id) => {
            relay.flag(&id, "reused_key", &ip);
            api_error(
                409,
                "This setup key was already used on another device. Ask the admin for a new one.",
                "invalid_api_key",
            )
        }
        Enrolled::Bound(id, device) => {
            relay.mark_dirty();
            tracing::info!(
                event = "consumer_enrolled",
                consumer = id.as_str(),
                device = device.as_str()
            );
            let name = relay
                .lock()
                .pool
                .consumer(&id)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            json_ok(
                200,
                json!({"consumer": name, "id": id, "device_id": device, "secret": secret}),
            )
        }
    }
}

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

/// `consumer_request`: checks a signed request and relays it. v1 consumers send no request
/// id: the gateway makes one, logs it on every line about the request, gives it to the
/// donor as the job id, and returns it in `X-Relay-Request-Id`, refusals included.
pub async fn request(
    relay: Arc<Relay>,
    req: Req,
    provider: Provider,
    upstream: String,
) -> Response {
    let rid = protocol::new_request_id();
    let mut resp = request_with(relay, req, provider, upstream, &rid).await;
    if let Ok(v) = HeaderValue::from_str(&rid) {
        resp.headers_mut().insert(protocol::REQUEST_ID_HEADER, v);
    }
    resp
}

async fn request_with(
    relay: Arc<Relay>,
    mut req: Req,
    provider: Provider,
    upstream: String,
    rid: &str,
) -> Response {
    let s = spec(provider);
    let errors = &s.errors;
    let Some(body) = read_body(&mut req, MAX_BODY).await else {
        return api_error(413, "Request too large", "relay_error");
    };
    // Only the enrolled device can send: each request carries an HMAC of the method, path,
    // time, a one-use nonce and the body, made with the device secret. The secret never travels.
    let (consumer, why) = verify(&relay, "POST", &req.target, &req, &body);
    let consumer_id = match (consumer, why) {
        (Some(id), None) => id,
        (consumer, why) => {
            let why = why.unwrap_or("unknown_device");
            if let Some(id) = consumer {
                relay.flag(&id, why, &req.client_ip());
            }
            tracing::info!(
                event = "request_refused",
                rid = rid,
                provider = provider.as_str(),
                why = why
            );
            return api_error(
                401,
                "Request is not signed by an enrolled device. Start the agent with consumer/consumer.py.",
                errors.auth,
            );
        }
    };
    let (reply, answer) = oneshot::channel();
    let headers = req.header_list();
    admit(
        relay,
        consumer_id,
        req.client_ip(),
        Some(rid.to_string()),
        provider,
        upstream,
        headers,
        body,
        Reply::Http(Some(reply)),
    )
    .await;
    answer.await.unwrap_or_else(|_| {
        api_error(500, "Request failed", "relay_error") // the task ended without an answer
    })
}

/// Where a request's answer goes.
pub enum Reply {
    /// A v1 HTTP request: the handler waits for the response head.
    Http(Option<oneshot::Sender<Response>>),
    /// A v2 socket request.
    Ws(WsReply),
}

impl Reply {
    fn gone(&self) -> bool {
        match self {
            Reply::Http(r) => r.as_ref().is_none_or(|r| r.is_closed()),
            Reply::Ws(w) => w.ctl.is_gone() || w.out.is_closed(),
        }
    }

    /// An error the gateway makes, if nothing was answered yet.
    async fn error(&mut self, code: u16, message: &str, kind: &str) {
        match self {
            Reply::Http(r) => {
                if let Some(r) = r.take() {
                    let _ = r.send(api_error(code, message, kind));
                }
            }
            Reply::Ws(w) => w.error(code, message, kind).await,
        }
    }
}

/// The checks every relayed request passes, v1 or v2, then its `Flow`: the consumer's
/// address, the policy and re-encoding (`vet_request`), the budget, then routing. Errors are
/// answered through `reply`.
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
    mut reply: Reply,
) {
    let errors = &spec(provider).errors;
    // The request id the app's proxy made (or the v1 handler), unless it is malformed or a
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
                let originator: String = header("originator").chars().take(40).collect();
                let agent: String = header("user-agent")
                    .split(' ')
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect();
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
                why = r.why
            );
            relay.flag(&consumer_id, &format!("refused_{}", r.why), &r.message);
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
            if let Reply::Ws(w) = &reply {
                flow.watch = Some(w.ctl.clone());
            }
            flow.reply = reply;
            tokio::spawn(flow.run());
        }
        // The consumer was removed meanwhile.
        None => reply.error(404, "Not found", "relay_error").await,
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
    /// The provider stream broke: end the answer cleanly, count the request as failed.
    Abort,
    /// Nothing for `KEEPALIVE`: send a comment.
    KeepAlive,
    /// The donor went silent or the stream ran too long: cut the answer short.
    Empty,
}

/// One relayed request from routing to the last byte (`relay_job` and `stream_back`).
struct Flow {
    relay: Arc<Relay>,
    slot: Slot,
    reply: Reply,
    job_id: String,
    provider: Provider,
    model: String,
    route: Option<How>,
    rx: mpsc::Receiver<Piece>,
    /// v2 donors' pieces; acked to the donor as they are passed on.
    wrx: mpsc::UnboundedReceiver<Piece>,
    /// Window cost taken from `wrx` and not yet acked.
    unacked: u64,
    /// A v2 consumer's cancel flag, watched while the answer streams.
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
        let (live, (rx, wrx)) = Live::new(vetted.headers, Bytes::from(vetted.body));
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
            job.own_donors = crate::people::own_donors(&inner, &slot.consumer_id);
            inner.pool.add_job(job);
            inner.live.insert(job_id.clone(), live);
        }
        Some(Flow {
            relay,
            slot,
            reply: Reply::Http(None),
            job_id,
            provider,
            model: vetted.model,
            route: None,
            rx,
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
        self.reply.gone()
    }

    /// `Relay.emit`: a request event for the dashboards.
    fn emit(&self, phase: &str, extra: Value) {
        let event = {
            let inner = self.relay.lock();
            let Some(job) = inner.pool.job(&self.job_id) else {
                return;
            };
            let mut event = json!({
                "id": job.id, "phase": phase, "at": provider::py_round(crate::now(), 3),
                "consumer_id": job.consumer_id, "provider": job.provider,
                "donor_id": job.donor, "session": policy::json::py_prefix(&job.session, 8),
                "route": self.route.map(How::as_str), "model": Value::Null,
                "input_tokens": Value::Null, "cached_tokens": Value::Null,
                "output_tokens": Value::Null, "first_byte_ms": Value::Null, "ms": Value::Null,
                "status": Value::Null, "reason": Value::Null, "adjusted": job.adjusted,
            });
            if let (Value::Object(e), Value::Object(x)) = (&mut event, extra) {
                e.extend(x);
            }
            event
        };
        self.relay.publish("request", &event);
        log_request(&event);
        if phase == "done" || phase == "failed" {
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
        self.reply.error(code, message, kind).await;
    }

    /// A v2 donor's socket dropped before the first byte (`Live::lost`); clears the mark.
    fn take_lost(&self) -> bool {
        let mut inner = self.relay.lock();
        inner
            .live
            .get_mut(&self.job_id)
            .is_some_and(|l| std::mem::take(&mut l.lost))
    }

    /// Takes the request back from its donor for another attempt: fresh queues, and the
    /// donor (if v2 and still sending) told to stop.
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
            (self.rx, self.wrx) = live.reset();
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
            .map(|d| d.alive(t));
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
                    // A v2 donor went away before the first byte: as a failover.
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
            .is_some_and(|d| d.alive(t))
    }

    /// The next piece of the donor's answer (`next_chunk`). `Empty` when the donor went silent
    /// (no heartbeat), sent nothing until `idle_until`, or the stream ran past `deadline`.
    async fn next_chunk(
        &mut self,
        idle_until: Instant,
        deadline: Instant,
        keepalive_at: Option<Instant>,
    ) -> Next {
        loop {
            let now = Instant::now();
            let end = idle_until.min(deadline);
            if now >= end {
                return Next::Empty;
            }
            let mut wait = (end - now).min(Duration::from_secs(5));
            if let Some(k) = keepalive_at {
                if now >= k {
                    return Next::KeepAlive;
                }
                wait = wait.min(k - now);
            }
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
            let piece = tokio::select! {
                p = self.rx.recv() => Ok(p),
                p = self.wrx.recv() => {
                    if let Some(Piece::Data(b)) = &p {
                        self.unacked += protocol::frame::cost(b.len());
                    }
                    Ok(p)
                }
                _ = gone => return Next::Empty,
                _ = tokio::time::sleep(wait) => Err(()),
            };
            match piece {
                Ok(Some(Piece::Data(b))) => return Next::Data(b),
                Ok(Some(Piece::End)) => return Next::End,
                Ok(Some(Piece::Abort)) => return Next::Abort,
                Ok(None) => return Next::Empty,
                Err(()) => {
                    if keepalive_at.is_some_and(|k| Instant::now() >= k) {
                        continue; // the keep-alive is due; the donor check waits its turn
                    }
                    if !self.donor_alive() {
                        return Next::Empty;
                    }
                }
            }
        }
    }

    /// Frees what the consumer side took from a v2 donor's window.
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
        let adjusted = {
            let mut inner = self.relay.lock();
            let t = crate::now();
            let donor_id = inner.pool.job(&self.job_id).and_then(|j| j.donor.clone());
            if let (Some(q), Some(d)) = (
                quota_from_meta(self.provider, &meta),
                donor_id.and_then(|d| inner.pool.donor_mut(&d)),
            ) {
                d.quota.insert(self.provider, q);
                d.note_quota(self.provider, &q, t);
            }
            inner
                .pool
                .job(&self.job_id)
                .map(|j| j.adjusted.clone())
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
        let sse = ok && content_type.starts_with("text/event-stream");
        let reply = std::mem::replace(&mut self.reply, Reply::Http(None));
        let (mut sink, mut sent) = Sink::open(reply, status, &content_type, &adjusted).await;

        let mut scanner = UsageScanner::new(self.provider);
        let mut first_byte_ms: Option<i64> = None;
        let mut complete = false;
        let deadline = Instant::now() + Duration::from_secs_f64(STREAM_LIMIT_SECONDS);
        let idle = Duration::from_secs_f64(STREAM_IDLE_SECONDS);
        let mut idle_until = Instant::now() + idle;
        // Keep-alive comments go only between SSE events, so they never split one. A socket
        // has its own pings, so v2 answers need none.
        let mut boundary = true;
        let mut last_write = Instant::now();
        while sent {
            let keepalive_at = (sse && boundary && sink.is_http()).then(|| last_write + KEEPALIVE);
            match self.next_chunk(idle_until, deadline, keepalive_at).await {
                Next::Data(chunk) => {
                    if first_byte_ms.is_none() {
                        let ms = (self.began.elapsed().as_secs_f64() * 1000.0).round() as i64;
                        first_byte_ms = Some(ms);
                        self.emit_with("streaming", json!({"first_byte_ms": ms}));
                    }
                    if ok {
                        scanner.feed(&chunk);
                    }
                    boundary = chunk.ends_with(b"\n\n") || chunk.ends_with(b"\r\n\r\n");
                    idle_until = Instant::now() + idle;
                    last_write = Instant::now();
                    sent = sink.data(chunk).await;
                }
                Next::KeepAlive => {
                    last_write = Instant::now();
                    sent = sink.data(Bytes::from_static(KEEPALIVE_TEXT)).await;
                }
                Next::End => {
                    complete = true;
                    break;
                }
                Next::Abort => break,
                Next::Empty => {
                    // Cut the answer short: no last chunk, so the consumer sees a broken stream.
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
        let usage = scanner.tokens();
        sink.finish(sent, complete, usage, first_byte_ms).await;
        let ms = (self.began.elapsed().as_secs_f64() * 1000.0).round() as i64;
        if ok && complete {
            self.finish(usage, first_byte_ms);
            self.emit_with(
                "done",
                json!({"status": 200, "ms": ms, "first_byte_ms": first_byte_ms,
                       "input_tokens": usage.0, "cached_tokens": usage.1, "output_tokens": usage.2}),
            );
        } else {
            self.failed();
            let reason = if ok {
                "Stream interrupted".to_string()
            } else {
                format!("Provider returned {status}")
            };
            self.emit_with(
                "failed",
                json!({"status": status, "ms": ms, "reason": reason}),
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
        reason = s("reason")
    );
}

fn total(totals: &Map<String, Value>, key: &str) -> i64 {
    totals
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

/// Where `stream_back` writes: a v1 chunked HTTP body, or `res_head`, frames and `res_end` on
/// a v2 socket.
enum Sink {
    Http(mpsc::Sender<Result<Bytes, std::io::Error>>),
    Ws(WsReply),
    None,
}

impl Sink {
    /// Sends the head. The bool is whether the consumer is still there.
    async fn open(
        reply: Reply,
        status: u16,
        content_type: &str,
        adjusted: &[String],
    ) -> (Sink, bool) {
        match reply {
            Reply::Http(r) => {
                let (tx, mut body_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
                let body = futures_util::stream::poll_fn(move |cx| body_rx.poll_recv(cx));
                let mut head = Response::builder()
                    .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
                    .header(
                        header::CONTENT_TYPE,
                        HeaderValue::from_str(content_type)
                            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
                    )
                    .header(header::CACHE_CONTROL, "no-cache");
                if !adjusted.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&adjusted.join(", ")) {
                        head = head.header("x-relay-adjusted", v);
                    }
                }
                let response = head
                    .header(header::CONNECTION, "close")
                    .body(Body::from_stream(body))
                    .expect("valid response");
                let sent = r.is_some_and(|r| r.send(response).is_ok());
                (Sink::Http(tx), sent)
            }
            Reply::Ws(w) => {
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
        }
    }

    fn is_http(&self) -> bool {
        matches!(self, Sink::Http(_))
    }

    async fn data(&mut self, chunk: Bytes) -> bool {
        match self {
            Sink::Http(tx) => tx.send(Ok(chunk)).await.is_ok(),
            Sink::Ws(w) => w.data(&chunk).await,
            Sink::None => false,
        }
    }

    /// The donor went silent: the consumer must see a broken stream, not an end.
    async fn broken(&mut self) {
        match self {
            Sink::Http(tx) => {
                let _ = tx
                    .send(Err(std::io::Error::other("donor went silent")))
                    .await;
            }
            Sink::Ws(w) => {
                w.send(protocol::Control::ResAbort {
                    id: w.id,
                    reason: "donor went silent".into(),
                })
                .await;
                *self = Sink::None;
            }
            Sink::None => {}
        }
    }

    /// The last chunk (HTTP), or `res_end` / `res_abort` (socket).
    async fn finish(
        self,
        sent: bool,
        complete: bool,
        usage: (i64, i64, i64),
        first_byte_ms: Option<i64>,
    ) {
        match self {
            Sink::Http(tx) => drop(tx),
            Sink::Ws(w) if sent => {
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
            _ => {}
        }
    }
}
