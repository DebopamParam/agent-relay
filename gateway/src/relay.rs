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
    /// Woken when the donor's first result part arrives.
    pub started: Arc<Notify>,
    /// The current attempt's queue. A failover makes a new one, so late parts of an earlier
    /// attempt cannot reach the consumer.
    pub chunks: mpsc::Sender<Piece>,
    pub next_part: i64,
}

impl Live {
    pub fn new(headers: Vec<(String, String)>, body: Bytes) -> (Live, mpsc::Receiver<Piece>) {
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let live = Live {
            headers,
            body,
            started: Arc::new(Notify::new()),
            chunks: tx,
            next_part: 0,
        };
        (live, rx)
    }

    /// `Job.reset()`: a fresh queue for the next attempt.
    pub fn reset(&mut self) -> mpsc::Receiver<Piece> {
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        self.chunks = tx;
        self.next_part = 0;
        rx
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
        let bytes = store::encode(&inner.pool.donors, &inner.pool.consumers, &inner.totals);
        if let Err(e) = store::write(&self.state_path, &bytes) {
            tracing::info!(event = "save_failed", error = %e.kind());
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
