//! One circle per app home. The file lock spans the lifetime of the only admission
//! authority. A separate key directory also isolates the macOS Keychain account.
mod admin;
mod admission;
mod control;
mod mesh;
mod request;
mod service;
#[cfg(test)]
mod tests;

pub use service::{
    active_circle_id, circle_paths, command, configured, detect_mode, device, leave, leave_circle,
    list_circles, new_circle_id, probe_external, probe_external_in, start, start_circle,
    stop_all_external, stop_external_in, summary, summary_in, valid_circle, External, Mode,
    Service, Shutdown,
};

use crate::config::{self, Paths};
use crate::donor::{Donor, Logins, Settings};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use provider::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};
use tokio::time::timeout;

const ALPN: &[u8] = b"agent-relay/circle/1";
const FRIENDS: usize = 10;
const IO: Duration = Duration::from_secs(15);
type Result<T> = std::result::Result<T, String>;
fn now() -> u64 {
    config::now() as u64
}
fn failed<E>(_: E) -> String {
    "Circle connection interrupted".into()
}
const STOPPED: &str = "This circle was stopped";

/// Why a connection was closed on purpose. Apps from before v0.2.6 send only 0 and 1, and 1
/// for both a removed friend and a second connection, so it means nothing for sure.
mod code {
    pub const OFFLINE: u32 = 0;
    /// The other side does not have this device as a friend, or just removed it.
    pub const REVOKED: u32 = 2;
    /// A second connection between the same two devices.
    pub const DUPLICATE: u32 = 3;
}

fn storage<E>(_: E) -> String {
    "Cannot read or save private circle state".into()
}

#[derive(Clone, Serialize, Deserialize)]
struct Peer {
    addr: EndpointAddr,
    phrase: String,
    label: String,
    approved: bool,
    may_consume: bool,
    may_receive_prompts: bool,
    limits: Limits,
    #[serde(default)]
    custom_limits: bool,
    /// The name this friend chose for themselves. Shown until the person here gives them one.
    #[serde(
        default,
        deserialize_with = "admin::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    remote_name: Option<String>,
    /// This friend's device said it no longer has this one. It is not called again until it
    /// calls, or the two pair again.
    #[serde(default, deserialize_with = "admin::lenient")]
    revoked_by_remote: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Limits {
    five_hours: u64,
    week: u64,
    #[serde(default)]
    slots: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            five_hours: 500_000,
            week: 2_000_000,
            slots: 0,
        }
    }
}

fn default_stop_at() -> f64 {
    85.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AccountShare {
    pub provider: Provider,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default = "default_stop_at")]
    pub stop_at_5h: f64,
    #[serde(default = "default_stop_at")]
    pub stop_at_week: f64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    name: String,
    circle: String,
    id: EndpointId,
    peers: BTreeMap<EndpointId, Peer>,
    limits: Limits,
    providers: Vec<Provider>,
    #[serde(default)]
    accounts: BTreeMap<String, AccountShare>,
    ledger: admission::Ledger,
    #[serde(default)]
    paused: bool,
    /// Counts every write, usage included.
    #[serde(default)]
    revision: u64,
    /// Counts only what a person can edit, so that a friend's request never looks like someone
    /// else's edit. This is the `revision` of the view.
    #[serde(default)]
    settings_revision: u64,
    /// "created" or "invited"; None for a circle from before v0.2.6.
    #[serde(default, deserialize_with = "admin::lenient")]
    joined_via: Option<String>,
    #[serde(default, deserialize_with = "admin::lenient")]
    created_at: Option<u64>,
    /// The name this person chose for approved friends to see. Empty: none.
    #[serde(default, deserialize_with = "admin::lenient")]
    my_name: String,
    // Damaged admin data must never make the circle unreadable, and is never trusted: who the
    // admins are is worked out from the signatures every time (`Record::standing`).
    #[serde(default, deserialize_with = "admin::lenient")]
    governance: admin::Governance,
    /// In a circle whose ID names no founder: the key the person chose to trust.
    #[serde(default, deserialize_with = "admin::lenient")]
    admin_pin: Option<EndpointId>,
    #[serde(default, deserialize_with = "admin::lenient")]
    admin_conflict: bool,
    /// The last policy the person has seen.
    #[serde(default, deserialize_with = "admin::lenient")]
    policy_ack: admin::GovVersion,
}

/// What a new circle starts from.
#[derive(Default)]
struct Init {
    name: String,
    /// The circle of an invitation. None: this device founds it, and the ID commits to its key.
    circle: Option<String>,
    my_name: String,
    governance: admin::Governance,
}

impl Record {
    pub(super) fn account_cfg(&self, id: &str, p: Provider, primary: bool) -> AccountShare {
        if let Some(cfg) = self.accounts.get(id) {
            return cfg.clone();
        }
        AccountShare {
            provider: p,
            enabled: primary && self.providers.contains(&p),
            paused: false,
            stop_at_5h: default_stop_at(),
            stop_at_week: default_stop_at(),
        }
    }

    pub(super) fn sync_providers_from_accounts(&mut self) {
        let mut enabled = Vec::new();
        for p in Provider::ALL {
            let has_explicit = self.accounts.values().any(|a| a.provider == p && a.enabled);
            let implicit_primary =
                !self.accounts.contains_key(p.as_str()) && self.providers.contains(&p);
            if has_explicit || implicit_primary {
                enabled.push(p);
            }
        }
        self.providers = enabled;
    }

    pub(super) fn sync_primary_accounts_from_providers(&mut self) {
        for p in Provider::ALL {
            let enabled = self.providers.contains(&p);
            let id = p.as_str();
            if let Some(cfg) = self.accounts.get_mut(id) {
                cfg.enabled = enabled;
            } else if enabled {
                self.accounts.insert(
                    id.into(),
                    AccountShare {
                        provider: p,
                        enabled: true,
                        paused: false,
                        stop_at_5h: default_stop_at(),
                        stop_at_week: default_stop_at(),
                    },
                );
            }
            if !enabled {
                for cfg in self.accounts.values_mut() {
                    if cfg.provider == p {
                        cfg.enabled = false;
                    }
                }
            }
        }
    }
}

#[derive(Clone, Serialize)]
pub(super) struct ActiveRequest {
    pub id: String,
    pub peer: EndpointId,
    pub peer_label: String,
    pub provider: Provider,
    pub account_id: String,
    pub account_label: String,
    pub started_at: u64,
}

#[derive(Clone, Serialize)]
pub(super) struct ActivityEvent {
    pub id: String,
    pub peer: EndpointId,
    pub peer_label: String,
    pub provider: Provider,
    pub account_id: String,
    pub account_label: String,
    pub at: u64,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tokens: u64,
    pub status: String,
}

pub(super) struct ExtraAccount {
    pub donor: Arc<Donor>,
    pub folder: crate::login_finder::Folder,
    pub _tasks: tokio::task::JoinSet<()>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct AccountClaim {
    pub provider: Provider,
    pub tag: String,
    pub since: u64,
    pub healthy: bool,
}

/// Circle-scoped privacy-preserving digest of an account identity so peers can arbitrate
/// duplicate shared accounts without ever sending raw email addresses over the wire.
pub(super) fn account_tag(
    circle_secret: &str,
    provider: Provider,
    identity: &crate::donor::Identity,
) -> Option<String> {
    use sha2::{Digest as _, Sha256};
    let key = identity.canonical_key()?;
    let mut hash = Sha256::new();
    hash.update(b"agent-relay/circle/1/account\0");
    hash.update(circle_secret.as_bytes());
    hash.update(b"\0");
    hash.update(provider.as_str().as_bytes());
    hash.update(b"\0");
    hash.update(key.as_bytes());
    Some(crate::keychain::hex(&hash.finalize()[..16]))
}

struct Live {
    conn: Connection,
    offers: Vec<Provider>,
    claims: Vec<AccountClaim>,
    at: Instant,
    remote_approved: bool,
    /// Cancel what the friend is running here, and what runs there for this device. Each
    /// changes when the matching permission is withdrawn.
    serving: watch::Sender<u64>,
    using: watch::Sender<u64>,
}

impl Live {
    fn fresh(&self) -> bool {
        self.at.elapsed() < IO && self.conn.close_reason().is_none()
    }
}

#[derive(Default)]
struct Runtime {
    live: HashMap<EndpointId, Live>,
    logins: Vec<Provider>,
    ready_accounts: Vec<String>,
    candidates: Vec<crate::login_finder::Candidate>,
    sharing_since: HashMap<String, u64>,
    invitations: HashMap<String, u64>,
    /// Used invites, by the key that used them, until they expire: the same device may try
    /// again when its first attempt was cut off half way.
    spent: HashMap<String, (EndpointId, u64)>,
    exchange: HashMap<EndpointId, admin::Exchange>,
    claims: admin::Claims,
    /// The last address this device could be reached at.
    address: Option<EndpointAddr>,
    active: HashMap<EndpointId, u32>,
    active_by_account: HashMap<String, u32>,
    in_flight: Vec<ActiveRequest>,
    recent_activity: VecDeque<ActivityEvent>,
    routes: request::Routes,
}

struct State {
    record: Record,
    /// `record.standing()`, worked out again whenever what it depends on changes.
    standing: admin::Standing,
    runtime: Runtime,
}

pub(crate) struct Node {
    endpoint: Endpoint,
    base: Paths,
    donor: Arc<Donor>,
    extra_donors: Mutex<HashMap<String, ExtraAccount>>,
    circle_dir: std::path::PathBuf,
    state: Mutex<State>,
    uploads: Semaphore,
    started: Instant,
    loopback: bool,
    /// Set under the state lock when the circle stops. Nothing is written after it, so the
    /// next owner of the lock file never meets a late write from this one.
    closed: AtomicBool,
    cancel: watch::Sender<bool>,
    /// A new circle has not taken over `<base>/circle/ledger.json` yet.
    absorb: AtomicBool,
    circle_lock: Mutex<Option<std::fs::File>>,
}

impl Node {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Every change to the state is made whole before it is stored, so a panic elsewhere
        // leaves nothing half done, and `Drop` code must be able to run after one.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends when the circle stops.
    pub(super) async fn cancelled(&self) {
        let _ = self.cancel.subscribe().wait_for(|stopped| *stopped).await;
    }

    /// Refuses all further writes and ends every request and connection. Does not wait.
    fn fence(&self) {
        let st = self.lock();
        self.closed.store(true, SeqCst);
        for live in st.runtime.live.values() {
            live.conn.close(code::OFFLINE.into(), b"offline");
        }
        drop(st);
        self.cancel.send_replace(true);
        self.stop_extra();
    }

    fn release(&self) {
        self.circle_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Stops the circle for good and gives up its lock, whoever still holds this node.
    async fn shutdown(&self) {
        self.fence();
        let _ = timeout(Duration::from_secs(3), self.endpoint.close()).await;
        self.release();
    }

    pub(super) fn donor_for(&self, account_id: &str) -> Option<Arc<Donor>> {
        if Provider::parse(account_id).is_some() {
            return Some(self.donor.clone());
        }
        self.extra_donors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account_id)
            .map(|e| e.donor.clone())
    }

    pub(super) fn stop_extra(&self) {
        self.extra_donors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn account_label(&self, st: &State, account_id: &str, p: Provider) -> String {
        if let Some(c) = st.runtime.candidates.iter().find(|c| c.id() == account_id) {
            if let Some(email) = c.identity.email.as_deref().filter(|s| !s.is_empty()) {
                return email.to_string();
            }
            let folder = c.folder.label();
            if !folder.is_empty() {
                return format!("{} ({folder})", p.name());
            }
        }
        p.name().to_string()
    }

    // Commit to disk before granting permission, spending budget or acknowledging a change.
    fn update<T>(
        &self,
        state: &mut State,
        change: impl FnOnce(&mut Record) -> Result<T>,
    ) -> Result<T> {
        if self.closed.load(SeqCst) {
            return Err(STOPPED.into());
        }
        let mut next = state.record.clone();
        let result = change(&mut next)?;
        next.revision = next.revision.saturating_add(1);
        let file = self.circle_dir.join("circle.json");
        if self.absorb.load(SeqCst) {
            // The spending of a circle that was left counts in this one. Its file goes only
            // once this circle's is safely written.
            let shared = admission::Shared::open(&self.base)?;
            if let Some(old) = shared.read()? {
                next.ledger.merge(old);
                next.ledger.prune();
            }
            config::write_json(&file, &next).map_err(storage)?;
            self.absorb.store(false, SeqCst);
            shared.remove();
        } else {
            config::write_json(&file, &next).map_err(storage)?;
        }
        let same = next.governance == state.record.governance
            && next.admin_pin == state.record.admin_pin
            && next.peers.len() == state.record.peers.len();
        state.record = next;
        if !same {
            state.standing = state.record.standing();
        }
        Ok(result)
    }

    /// [`Node::update`] for what a person edits: open forms elsewhere learn they are stale.
    fn update_settings<T>(
        &self,
        state: &mut State,
        change: impl FnOnce(&mut Record) -> Result<T>,
    ) -> Result<T> {
        self.update(state, |r| {
            r.settings_revision = r.settings_revision.saturating_add(1);
            change(r)
        })
    }

    async fn open_in(
        base: &Paths,
        circle_paths: &Paths,
        init: Option<Init>,
        logins: Logins,
        loopback: bool,
    ) -> Result<Arc<Self>> {
        if config::active_gateway_id(base).is_some() {
            let active = config::read_json::<crate::engine::AppFile>(&base.home.join("app.json"))
                .map(|f| f.active_connection)
                .unwrap_or_default();
            if matches!(
                active,
                crate::engine::ActiveConnection::Gateway | crate::engine::ActiveConnection::Auto
            ) {
                return Err(
                    "Pause or switch away from your Team Gateway first (`relay use circle` or in Connections). Do not share one login from two pools."
                        .into(),
                );
            }
        }
        let keys = Paths {
            home: circle_paths.home.join("circle"),
        };
        config::make_dir(&keys.home).map_err(storage)?;
        let lock = std::fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(keys.home.join("lock"))
            .map_err(storage)?;
        // Another process may look at the lock for a moment to see whether a circle runs.
        for left in (0..10).rev() {
            if lock.try_lock().is_ok() {
                break;
            }
            if left == 0 {
                return Err("This circle is already running".into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let file = circle_paths.home.join("circle.json");
        let stored = if loopback {
            config::load_key(&keys.key())
        } else {
            config::device_key(&keys)?
        };
        let key = match stored {
            Some(k) => k,
            None if !file.exists() => {
                let k = protocol::DeviceKey::generate();
                if loopback {
                    config::save_key(&keys.key(), &k).map_err(storage)?;
                } else {
                    config::store_device_key(&keys, &k).map_err(storage)?;
                }
                k
            }
            None => return Err("Circle identity is missing".into()),
        };
        let secret = SecretKey::from_bytes(&key.secret_bytes());
        let absorb = !file.try_exists().map_err(storage)?;
        let mut record: Record = if !absorb {
            config::read_json(&file).ok_or_else(|| storage(()))?
        } else {
            let init = init.ok_or("Create or join a circle first")?;
            // The rolling windows and 429 benches of a circle that was left carry over, so that
            // leaving and starting again gets around neither. A damaged file stops this here;
            // the file itself stays until the first write (`Node::update`).
            admission::Shared::open(base)?.read()?;
            let founder = init.circle.is_none();
            let circle = init
                .circle
                .unwrap_or_else(|| admin::new_circle(&secret.public()));
            let governance = if founder {
                admin::found(&secret, &circle, &init.my_name)?
            } else {
                init.governance
            };
            Record {
                name: init.name,
                circle,
                id: secret.public(),
                peers: BTreeMap::new(),
                providers: vec![],
                accounts: BTreeMap::new(),
                limits: Limits {
                    slots: 0,
                    five_hours: 2_000_000,
                    week: 8_000_000,
                },
                ledger: admission::Ledger::default(),
                paused: false,
                revision: 0,
                settings_revision: 0,
                joined_via: Some(if founder { "created" } else { "invited" }.into()),
                created_at: Some(now()),
                my_name: init.my_name,
                governance,
                admin_pin: None,
                admin_conflict: false,
                policy_ack: Default::default(),
            }
        };
        if record.id != secret.public() {
            return Err("Circle identity mismatch".into());
        }
        if !record.governance.is_empty()
            && admin::verify(&record.circle, record.admin_pin, &record.governance).is_none()
        {
            crate::say("! circle: the saved admin record is damaged; waiting for a friend's copy");
            record.governance = Default::default();
        }
        let standing = record.standing();
        let transport = iroh::endpoint::QuicTransportConfig::builder()
            .max_concurrent_uni_streams(0u32.into())
            .max_concurrent_bidi_streams(128u32.into())
            .stream_receive_window((protocol::WINDOW as u32).into())
            .receive_window((4u32 * 1024 * 1024).into())
            .build();
        let mut builder = Endpoint::builder(presets::Minimal)
            .transport_config(transport)
            .secret_key(secret)
            .alpns(vec![ALPN.to_vec()]);
        builder = if loopback {
            builder
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .map_err(failed)?
        } else {
            builder.relay_mode(RelayMode::Default)
        };
        let donor = Donor::new(
            base.clone(),
            String::new(),
            logins,
            Settings {
                slots: 64,
                stop_at: 85.0,
            },
        )?;
        Ok(Arc::new(Self {
            endpoint: builder.bind().await.map_err(failed)?,
            base: base.clone(),
            donor: Arc::new(donor),
            extra_donors: Mutex::new(HashMap::new()),
            circle_dir: circle_paths.home.clone(),
            state: Mutex::new(State {
                record,
                standing,
                runtime: Runtime::default(),
            }),
            uploads: Semaphore::new(64),
            started: Instant::now(),
            loopback,
            closed: AtomicBool::new(false),
            cancel: watch::channel(false).0,
            absorb: AtomicBool::new(absorb),
            circle_lock: Mutex::new(Some(lock)),
        }))
    }
}
