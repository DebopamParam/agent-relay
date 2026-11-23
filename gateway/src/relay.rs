//! The gateway's shared state: `Relay` in server.py. One `policy::Pool` behind one lock, plus
//! what the pool leaves to the gateway: request bodies and result streams, recent events,
//! totals, the nonce cache, admin logins, failed attempts, the state file and the event bus.
//!
//! The lock is a plain mutex and is never held across an `.await`. `changed` plays the part of
//! server.py's `Condition.notify_all()` (long polls wait on it), and `dirty` of `state_dirty`.

use crate::store;
use bytes::Bytes;
use policy::{AdminSessions, Attempts, Config, Pool};
use protocol::v1::NonceCache;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{broadcast, mpsc, Notify};

/// One piece of a donor's answer, as it travels from `/donor/result` to the consumer.
#[derive(Debug)]
pub enum Piece {
    Data(Bytes),
    /// The donor's last part arrived (server.py puts `None`).
    End,
    /// The provider stream broke (server.py puts `False`).
    Abort,
}

/// Queue depth per attempt, as server.py's `Queue(maxsize=256)`.
pub const CHUNK_QUEUE: usize = 256;

/// What the gateway keeps for a request beside the pool's `Job`: the checked headers and body
/// the donor receives, and where the donor's result parts go.
pub struct Live {
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// Woken when the donor's first result part arrives (or a v2 donor's socket drops).
    pub started: Arc<Notify>,
    /// The current attempt's queue for a v1 donor. A failover makes a new one, so late parts
    /// of an earlier attempt cannot reach the consumer.
    pub chunks: mpsc::Sender<Piece>,
    /// The same for a v2 donor. Unbounded here because the window bounds it: a donor never
    /// has more than `protocol::WINDOW` of a request unacknowledged, or the request ends.
    pub wire: mpsc::UnboundedSender<Piece>,
    /// The v2 request id this attempt has on its donor's socket.
    pub donor_wire: Option<protocol::RequestId>,
    /// The v2 donor's socket dropped before the first byte: route the request again.
    pub lost: bool,
    pub next_part: i64,
}

/// The receiving ends of an attempt's queues (v1, v2).
pub type Queues = (mpsc::Receiver<Piece>, mpsc::UnboundedReceiver<Piece>);

impl Live {
    pub fn new(headers: Vec<(String, String)>, body: Bytes) -> (Live, Queues) {
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let (wtx, wrx) = mpsc::unbounded_channel();
        let live = Live {
            headers,
            body,
            started: Arc::new(Notify::new()),
            chunks: tx,
            wire: wtx,
            donor_wire: None,
            lost: false,
            next_part: 0,
        };
        (live, (rx, wrx))
    }

    /// `Job.reset()`: fresh queues for the next attempt.
    pub fn reset(&mut self) -> Queues {
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let (wtx, wrx) = mpsc::unbounded_channel();
        self.chunks = tx;
        self.wire = wtx;
        self.lost = false;
        self.next_part = 0;
        (rx, wrx)
    }
}

/// Everything behind the lock.
pub struct Inner {
    pub pool: Pool,
    pub live: HashMap<String, Live>,
    /// Request events that ended (done or failed), newest first, at most 30.
    pub recent: VecDeque<Value>,
    /// First-byte times of the last 200 requests, in milliseconds.
    pub first_bytes: VecDeque<i64>,
    pub totals: Map<String, Value>,
    pub nonces: NonceCache,
    pub admin: AdminSessions,
    pub attempts: Attempts,
    /// v2 devices, invites and the minimum version (saved).
    pub v2: crate::devices::V2,
    /// Open v2 sockets, by connection number.
    pub conns: HashMap<u64, crate::ws::Conn>,
    /// Requests sent to v2 donors, by their id on the donor's socket.
    pub wire: HashMap<protocol::RequestId, crate::ws::WireJob>,
    pub next_conn: u64,
    /// Requests and tokens over time, and models seen (`usage.json`).
    pub usage: crate::usage::Book,
    /// Log uploads from devices, and the tokens out for them.
    pub logs: crate::logs::Uploads,
}

/// A message on the event bus: the SSE event name and its JSON text.
pub type BusMessage = (&'static str, Arc<String>);

pub struct Relay {
    inner: Mutex<Inner>,
    /// `notify_all()`: something a waiting long poll may want changed.
    pub changed: Notify,
    /// `state_dirty`: push a state snapshot to the dashboards soon.
    pub dirty: Notify,
    pub bus: broadcast::Sender<BusMessage>,
    pub state_path: PathBuf,
    pub public_url: String,
    pub started_at: f64,
    pub admin_token: String,
    /// `gateway/web`.
    pub web: PathBuf,
}

/// Subscribers' queue depth, as server.py's `Queue(maxsize=500)`.
const BUS_DEPTH: usize = 500;

impl Relay {
    pub fn new(
        cfg: Config,
        saved: store::Saved,
        state_path: PathBuf,
        public_url: String,
        admin_token: String,
        web: PathBuf,
    ) -> Relay {
        let mut cfg = cfg;
        // Allowlists the admin set in the dashboard win over RELAY_*_MODELS.
        for (p, names) in &saved.v2.models {
            if let Ok(list) = policy::ModelAllowlist::parse(&names.join(",")) {
                cfg.models.insert(*p, list);
            }
        }
        let usage = crate::usage::Book::load(&crate::usage::path_beside(&state_path), crate::now());
        let mut pool = Pool::new(cfg);
        pool.donors = saved.donors;
        pool.consumers = saved.consumers;
        let mut totals = Map::new();
        for key in [
            "requests",
            "failed",
            "input_tokens",
            "cached_tokens",
            "output_tokens",
        ] {
            totals.insert(key.into(), json!(0));
        }
        totals.extend(saved.totals);
        let (bus, _) = broadcast::channel(BUS_DEPTH);
        Relay {
            inner: Mutex::new(Inner {
                pool,
                live: HashMap::new(),
                recent: VecDeque::new(),
                first_bytes: VecDeque::new(),
                totals,
                nonces: NonceCache::new(),
                admin: AdminSessions::new(),
                attempts: Attempts::new(),
                v2: saved.v2,
                conns: HashMap::new(),
                wire: HashMap::new(),
                next_conn: 0,
                usage,
                logs: crate::logs::Uploads::load(
                    state_path
                        .parent()
                        .map_or_else(|| PathBuf::from("logs"), |p| p.join("logs")),
                ),
            }),
            changed: Notify::new(),
            dirty: Notify::new(),
            bus,
            state_path,
            public_url,
            started_at: crate::now(),
            admin_token,
            web,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn notify_all(&self) {
        self.changed.notify_waiters();
    }

    pub fn mark_dirty(&self) {
        self.dirty.notify_one();
    }

    /// `Relay.save()`, called with the lock held so writes land in order.
    pub fn save(&self, inner: &Inner) {
        let bytes = store::encode(
            &inner.pool.donors,
            &inner.pool.consumers,
            &inner.totals,
            &inner.v2,
        );
        if let Err(e) = store::write(&self.state_path, &bytes) {
            tracing::info!(event = "save_failed", error = %e.kind());
            crate::obs::capture("state file not saved", None, &[("kind", "save_failed")]);
        }
    }

    pub fn publish(&self, kind: &'static str, data: &Value) {
        if self.bus.receiver_count() > 0 {
            let _ = self.bus.send((kind, Arc::new(data.to_string())));
        }
    }

    /// `/api/state` (see docs/API.md, Snapshot).
    pub fn snapshot(&self) -> Value {
        let t = crate::now();
        let release = crate::releases::Release::load(&crate::releases::dir(self));
        let inner = self.lock();
        let pool = &inner.pool;
        let mut fb: Vec<i64> = inner.first_bytes.iter().copied().collect();
        fb.sort_unstable();
        let mut sessions: Vec<&policy::Session> = pool.sessions.values().collect();
        sessions.sort_by(|a, b| b.last_at.total_cmp(&a.last_at));
        let mut totals = inner.totals.clone();
        totals.insert(
            "first_byte_ms_p50".into(),
            fb.get(fb.len() / 2).map_or(Value::Null, |v| json!(v)),
        );
        let mut v2 = crate::devices::snapshot(&inner, t);
        v2["release"] = release.map_or(Value::Null, |r| r.summary());
        v2["logs"] = inner.logs.public();
        v2["errors"] = json!(crate::obs::enabled());
        let providers: Map<String, Value> = provider::Provider::ALL
            .iter()
            .map(|p| (p.as_str().into(), json!(p.name())))
            .collect();
        json!({
            "gateway": {"name": "Agent Relay", "started_at": self.started_at,
                        "max_donors": pool.cfg.max_donors, "public_url": self.public_url,
                        "providers": providers, "policy": pool.cfg.policy_view(),
                        "queued": pool.waiting.len()},
            "donors": pool.donors.iter().map(|d| d.public(&pool.cfg, t)).collect::<Vec<_>>(),
            "consumers": pool.consumers.iter().map(|c| c.public(t)).collect::<Vec<_>>(),
            "sessions": sessions.iter().take(200).map(|s| s.public()).collect::<Vec<_>>(),
            "recent": inner.recent.iter().collect::<Vec<_>>(),
            "totals": totals,
            "v2": v2,
        })
    }

    /// `Relay.flag()`: a sign of misuse on a consumer. Logged by kind only.
    pub fn flag(&self, consumer_id: &str, kind: &str, detail: &str) {
        {
            let mut inner = self.lock();
            if let Some(c) = inner.pool.consumer_mut(consumer_id) {
                c.flag(crate::now(), kind, detail);
            }
        }
        tracing::info!(event = "consumer_flag", consumer = consumer_id, kind = kind);
        self.mark_dirty();
    }

    /// The donor whose key this `Authorization` header carries (`Relay.authenticate`). Every
    /// donor's hash is compared, in constant time.
    pub fn donor_by_key(&self, header: &str) -> Option<String> {
        let token = header.strip_prefix("Bearer ")?;
        if !token.starts_with("dnr_") {
            return None;
        }
        let sha = policy::request::digest(token);
        let inner = self.lock();
        let mut found = None;
        for d in &inner.pool.donors {
            if policy::access::ct_eq(d.token_sha.as_bytes(), sha.as_bytes()) && found.is_none() {
                found = Some(d.id.clone());
            }
        }
        found
    }
}

/// `new_id`: a prefix and six random hex digits.
pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", protocol::token_hex(3))
}
