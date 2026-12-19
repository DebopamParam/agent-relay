//! One circle per app home. The file lock spans the lifetime of the only admission
//! authority. A separate key directory also isolates the macOS Keychain account.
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
    stop_external_in, summary, summary_in, valid_circle, Mode, Service,
};

use crate::config::{self, Paths};
use crate::donor::{Donor, Logins, Settings};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use provider::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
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
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Limits {
    five_hours: u64,
    week: u64,
    slots: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            five_hours: 500_000,
            week: 2_000_000,
            slots: 1,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    name: String,
    circle: String,
    id: EndpointId,
    peers: BTreeMap<EndpointId, Peer>,
    limits: Limits,
    providers: Vec<Provider>,
    ledger: admission::Ledger,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    revision: u64,
}

struct Live {
    conn: Connection,
    offers: Vec<Provider>,
    at: Instant,
    remote_approved: bool,
}

#[derive(Default)]
struct Runtime {
    live: HashMap<EndpointId, Live>,
    logins: Vec<Provider>,
    invitations: HashMap<String, u64>,
    active: HashMap<EndpointId, u32>,
    routes: request::Routes,
}

struct State {
    record: Record,
    runtime: Runtime,
}

pub(crate) struct Node {
    endpoint: Endpoint,
    donor: Arc<Donor>,
    circle_dir: std::path::PathBuf,
    state: Mutex<State>,
    uploads: Semaphore,
    started: Instant,
    loopback: bool,
    _lock: std::fs::File,
}

impl Node {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("circle state")
    }

    // Commit to disk before granting permission, spending budget or acknowledging a change.
    fn update<T>(
        &self,
        state: &mut State,
        change: impl FnOnce(&mut Record) -> Result<T>,
    ) -> Result<T> {
        let mut next = state.record.clone();
        let result = change(&mut next)?;
        next.revision = next.revision.saturating_add(1);
        config::write_json(&self.circle_dir.join("circle.json"), &next).map_err(storage)?;
        state.record = next;
        Ok(result)
    }

    #[cfg(test)]
    async fn open(
        paths: &Paths,
        init: Option<(String, String)>,
        logins: Logins,
        loopback: bool,
    ) -> Result<Arc<Self>> {
        Self::open_in(paths, paths, init, logins, loopback).await
    }

    async fn open_in(
        base: &Paths,
        circle_paths: &Paths,
        init: Option<(String, String)>,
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
        lock.try_lock()
            .map_err(|_| "This circle is already running")?;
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
        let record: Record = if file.try_exists().map_err(storage)? {
            config::read_json(&file).ok_or_else(|| storage(()))?
        } else {
            let (name, circle) = init.ok_or("Create or join a circle first")?;
            // Carry over active rolling-window accounting and 429 benches from a prior circle so
            // leaving and recreating cannot bypass budget or bench protection.
            let ledger_path = base.home.join("circle/ledger.json");
            let mut ledger: admission::Ledger = config::read_json(&ledger_path).unwrap_or_default();
            ledger.prune();
            let _ = std::fs::remove_file(&ledger_path);
            Record {
                name,
                circle,
                id: secret.public(),
                peers: BTreeMap::new(),
                providers: vec![],
                limits: Limits {
                    slots: 2,
                    five_hours: 1_000_000,
                    week: 4_000_000,
                },
                ledger,
                paused: false,
                revision: 0,
            }
        };
        if record.id != secret.public() {
            return Err("Circle identity mismatch".into());
        }
        let transport = iroh::endpoint::QuicTransportConfig::builder()
            .max_concurrent_uni_streams(0u32.into())
            .max_concurrent_bidi_streams(13u32.into())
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
                slots: 10,
                stop_at: 85.0,
            },
        )?;
        Ok(Arc::new(Self {
            endpoint: builder.bind().await.map_err(failed)?,
            donor: Arc::new(donor),
            circle_dir: circle_paths.home.clone(),
            state: Mutex::new(State {
                record,
                runtime: Runtime::default(),
            }),
            uploads: Semaphore::new(8),
            started: Instant::now(),
            loopback,
            _lock: lock,
        }))
    }
}
