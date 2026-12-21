//! The v2 WebSocket, `/v2/ws` (build plan section 3): one socket per app process carries its
//! sharing (jobs to the app's donor) and its use of the pool (requests from the app's local
//! proxy), multiplexed by request id.
//!
//! - Handshake: `challenge` → `hello` (Ed25519 over the nonce) → `welcome`, or `refused` and
//!   close 4403, or `upgrade_required` and close 4426.
//! - Liveness: the gateway pings every 10 s and closes a socket silent for 35 s; a donor is
//!   offline 15 s after its last `status` (sent every 5 s). Behind Cloudflare a socket is
//!   never quiet for long.
//! - Flow control: each response stream has a window of `protocol::WINDOW` bytes; the
//!   receiver acks what it passed on. A full window pauses that request only. Nothing the
//!   reader does waits on one request.
//! - Requests go through `consumer::admit`: policy, re-encoding, budgets, routing, benching
//!   and own-donor exclusion.

use crate::consumer;
use crate::devices::SharedAccount;
use crate::relay::{Inner, Piece, Relay};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::Response;
use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use policy::Donor;
use protocol::frame::{self, BodyAssembler, MAX_FRAME};
use protocol::handshake::{self, HandshakeError};
use protocol::messages::{AccountStatus, Usage};
use protocol::{close, Control, RequestId, Verdict, WINDOW};
use provider::Provider;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify, Semaphore};

/// WebSocket ping interval. Cloudflare cuts idle sockets at about 100 s.
pub const PING: Duration = Duration::from_secs(10);
/// A socket that sent nothing (not even a pong) for this long is closed.
const IDLE: Duration = Duration::from_secs(35);
/// Time to answer the challenge.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Outgoing messages queued per socket.
const OUTBOX: usize = 64;
/// Requests one socket may have open at once.
const MAX_REQUESTS: usize = 256;
/// Request bodies one socket may have half sent at once.
const MAX_PENDING_BODY: u64 = 64 * 1024 * 1024;
/// Acks are sent once this much is consumed (or the queue is empty).
pub const ACK_BATCH: u64 = 64 * 1024;

/// One message for a socket's writer.
#[derive(Debug)]
pub enum Out {
    Text(String),
    Binary(Bytes),
    Close(u16, String),
}

pub type Outbox = mpsc::Sender<Out>;

/// An open, welcomed socket.
pub struct Conn {
    pub device_id: String,
    pub out: Outbox,
    /// Takes jobs for the device's donor (at most one socket per device).
    pub share: bool,
    /// Account donor IDs dispatched by this connection.
    donors: BTreeMap<String, Arc<Dispatch>>,
    replaced: bool,
    pub version: String,
    /// The app takes `pool` messages (its `status` said so).
    pub pool: bool,
    /// The last `pool` message sent, to send only changes.
    pub pool_sent: Option<String>,
}

impl Conn {
    pub(crate) fn dispatches(&self, donor_id: &str) -> bool {
        self.donors.contains_key(donor_id)
    }
}

/// Pushes a fresh `DonorView` to every connected sharing device named in `device_ids` (for
/// example when duplicate-account arbitration promotes or shadows another device).
pub fn push_donor_views(inner: &Inner, device_ids: &[String], t: f64) {
    for conn in inner
        .conns
        .values()
        .filter(|c| c.share && device_ids.iter().any(|id| id == &c.device_id))
    {
        let Some(base) = inner
            .v2
            .device(&conn.device_id)
            .and_then(|d| d.donor_id.as_deref())
        else {
            continue;
        };
        let Some(main) = inner.pool.donor(base) else {
            continue;
        };
        let view = main.public(&inner.pool.cfg, t);
        let mut accounts = BTreeMap::new();
        for (donor_id, reg) in &conn.donors {
            if let (Some(key), Some(d)) = (reg.account.as_ref(), inner.pool.donor(donor_id)) {
                accounts.insert(key.clone(), d.public(&inner.pool.cfg, t));
            }
        }
        let _ = conn
            .out
            .try_send(Out::Text(Control::DonorView { view, accounts }.encode()));
    }
}

/// One dispatcher's registration for as long as its account is reported on this socket.
struct Dispatch {
    account: Option<String>,
}

/// A request sent to a v2 donor, by its id on the donor's socket.
pub struct WireJob {
    pub job_id: String,
    pub donor_id: String,
    pub conn: u64,
    pub out: Outbox,
    /// The attempt's queue (`Live::wire`).
    pub data: mpsc::UnboundedSender<Piece>,
    /// Bytes (window cost) received and not yet acked.
    pub inflight: u64,
    pub started: bool,
}

/// The consumer side of one request on a socket: cancel flag and the response window.
pub struct ReqCtl {
    gone: AtomicBool,
    wake: Notify,
    credit: Semaphore,
    outstanding: Mutex<u64>,
}

impl Default for ReqCtl {
    fn default() -> ReqCtl {
        ReqCtl {
            gone: AtomicBool::new(false),
            wake: Notify::new(),
            credit: Semaphore::new(WINDOW as usize),
            outstanding: Mutex::new(0),
        }
    }
}

impl ReqCtl {
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// The consumer cancelled, or its socket closed.
    pub fn cancel(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.credit.close();
        self.wake.notify_waiters();
    }

    /// Resolves once the request is cancelled.
    pub async fn cancelled(&self) {
        loop {
            let n = self.wake.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.is_gone() {
                return;
            }
            n.await;
        }
    }

    /// The consumer passed `bytes` on. More than is outstanding is ignored, so a consumer
    /// cannot widen its window.
    pub fn ack(&self, bytes: u64) {
        let mut o = self.outstanding.lock().unwrap_or_else(|e| e.into_inner());
        let b = bytes.min(*o);
        *o -= b;
        drop(o);
        self.credit.add_permits(b as usize);
    }

    /// Waits for `cost` bytes of window. False once the request is cancelled.
    pub async fn take(&self, cost: u64) -> bool {
        let cost = cost.min(WINDOW) as u32;
        match self.credit.acquire_many(cost).await {
            Ok(p) => {
                p.forget();
                *self.outstanding.lock().unwrap_or_else(|e| e.into_inner()) += u64::from(cost);
                true
            }
            Err(_) => false,
        }
    }
}

type Running = Arc<Mutex<HashMap<RequestId, Arc<ReqCtl>>>>;

/// Where a v2 request's answer goes: its consumer's socket.
pub struct WsReply {
    pub out: Outbox,
    pub id: RequestId,
    pub ctl: Arc<ReqCtl>,
    running: Running,
}

impl Drop for WsReply {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl WsReply {
    pub async fn send(&self, msg: Control) -> bool {
        !self.ctl.is_gone() && self.out.send(Out::Text(msg.encode())).await.is_ok()
    }

    /// Body data, split into frames, each waiting for window.
    pub async fn data(&self, chunk: &[u8]) -> bool {
        for piece in chunk.chunks(frame::MAX_CHUNK) {
            let cost = frame::cost(piece.len());
            let ok = tokio::select! {
                ok = self.ctl.take(cost) => ok,
                _ = self.ctl.cancelled() => false,
            };
            if !ok {
                return false;
            }
            let f = frame::encode(self.id, piece).expect("chunk within limits");
            if self.out.send(Out::Binary(Bytes::from(f))).await.is_err() {
                return false;
            }
        }
        true
    }

    /// An error the gateway makes: head, the JSON body in the providers' error shape, end.
    pub async fn error(&self, code: u16, message: &str, kind: &str) {
        self.json(
            code,
            &json!({"type": "error", "error": {"message": message, "type": kind}}),
        )
        .await;
    }

    /// An answer the gateway makes itself: head, the JSON body, end.
    pub async fn json(&self, code: u16, body: &serde_json::Value) {
        let body = body.to_string();
        let mut meta = provider::Meta::new();
        meta.insert("content-type".into(), "application/json".into());
        let head = Control::ResHead {
            id: self.id,
            status: code.clamp(100, 599),
            meta,
        };
        if self.send(head).await && self.data(body.as_bytes()).await {
            self.send(Control::ResEnd {
                id: self.id,
                usage: Usage::default(),
                first_byte_ms: None,
            })
            .await;
        }
    }
}

// --- Handshake -------------------------------------------------------------------------

pub async fn upgrade(
    State(relay): State<Arc<Relay>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let ip = crate::http::client_ip(peer, &headers);
    ws.max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .on_upgrade(move |socket| run(relay, socket, ip))
}

type Sink = SplitSink<WebSocket, Message>;
type Stream = SplitStream<WebSocket>;

async fn send_now(sink: &mut Sink, msg: &Control) -> bool {
    sink.send(Message::Text(msg.encode().into())).await.is_ok()
}

async fn close_now(mut sink: Sink, code: u16, reason: &str) {
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_string().into(),
        })))
        .await;
    let _ = sink.close().await;
}

/// The next text message, skipping pings; None on close or anything else.
async fn next_text(stream: &mut Stream) -> Option<String> {
    loop {
        match stream.next().await? {
            Ok(Message::Text(t)) => return Some(t.to_string()),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            _ => return None,
        }
    }
}

fn now_i64() -> i64 {
    crate::now() as i64
}

fn format_utc(at: i64) -> String {
    let iso = crate::logging::rfc3339(at as f64);
    let prefix = iso.get(..16).unwrap_or(&iso);
    format!("{} UTC", prefix.replace('T', " "))
}

fn upgrade_text(min: &protocol::Version, deadline: Option<i64>) -> String {
    match deadline {
        Some(at) => format!(
            "Incompatible version: update to Agent Relay {min} or newer in Settings by {} to keep using it.",
            format_utc(at)
        ),
        None => format!(
            "Incompatible version: update to Agent Relay {min} or newer in Settings to keep using it."
        ),
    }
}

async fn run(relay: Arc<Relay>, socket: WebSocket, ip: String) {
    let (mut sink, mut stream) = socket.split();
    let nonce = handshake::new_nonce();
    let min = relay.lock().v2.min_version.clone();
    let challenge = Control::Challenge {
        nonce: handshake::nonce_b64(&nonce),
        time: now_i64(),
        min_version: min.as_ref().map(|m| m.min.to_string()),
        deadline: min.as_ref().and_then(|m| m.deadline()),
    };
    if !send_now(&mut sink, &challenge).await {
        return;
    }
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, next_text(&mut stream)).await {
        Ok(Some(t)) => Control::decode(&t).ok(),
        _ => None,
    };
    let Some(Control::Hello {
        device_id,
        version,
        os,
        time,
        signature,
    }) = hello
    else {
        tracing::info!(event = "ws_refused", why = "protocol");
        let _ = send_now(
            &mut sink,
            &Control::Refused {
                reason: "protocol".into(),
            },
        )
        .await;
        close_now(sink, close::PROTOCOL, "expected hello").await;
        return;
    };
    let device = relay.lock().v2.device(&device_id).cloned();
    let why = match &device {
        None => Some("unknown_device"),
        Some(d) => match handshake::parse_public(&d.public_key) {
            Err(_) => Some("bad_key"),
            Ok(key) => {
                match handshake::verify_hello(&key, &nonce, &device_id, time, &signature, now_i64())
                {
                    Ok(()) => None,
                    Err(HandshakeError::Skew(_)) => Some("clock_skew"),
                    Err(_) => Some("bad_signature"),
                }
            }
        },
    };
    let device = match (why, device) {
        (None, Some(d)) => d,
        (why, _) => {
            let why = why.unwrap_or("unknown_device");
            tracing::info!(event = "ws_refused", why = why, ip = ip.as_str());
            let _ = send_now(&mut sink, &Control::Refused { reason: why.into() }).await;
            close_now(sink, close::REFUSED, why).await;
            return;
        }
    };
    let warning = match min.map_or(Verdict::Ok, |m| m.check(&version, now_i64())) {
        Verdict::Ok => None,
        Verdict::Warn { min, deadline } => Some(upgrade_text(&min, deadline)),
        Verdict::UpgradeRequired { min } => {
            tracing::info!(
                event = "ws_refused",
                why = "upgrade_required",
                device = device.id.as_str()
            );
            let msg = Control::UpgradeRequired {
                min_version: min.to_string(),
            };
            let _ = send_now(&mut sink, &msg).await;
            close_now(sink, close::UPGRADE, "upgrade required").await;
            return;
        }
    };
    let welcome = {
        let inner = relay.lock();
        welcome_for(&inner, &device, warning)
    };
    if !send_now(&mut sink, &welcome).await {
        return;
    }

    let (out, rx) = mpsc::channel(OUTBOX);
    let conn_id = {
        let mut inner = relay.lock();
        inner.next_conn += 1;
        let id = inner.next_conn;
        inner.conns.insert(
            id,
            Conn {
                device_id: device.id.clone(),
                out: out.clone(),
                share: false,
                donors: BTreeMap::new(),
                replaced: false,
                version: version.clone(),
                pool: false,
                pool_sent: None,
            },
        );
        if let Some(d) = inner.v2.device_mut(&device.id) {
            d.last_seen = Some(provider::py_round(crate::now(), 3));
            d.version = Some(version.clone());
            d.os = Some(os.clone());
        }
        id
    };
    relay.mark_dirty();
    tracing::info!(
        event = "ws_connected",
        device = device.id.as_str(),
        conn = conn_id,
        version = version.as_str()
    );
    let done = Arc::new(Notify::new());
    let writer = tokio::spawn(write_loop(sink, rx, done.clone()));
    let mut session = Session {
        relay: relay.clone(),
        conn: conn_id,
        device_id: device.id.clone(),
        ip,
        version,
        out,
        pending: HashMap::new(),
        pending_bytes: 0,
        running: Arc::new(Mutex::new(HashMap::new())),
        reports: Default::default(),
        asked: None,
    };
    let why = session.read_loop(&mut stream, &done).await;
    session.cleanup();
    drop(session);
    // Let the writer flush a close it was given, then stop it.
    let _ = tokio::time::timeout(Duration::from_secs(2), done.notified()).await;
    writer.abort();
    tracing::info!(
        event = "ws_closed",
        device = device.id.as_str(),
        conn = conn_id,
        why = why
    );
}

async fn write_loop(mut sink: Sink, mut rx: mpsc::Receiver<Out>, done: Arc<Notify>) {
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;
    loop {
        tokio::select! {
            m = rx.recv() => {
                let ok = match m {
                    None => break,
                    Some(Out::Text(t)) => sink.send(Message::Text(t.into())).await.is_ok(),
                    Some(Out::Binary(b)) => sink.send(Message::Binary(b)).await.is_ok(),
                    Some(Out::Close(code, reason)) => {
                        close_now(sink, code, &reason).await;
                        done.notify_one();
                        return;
                    }
                };
                if !ok {
                    break;
                }
            }
            _ = ping.tick() => {
                if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    done.notify_one();
}

// --- One socket ------------------------------------------------------------------------

/// A request whose body is still arriving.
struct Pending {
    asm: BodyAssembler,
    provider: Provider,
    upstream: String,
    headers: Vec<(String, String)>,
    len: u64,
    rid: Option<String>,
}

struct Session {
    relay: Arc<Relay>,
    conn: u64,
    device_id: String,
    ip: String,
    version: String,
    out: Outbox,
    pending: HashMap<RequestId, Pending>,
    pending_bytes: u64,
    running: Running,
    /// When this socket's recent `error_report`s arrived (at most [`ERROR_REPORTS`] per
    /// [`ERROR_WINDOW`]).
    reports: std::collections::VecDeque<Instant>,
    /// When this socket last sent `ask_donors`.
    asked: Option<Instant>,
}

/// Error reports one socket may send per [`ERROR_WINDOW`]; more are dropped.
const ERROR_REPORTS: usize = 20;
const ERROR_WINDOW: Duration = Duration::from_secs(600);

impl Session {
    /// An app's scrubbed error, sent on to the error tracker (scrubbed again there).
    fn error_report(&mut self, event: serde_json::Value) {
        let now = Instant::now();
        while self
            .reports
            .front()
            .is_some_and(|t| now.duration_since(*t) > ERROR_WINDOW)
        {
            self.reports.pop_front();
        }
        if self.reports.len() >= ERROR_REPORTS || event.to_string().len() > 256 * 1024 {
            tracing::info!(
                event = "error_report_dropped",
                device = self.device_id.as_str()
            );
            return;
        }
        self.reports.push_back(now);
        let sent = crate::obs::forward(&self.device_id, &self.version, event);
        tracing::info!(
            event = "error_report",
            device = self.device_id.as_str(),
            sent = sent
        );
    }

    /// "Ask donors to come online": answered with `ask_donors_result` once Slack has the
    /// message (or why not). The read loop does not wait for Slack.
    fn ask_donors(&mut self) {
        let guard = Duration::from_secs_f64(crate::slack::SOCKET_GUARD);
        if let Some(at) = self.asked.filter(|at| at.elapsed() < guard) {
            let left = guard.saturating_sub(at.elapsed()).as_secs() as i64 + 1;
            let reply = Control::AskDonorsResult {
                outcome: protocol::messages::AskOutcome::Cooldown,
                retry_at: Some(now_i64() + left),
                muted_until: None,
            };
            let _ = self.out.try_send(Out::Text(reply.encode()));
            return;
        }
        self.asked = Some(Instant::now());
        let (relay, out, device) = (self.relay.clone(), self.out.clone(), self.device_id.clone());
        tokio::spawn(async move {
            let reply = crate::slack::ask(&relay, crate::slack::Asker::Device(device)).await;
            let _ = out.send(Out::Text(reply.to_control().encode())).await;
        });
    }

    async fn read_loop(&mut self, stream: &mut Stream, done: &Notify) -> &'static str {
        let mut last = Instant::now();
        let mut tick = tokio::time::interval(PING);
        tick.tick().await;
        loop {
            tokio::select! {
                _ = done.notified() => return "closed",
                _ = tick.tick() => {
                    if last.elapsed() > IDLE {
                        return "idle";
                    }
                    if let Some(why) = self.check_standing().await {
                        return why;
                    }
                }
                m = stream.next() => {
                    let Some(Ok(msg)) = m else { return "gone" };
                    last = Instant::now();
                    let outcome = match msg {
                        Message::Text(t) => match Control::decode(t.as_str()) {
                            Ok(c) => self.control(c).await,
                            Err(_) => Err("malformed"),
                        },
                        Message::Binary(b) => self.binary(b).await,
                        Message::Close(_) => return "closed by app",
                        _ => Ok(()),
                    };
                    if let Err(why) = outcome {
                        tracing::info!(event = "ws_protocol", device = self.device_id.as_str(), why = why);
                        let _ = self.out.send(Out::Close(close::PROTOCOL, why.into())).await;
                        return why;
                    }
                }
            }
        }
    }

    /// The device still exists, and its app is new enough. Otherwise closes the socket.
    async fn check_standing(&mut self) -> Option<&'static str> {
        let (exists, verdict) = {
            let inner = self.relay.lock();
            (
                inner.v2.device(&self.device_id).is_some(),
                inner
                    .v2
                    .min_version
                    .as_ref()
                    .map_or(Verdict::Ok, |m| m.check(&self.version, now_i64())),
            )
        };
        if !exists {
            let _ = self
                .out
                .send(Out::Close(close::REVOKED, "device removed".into()))
                .await;
            return Some("revoked");
        }
        if let Verdict::UpgradeRequired { min } = verdict {
            let msg = Control::UpgradeRequired {
                min_version: min.to_string(),
            };
            let _ = self.out.send(Out::Text(msg.encode())).await;
            let _ = self
                .out
                .send(Out::Close(close::UPGRADE, "upgrade required".into()))
                .await;
            return Some("upgrade_required");
        }
        None
    }

    async fn control(&mut self, msg: Control) -> Result<(), &'static str> {
        match msg {
            Control::HostedOffer(_)
            | Control::HostedToken(_)
            | Control::HostedOwner { .. }
            | Control::HostedRevoke { .. } => {
                crate::hosted::control(&self.relay, self.conn, &self.device_id, msg)
            }
            Control::Status {
                logins,
                slots,
                owner,
                version,
                share,
                renew_failed,
                accounts,
                pool,
            } => {
                self.version = version;
                self.status(logins, slots, owner, share, renew_failed, accounts);
                if pool {
                    let mut inner = self.relay.lock();
                    let new = inner.conns.get_mut(&self.conn).is_some_and(|c| {
                        let new = !c.pool;
                        c.pool = true;
                        new
                    });
                    if new {
                        self.relay.pool_changed.notify_one();
                    }
                }
                Ok(())
            }
            Control::Req {
                id,
                provider,
                path,
                query,
                headers,
                body_len,
                rid,
            } => {
                self.request(id, provider, path, query, headers, body_len, rid)
                    .await
            }
            Control::LogsOffer {} => {
                crate::logs::offer(&self.relay, &self.device_id, &self.out);
                Ok(())
            }
            Control::ErrorReport { event } => {
                self.error_report(event);
                Ok(())
            }
            Control::AskDonors {} => {
                self.ask_donors();
                Ok(())
            }
            Control::Ack { id, bytes } => {
                let ctl = self
                    .running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&id)
                    .cloned();
                if let Some(ctl) = ctl {
                    ctl.ack(bytes);
                }
                Ok(())
            }
            Control::Cancel { id, .. } => {
                let ctl = self
                    .running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&id)
                    .cloned();
                if let Some(ctl) = ctl {
                    ctl.cancel();
                } else if let Some(p) = self.pending.remove(&id) {
                    self.pending_bytes -= p.len;
                } else {
                    // A donor gave up on a job: as res_abort.
                    self.donor_end(id, Piece::Abort);
                }
                Ok(())
            }
            Control::ResHead { id, status, meta } => {
                self.donor_head(id, status, meta);
                Ok(())
            }
            Control::ResEnd { id, .. } => {
                self.donor_end(id, Piece::End);
                Ok(())
            }
            Control::ResAbort { id, reason } => {
                self.donor_end(
                    id,
                    if reason == "stream_truncated" {
                        Piece::Truncated
                    } else {
                        Piece::Abort
                    },
                );
                Ok(())
            }
            _ => Err("unexpected message"),
        }
    }

    // --- The device as a donor ---------------------------------------------------------

    fn status(
        &mut self,
        logins: Vec<Provider>,
        slots: u32,
        owner: serde_json::Value,
        share: bool,
        renew_failed: Vec<Provider>,
        reports: Vec<AccountStatus>,
    ) {
        let t = crate::now();
        let mut guard = self.relay.lock();
        let inner = &mut *guard;
        let Some(device) = inner.v2.device_mut(&self.device_id) else {
            return;
        };
        device.last_seen = Some(provider::py_round(t, 3));
        device.version = Some(self.version.clone());
        let base = device.donor_id.clone().filter(|_| share);
        let Some(conn) = inner.conns.get_mut(&self.conn) else {
            return;
        };
        if conn.replaced {
            return;
        }
        conn.version = self.version.clone();
        let was_sharing = conn.share;
        let mut previous = std::mem::take(&mut conn.donors);
        conn.share = base.is_some();
        let Some(base) = base else {
            for id in previous.keys() {
                if let Some(d) = inner.pool.donor_mut(id) {
                    d.last_seen = 0.0;
                }
            }
            // Legacy clients could report renewal without taking jobs. A consumer-only
            // socket must not erase the renewal report of a sharing socket beside it.
            let standalone = !inner
                .conns
                .values()
                .any(|c| c.device_id == self.device_id && c.share);
            let renew_changed =
                standalone && device.donor_id.is_some() && device.renew_failed != renew_failed;
            let gained = if renew_changed {
                let gained = new_default_failures(&device.renew_failed, &renew_failed);
                device.renew_failed = renew_failed;
                gained
            } else {
                Vec::new()
            };
            if was_sharing {
                device.accounts.clear();
                let dup_changed = crate::donor::reconcile_duplicates(inner, t);
                if !dup_changed.is_empty() {
                    push_donor_views(inner, &dup_changed, t);
                }
                self.relay.notify_all();
            }
            drop(guard);
            self.report_renewal_failures(gained);
            if was_sharing || renew_changed {
                self.relay.mark_dirty();
            }
            return;
        };

        if !was_sharing {
            // The most recent sharing socket takes over the device and all its accounts.
            for (id, c) in &mut inner.conns {
                if *id != self.conn && c.device_id == self.device_id && c.share {
                    c.share = false;
                    c.replaced = true;
                    let _ = c.out.try_send(Out::Close(
                        close::REPLACED,
                        "another app took over sharing".into(),
                    ));
                    for id in std::mem::take(&mut c.donors).keys() {
                        if let Some(d) = inner.pool.donor_mut(id) {
                            d.last_seen = 0.0;
                        }
                    }
                }
            }
        }
        let pool = &mut inner.pool;
        let Some(main) = pool.donor(&base) else {
            return;
        };
        let (shares, name, token_sha) = (
            main.shares.clone(),
            main.name.clone(),
            main.token_sha.clone(),
        );
        let cfg = &pool.cfg;
        let main = pool
            .donors
            .iter_mut()
            .find(|d| d.id == base)
            .expect("just found");
        let mut changed = crate::donor::apply_report(main, cfg, t, logins, slots, owner);
        let default_codex = reports.iter().find(|r| {
            r.key.is_none()
                && r.provider == Provider::Codex
                && shares.contains_key(&Provider::Codex)
        });
        let (usage_changed, mut usage_sampled) = if main.hosted.contains_key(&Provider::Codex) {
            (false, false)
        } else {
            crate::donor::apply_codex_usage(
                main,
                default_codex.and_then(|r| r.codex_usage.as_ref()),
                t,
            )
        };
        changed |= usage_changed;
        if shares.contains_key(&Provider::Antigravity)
            && !main.hosted.contains_key(&Provider::Antigravity)
        {
            if let Some(sample) = reports
                .iter()
                .find(|r| r.key.is_none() && r.provider == Provider::Antigravity)
                .and_then(|r| r.antigravity_usage.as_ref())
            {
                usage_sampled |= main.note_antigravity_usage(sample, t);
                changed |= usage_sampled;
            }
        }
        let mut active = BTreeMap::from([(base.clone(), None)]);
        let mut accounts = Vec::new();
        let mut created = false;
        // The wire decoder caps extra accounts per report. Offline records retain usage.
        for report in reports {
            let Some(cap) = shares.get(&report.provider) else {
                continue;
            };
            let account = SharedAccount {
                key: report.key,
                provider: report.provider,
                folder: report.folder,
                email: report.email,
                renew_failed: report.renew_failed,
            };
            if let Some(key) = &account.key {
                let id = account.donor_id(&base);
                let cap = BTreeMap::from([(account.provider, cap.clone())]);
                let index = match pool.donors.iter().position(|d| d.id == id) {
                    Some(i) => i,
                    None => {
                        let mut donor = Donor::new(&id, &name, &token_sha, t, cap.clone());
                        donor.account_of = Some(base.clone());
                        pool.donors.push(donor);
                        created = true;
                        pool.donors.len() - 1
                    }
                };
                let d = &mut pool.donors[index];
                d.shares = cap;
                let logins = report
                    .available
                    .then_some(account.provider)
                    .into_iter()
                    .collect();
                changed |= crate::donor::apply_report(d, cfg, t, logins, slots, report.owner);
                if !d.hosted.contains_key(&account.provider) {
                    let (usage_changed, sampled) =
                        crate::donor::apply_codex_usage(d, report.codex_usage.as_ref(), t);
                    changed |= usage_changed;
                    usage_sampled |= sampled;
                    if let Some(sample) = &report.antigravity_usage {
                        let sampled = d.note_antigravity_usage(sample, t);
                        changed |= sampled;
                        usage_sampled |= sampled;
                    }
                }
                active.insert(id, Some(key.clone()));
            }
            accounts.push(account);
        }

        let mut gained = new_default_failures(&device.renew_failed, &renew_failed);
        gained.extend(
            accounts
                .iter()
                .filter(|a| {
                    a.key.is_some()
                        && a.renew_failed
                        && !device.accounts.iter().any(|old| {
                            old.key == a.key && old.provider == a.provider && old.renew_failed
                        })
                })
                .map(|a| (a.key.clone(), a.provider)),
        );
        changed |= device.accounts != accounts || device.renew_failed != renew_failed;
        device.accounts = accounts;
        device.renew_failed = renew_failed;

        let active_keys: Vec<(String, Option<String>)> = active
            .iter()
            .map(|(id, k)| (id.clone(), k.clone()))
            .collect();
        if let Some(c) = inner.conns.get_mut(&self.conn) {
            c.donors = active
                .into_iter()
                .map(|(id, account)| {
                    let registration = previous.remove(&id).unwrap_or_else(|| {
                        let registration = Arc::new(Dispatch { account });
                        tokio::spawn(dispatch(
                            self.relay.clone(),
                            self.conn,
                            id.clone(),
                            registration.clone(),
                        ));
                        changed = true;
                        registration
                    });
                    (id, registration)
                })
                .collect();
        }
        for id in previous.keys() {
            if let Some(d) = pool.donor_mut(id) {
                changed |= d.note_logins(Vec::new(), t);
                d.last_seen = 0.0;
            }
        }
        created |= crate::hosted::reconcile(inner, &self.device_id);
        let dup_changed = crate::donor::reconcile_duplicates(inner, t);
        if !dup_changed.is_empty() {
            changed = true;
        }
        let view = inner
            .pool
            .donor(&base)
            .map(|d| d.public(&inner.pool.cfg, t))
            .unwrap_or(serde_json::Value::Null);
        let mut account_views = BTreeMap::new();
        for (id, key) in active_keys {
            if let (Some(key), Some(d)) = (key, inner.pool.donor(&id)) {
                account_views.insert(key, d.public(&inner.pool.cfg, t));
            }
        }
        let other_changed: Vec<String> = dup_changed
            .into_iter()
            .filter(|id| id != &self.device_id)
            .collect();
        if !other_changed.is_empty() {
            push_donor_views(inner, &other_changed, t);
        }
        if created || usage_sampled {
            self.relay.save(inner);
        }
        drop(guard);
        self.report_renewal_failures(gained);
        if changed {
            self.relay.notify_all();
            self.relay.mark_dirty();
        }
        let _ = self.out.try_send(Out::Text(
            Control::DonorView {
                view,
                accounts: account_views,
            }
            .encode(),
        ));
    }

    fn report_renewal_failures(&self, gained: Vec<(Option<String>, Provider)>) {
        if !gained.is_empty() {
            tracing::info!(
                event = "login_not_renewed",
                device = self.device_id.as_str(),
                accounts = gained.len(),
            );
            crate::slack::login_not_renewed_later(
                self.relay.clone(),
                self.device_id.clone(),
                gained,
            );
        }
    }

    fn donor_head(&mut self, id: RequestId, status: u16, meta: provider::Meta) {
        let meta = serde_json::to_value(&meta)
            .ok()
            .and_then(|v| provider::meta_from_json(&v))
            .unwrap_or_default();
        let mut inner = self.relay.lock();
        let inner = &mut *inner;
        let Some(w) = inner.wire.get_mut(&id).filter(|w| w.conn == self.conn) else {
            return;
        };
        if w.started {
            return;
        }
        let (donor_id, job_id) = (w.donor_id.clone(), w.job_id.clone());
        if inner
            .conns
            .get(&self.conn)
            .is_some_and(|c| c.dispatches(&donor_id))
        {
            inner.pool.seen(&donor_id, crate::now());
        }
        if inner.pool.start(&donor_id, &job_id, status, meta) {
            w.started = true;
            if let Some(live) = inner.live.get(&job_id) {
                live.started.notify_one();
            }
        } else {
            // Taken back meanwhile: the donor stops.
            let out = w.out.clone();
            inner.wire.remove(&id);
            send_cancel(out, id, "taken back");
        }
    }

    fn donor_end(&mut self, id: RequestId, end: Piece) {
        let mut inner = self.relay.lock();
        let inner = &mut *inner;
        if inner.wire.get(&id).is_none_or(|w| w.conn != self.conn) {
            return;
        }
        let w = inner.wire.remove(&id).expect("checked above");
        if inner
            .conns
            .get(&self.conn)
            .is_some_and(|c| c.dispatches(&w.donor_id))
        {
            inner.pool.seen(&w.donor_id, crate::now());
        }
        if w.started {
            let _ = w.data.send(end);
        } else if let Some(live) = inner.live.get_mut(&w.job_id) {
            // Ended before a head: as a donor that went away.
            live.lost = true;
            live.started.notify_one();
        }
    }

    fn donor_data(&mut self, id: RequestId, data: Bytes) {
        let mut inner = self.relay.lock();
        let inner = &mut *inner;
        let Some(w) = inner.wire.get_mut(&id).filter(|w| w.conn == self.conn) else {
            return; // late data of a cancelled job
        };
        w.inflight += frame::cost(data.len());
        if !w.started || w.inflight > WINDOW {
            // Data before the head, or past the window: the request ends here.
            tracing::info!(
                event = "ws_window",
                device = self.device_id.as_str(),
                started = w.started
            );
            let w = inner.wire.remove(&id).expect("found above");
            if w.started {
                let _ = w.data.send(Piece::Abort);
            } else if let Some(live) = inner.live.get_mut(&w.job_id) {
                live.lost = true;
                live.started.notify_one();
            }
            send_cancel(w.out, id, "protocol");
            return;
        }
        let _ = w.data.send(Piece::Data(data));
    }

    // --- The device as a consumer ------------------------------------------------------

    #[allow(clippy::too_many_arguments)] // the fields of one wire message
    async fn request(
        &mut self,
        id: RequestId,
        provider: Provider,
        path: String,
        query: String,
        headers: Vec<(String, String)>,
        body_len: u64,
        rid: Option<String>,
    ) -> Result<(), &'static str> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner()).len();
        if self.pending.contains_key(&id)
            || self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&id)
        {
            return Err("duplicate request id");
        }
        let upstream = if query.is_empty() {
            path
        } else {
            format!("{path}?{query}")
        };
        let ctl = Arc::new(ReqCtl::default());
        let reply = WsReply {
            out: self.out.clone(),
            id,
            ctl: ctl.clone(),
            running: self.running.clone(),
        };
        let refusal = if running + self.pending.len() >= MAX_REQUESTS {
            Some((
                429,
                "Too many requests open on this connection",
                "rate_limit_error",
            ))
        } else if self.pending_bytes + body_len > MAX_PENDING_BODY {
            Some((413, "Request too large", "relay_error"))
        } else {
            None
        };
        if let Some((code, message, kind)) = refusal {
            reply.error(code, message, kind).await;
            return Ok(());
        }
        let asm = BodyAssembler::new(id, body_len).map_err(|_| "body too large")?;
        if body_len == 0 {
            self.admit(id, provider, upstream, headers, Bytes::new(), rid);
            return Ok(());
        }
        drop(reply);
        self.pending_bytes += body_len;
        self.pending.insert(
            id,
            Pending {
                asm,
                provider,
                upstream,
                headers,
                len: body_len,
                rid,
            },
        );
        Ok(())
    }

    async fn binary(&mut self, data: Bytes) -> Result<(), &'static str> {
        let (id, _) = frame::decode(&data).map_err(|_| "bad frame")?;
        if let Some(p) = self.pending.get_mut(&id) {
            let body = p.asm.push(&data).map_err(|_| "bad body")?;
            if let Some(body) = body {
                let p = self.pending.remove(&id).expect("found above");
                self.pending_bytes -= p.len;
                self.admit(
                    id,
                    p.provider,
                    p.upstream,
                    p.headers,
                    Bytes::from(body),
                    p.rid,
                );
            }
            return Ok(());
        }
        self.donor_data(id, data.slice(frame::ID_LEN..));
        Ok(())
    }

    fn admit(
        &mut self,
        id: RequestId,
        provider: Provider,
        upstream: String,
        headers: Vec<(String, String)>,
        body: Bytes,
        rid: Option<String>,
    ) {
        let ctl = Arc::new(ReqCtl::default());
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, ctl.clone());
        let reply = WsReply {
            out: self.out.clone(),
            id,
            ctl,
            running: self.running.clone(),
        };
        // None: the device was removed (its socket is closing); Some(None): it does not use
        // the pool.
        let (consumer_id, relay_paused) = {
            let inner = self.relay.lock();
            (
                inner
                    .v2
                    .device(&self.device_id)
                    .map(|d| d.consumer_id.clone()),
                inner.v2.paused,
            )
        };
        let relay = self.relay.clone();
        let ip = self.ip.clone();
        tokio::spawn(async move {
            let Some(consumer_id) = consumer_id else {
                reply
                    .error(
                        401,
                        "This device was removed from the relay.",
                        "authentication_error",
                    )
                    .await;
                return;
            };
            let Some(consumer_id) = consumer_id else {
                reply
                    .error(
                        403,
                        "This device does not use the pool. Ask the admin for an invite that does.",
                        "permission_error",
                    )
                    .await;
                return;
            };
            if relay_paused {
                reply
                    .error(503, "The relay is paused by the admin.", "relay_paused")
                    .await;
                return;
            }
            consumer::admit(
                relay,
                consumer_id,
                ip,
                rid,
                provider,
                upstream,
                headers,
                body,
                reply,
            )
            .await;
        });
    }

    /// The socket closed: its requests are cancelled, its jobs end or move.
    fn cleanup(&mut self) {
        for ctl in self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            ctl.cancel();
        }
        self.pending.clear();
        let mut guard = self.relay.lock();
        let inner = &mut *guard;
        if let Some(c) = inner.conns.remove(&self.conn) {
            for id in c.donors.keys() {
                if let Some(d) = inner.pool.donor_mut(id) {
                    d.last_seen = 0.0;
                }
            }
            let now = crate::now();
            let dup_changed = crate::donor::reconcile_duplicates(inner, now);
            if !dup_changed.is_empty() {
                push_donor_views(inner, &dup_changed, now);
            }
        }
        let mine: Vec<RequestId> = inner
            .wire
            .iter()
            .filter(|(_, w)| w.conn == self.conn)
            .map(|(id, _)| *id)
            .collect();
        for id in mine {
            let w = inner.wire.remove(&id).expect("listed above");
            if w.started {
                // After the first byte nothing can be retried: the stream ends broken.
                let _ = w.data.send(Piece::Lost);
            } else if let Some(live) = inner.live.get_mut(&w.job_id) {
                // Before it: the request goes to another donor (consumer::Flow counts it).
                live.lost = true;
                live.started.notify_one();
            }
        }
        drop(guard);
        self.relay.notify_all();
        self.relay.mark_dirty();
    }
}

fn new_default_failures(
    old: &[Provider],
    reported: &[Provider],
) -> Vec<(Option<String>, Provider)> {
    reported
        .iter()
        .filter(|p| !old.contains(p))
        .map(|p| (None, *p))
        .collect()
}

fn send_cancel(out: Outbox, id: RequestId, reason: &str) {
    let msg = Control::Cancel {
        id,
        reason: reason.into(),
    };
    tokio::spawn(async move {
        let _ = out.send(Out::Text(msg.encode())).await;
    });
}

/// Pushes jobs to a sharing socket while its donor has free slots.
async fn dispatch(relay: Arc<Relay>, conn: u64, donor_id: String, registration: Arc<Dispatch>) {
    loop {
        let changed = relay.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        loop {
            let next = {
                let mut inner = relay.lock();
                let inner = &mut *inner;
                let Some(c) = inner.conns.get(&conn).filter(|c| !c.replaced) else {
                    return;
                };
                if !c
                    .donors
                    .get(&donor_id)
                    .is_some_and(|d| Arc::ptr_eq(d, &registration))
                {
                    return;
                }
                let out = c.out.clone();
                let Some(d) = inner.pool.donor(&donor_id) else {
                    return;
                };
                let t = crate::now();
                if d.active_jobs >= d.slots {
                    None
                } else {
                    inner.pool.next_for(&donor_id, t).and_then(|job_id| {
                        inner.pool.claim(&donor_id, &job_id, t);
                        let job = inner.pool.job(&job_id)?;
                        let live = inner.live.get_mut(&job_id)?;
                        let wid = RequestId::random();
                        live.donor_wire = Some(wid);
                        let msg = Control::Job {
                            id: wid,
                            account: registration.account.clone(),
                            provider: job.provider,
                            path: job.path.clone(),
                            headers: live.headers.clone(),
                            body_len: live.body.len() as u64,
                            rid: protocol::valid_request_id(&job_id).then(|| job_id.clone()),
                        };
                        let body = live.body.clone();
                        inner.wire.insert(
                            wid,
                            WireJob {
                                job_id: job_id.clone(),
                                donor_id: donor_id.clone(),
                                conn,
                                out: out.clone(),
                                data: live.wire.clone(),
                                inflight: 0,
                                started: false,
                            },
                        );
                        Some((out, wid, msg, body))
                    })
                }
            };
            let Some((out, wid, msg, body)) = next else {
                break;
            };
            relay.mark_dirty();
            if out.send(Out::Text(msg.encode())).await.is_err() {
                return;
            }
            for f in frame::frames(wid, &body) {
                if out.send(Out::Binary(Bytes::from(f))).await.is_err() {
                    return;
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(1), changed).await;
    }
}

/// The consumer side passed `bytes` of a v2 donor's answer on: free them on the donor.
pub async fn ack_donor(relay: &Relay, job_id: &str, bytes: u64) {
    let (id, out) = {
        let mut inner = relay.lock();
        let inner = &mut *inner;
        let Some(live) = inner.live.get(job_id) else {
            return;
        };
        let Some(id) = live.donor_wire else { return };
        let Some(w) = inner.wire.get_mut(&id) else {
            return;
        };
        // Failover replaces the queue. Only credit the wire for this live attempt.
        if w.job_id != job_id || !w.data.same_channel(&live.wire) {
            return;
        }
        w.inflight = w.inflight.saturating_sub(bytes);
        (id, w.out.clone())
    };
    let msg = Control::Ack {
        id,
        bytes: bytes.clamp(1, WINDOW),
    };
    let _ = out.send(Out::Text(msg.encode())).await;
}

/// The request is over or moves on (with the lock held): if its donor is still sending,
/// tell it to stop.
pub fn drop_wire(inner: &mut Inner, job_id: &str, reason: &str) {
    if let Some(live) = inner.live.get_mut(job_id) {
        live.direct.take();
    }
    let Some(wid) = inner.live.get_mut(job_id).and_then(|l| l.donor_wire.take()) else {
        return;
    };
    if let Some(w) = inner.wire.remove(&wid) {
        send_cancel(w.out, wid, reason);
    }
}

/// Closes every socket of a device (with the lock held).
pub fn close_device(inner: &mut Inner, device_id: &str, code: u16, reason: &str) {
    for c in inner
        .conns
        .values_mut()
        .filter(|c| c.device_id == device_id)
    {
        c.share = false;
        c.replaced = true;
        c.donors.clear();
        let _ = c.out.try_send(Out::Close(code, reason.into()));
    }
}

/// How often the `pool` summary is rebuilt; apps get it only when it changed.
const POOL_EVERY: Duration = Duration::from_secs(5);

/// Halve all board lists together. When even the empty board is too large,
/// omit it. The next pass then trims donor names, preserving the totals.
fn reduce_board(board: &mut serde_json::Value) {
    let mut reduced = false;
    for key in [
        "sessions",
        "recent",
        "inflight",
        "people",
        "consumers",
        "donors",
    ] {
        if let Some(rows) = board.get_mut(key).and_then(serde_json::Value::as_array_mut) {
            reduced |= !rows.is_empty();
            rows.truncate(rows.len() / 2);
        }
    }
    if !reduced {
        *board = serde_json::Value::Null;
    }
}

/// Each pass shares one board across all remaining recipients. Move it into
/// the wire type just for serialization so even a large board is never cloned.
fn encode_pool(
    mut board: serde_json::Value,
    mut pending: Vec<(u64, Control)>,
) -> Vec<(u64, String)> {
    let mut sends = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        pending.retain_mut(|(id, msg)| {
            if let Control::Pool { view: Some(v) } = msg {
                v.board = board.take();
            }
            let text = msg.encode();
            if let Control::Pool { view: Some(v) } = msg {
                board = v.board.take();
                if text.len() > protocol::messages::MAX_CONTROL {
                    if board.is_null() {
                        if v.agents.iter().all(|a| a.donors.is_empty()) {
                            return false; // Nothing else can be removed. Never send over the cap.
                        }
                        for a in &mut v.agents {
                            a.donors.truncate(a.donors.len() / 2);
                        }
                    }
                    return true;
                }
            }
            sends.push((*id, text));
            false
        });
        if !pending.is_empty() && !board.is_null() {
            reduce_board(&mut board);
        }
    }
    sends
}

fn push_pool(relay: &Relay) {
    let (enabled, donors, board, recipients) = {
        let inner = relay.lock();
        let enabled = inner.v2.pool_view;
        let t = crate::now();
        let recipients: Vec<_> = inner
            .conns
            .iter()
            .filter(|(_, c)| c.pool && !c.replaced)
            .filter_map(|(&id, c)| {
                let device = inner.v2.device(&c.device_id)?;
                Some((
                    id,
                    enabled.then(|| crate::devices::pool_recipient(&inner, device, t)),
                ))
            })
            .collect();
        if recipients.is_empty() {
            return;
        }
        let (donors, board) = if enabled {
            (
                crate::devices::pool_donors(&inner, t),
                crate::devices::pool_board(&inner, t),
            )
        } else {
            Default::default()
        };
        (enabled, donors, board, recipients)
    };
    let pending = recipients
        .into_iter()
        .map(|(id, recipient)| {
            let view = recipient.map(|r| crate::devices::pool_view(&donors, r));
            (id, Control::Pool { view })
        })
        .collect();
    let sends = encode_pool(board, pending);
    let mut inner = relay.lock();
    if enabled != inner.v2.pool_view {
        return;
    }
    let inner = &mut *inner;
    for (id, text) in sends {
        // Connection numbers are never reused. Recheck subscription and permission
        // after encoding, before queuing anything on a potentially replaced socket.
        let Some(c) = inner.conns.get_mut(&id) else {
            continue;
        };
        if !c.pool
            || c.replaced
            || inner.v2.device(&c.device_id).is_none()
            || c.pool_sent.as_deref() == Some(text.as_str())
        {
            continue;
        }
        if c.out.try_send(Out::Text(text.clone())).is_ok() {
            c.pool_sent = Some(text);
        }
    }
}

/// A single producer keeps snapshots ordered even when subscriptions and the timer coincide.
pub async fn pool_pusher(relay: Arc<Relay>) {
    let mut tick = tokio::time::interval(POOL_EVERY);
    loop {
        tokio::select! {
            _ = tick.tick() => {},
            _ = relay.pool_changed.notified() => {},
        }
        push_pool(&relay);
    }
}

/// The `welcome` for a device: its person, roles, the admin's shares and the policy.
fn welcome_for(
    inner: &Inner,
    device: &crate::devices::AppDevice,
    warning: Option<String>,
) -> Control {
    let shares = device
        .donor_id
        .as_deref()
        .and_then(|d| inner.pool.donor(d))
        .map(|d| crate::devices::shares_json(&d.shares))
        .unwrap_or(serde_json::Value::Null);
    Control::Welcome {
        hosted_access: inner.hosted.access.clone(),
        person: device
            .person
            .chars()
            .take(protocol::messages::MAX_SHORT)
            .collect(),
        roles: device.roles(),
        shares,
        policy: inner.pool.cfg.policy_view(),
        warning,
        errors: crate::obs::enabled(),
        alerts: Some(crate::slack::alerts_for(inner, device, crate::now())),
        providers: Provider::ALL
            .iter()
            .map(|p| p.as_str().to_string())
            .collect(),
    }
}

/// The admin changed a device's shares (with the lock held): its open sockets get a fresh
/// `welcome`, so the app's sliders stop at the new mark at once. The app takes a `welcome`
/// after the first one as an update.
pub fn rewelcome(inner: &mut Inner, device_id: &str) {
    let Some(device) = inner.v2.device(device_id).cloned() else {
        return;
    };
    let t = now_i64();
    for c in inner.conns.values().filter(|c| c.device_id == device_id) {
        let warning = match inner
            .v2
            .min_version
            .as_ref()
            .map_or(Verdict::Ok, |m| m.check(&c.version, t))
        {
            Verdict::Warn { min, deadline } => Some(upgrade_text(&min, deadline)),
            Verdict::UpgradeRequired { .. } => continue,
            Verdict::Ok => None,
        };
        let msg = welcome_for(inner, &device, warning);
        let _ = c.out.try_send(Out::Text(msg.encode()));
    }
}

/// A device's roles changed (with the lock held): a socket of a device without a donor stops
/// taking jobs.
pub fn refresh_roles(inner: &mut Inner, device_id: &str) {
    let shares = inner
        .v2
        .device(device_id)
        .is_some_and(|d| d.donor_id.is_some());
    if !shares {
        for c in inner
            .conns
            .values_mut()
            .filter(|c| c.device_id == device_id)
        {
            c.share = false;
            c.donors.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::messages::{PoolAgent, PoolDonor, PoolView, MAX_CONTROL};

    #[test]
    fn shared_board_reductions_keep_each_recipients_largest_fitting_view() {
        let board = json!({"recent": vec!["x".repeat(1000); 100]});
        let small = Control::Pool {
            view: Some(PoolView::default()),
        };
        let mut agent = PoolAgent {
            agent: "codex".into(),
            donors: vec![
                PoolDonor {
                    name: "x".repeat(100),
                    state: "ready".into(),
                    ..Default::default()
                };
                100
            ],
            ..Default::default()
        };
        agent.pool.week.left = 42.0;
        let large = Control::Pool {
            view: Some(PoolView {
                agents: vec![agent],
                ..Default::default()
            }),
        };
        let sends = encode_pool(board, vec![(1, large), (2, small)]);
        assert_eq!(sends.len(), 2);
        for (id, text) in sends {
            assert!(text.len() <= MAX_CONTROL);
            let Control::Pool { view: Some(v) } = Control::decode(&text).unwrap() else {
                panic!()
            };
            let rows = v.board["recent"].as_array().unwrap().len();
            if id == 1 {
                assert_eq!(rows, 25);
                assert_eq!(v.agents[0].pool.week.left, 42.0);
            } else {
                assert_eq!(rows, 50);
            }
        }
    }
}
