use super::*;
use crate::engine::{update_app_file, ActiveConnection, AppFile};
use crate::stamp::Cache;
use crate::{launch, proxy};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use protocol::messages::Role;
use upstream::net;

/// Circles in tests stay on this machine: no iroh relay, no keychain.
const LOOPBACK: bool = cfg!(test);
/// The longest answer of a running circle: ten friends, forty logins and the last requests.
const ANSWER: usize = 1024 * 1024;
/// Operations that need no connection, so they also work on a circle that is not running.
const OFFLINE_OPS: [&str; 13] = [
    "limits",
    "account",
    "pause",
    "revoke",
    "my_name",
    "policy_set",
    "policy_ack",
    "policy_apply",
    "admin_add",
    "admin_remove",
    "admin_claim",
    "admin_pin",
    "admin_transfer",
];

fn remember_my_name(paths: &Paths, view: &Value) {
    let Some(name) = view["my_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let cleaned = admin::clean_person_name(name);
    if cleaned.is_empty() {
        return;
    }
    let _ = update_app_file(paths, |f| {
        if f.my_name != cleaned {
            f.my_name = cleaned;
        }
        Ok(())
    });
}

/// Centralized connection mode for an app home so GUI, tray, CLI launchers, and `relay account`
/// never disagree about what is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    None,
    Gateway,
    Circle,
    Paused,
    Conflict,
    CorruptCircle,
    CorruptGateway,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gateway => "gateway",
            Self::Circle => "circle",
            Self::Paused => "paused",
            Self::Conflict => "conflict",
            Self::CorruptCircle => "corrupt_circle",
            Self::CorruptGateway => "corrupt_gateway",
        }
    }
}

/// Validates a circle profile identifier (`"default"` for legacy `<home>/circle.json`, or a
/// short alphanumeric/underscore/dash id under `<home>/circles/<id>/`).
pub fn circle_paths(base: &Paths, id: &str) -> Result<Paths> {
    if id.is_empty() || id == "default" {
        return Ok(base.clone());
    }
    if id.len() > 32
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Invalid circle profile ID".into());
    }
    Ok(Paths {
        home: base.home.join("circles").join(id),
    })
}

/// Allocates a new circle profile id (`"default"` when no legacy circle exists yet, else a unique
/// `c_<hex>` directory under `<home>/circles/`).
pub fn new_circle_id(base: &Paths) -> String {
    if !base.home.join("circle.json").exists() {
        return "default".into();
    }
    for _ in 0..16 {
        let id = format!("c_{}", protocol::token_hex(4));
        if !base.home.join("circles").join(&id).exists() {
            return id;
        }
    }
    format!("c_{}", protocol::token_hex(8))
}

/// The IDs of all saved circle profiles, readable or not.
pub(crate) fn circle_ids(base: &Paths) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    if base.home.join("circle.json").exists() {
        ids.push("default".into());
    }
    let dir = base.home.join("circles");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut extra: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("circle.json").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| circle_paths(base, id).is_ok())
            .collect();
        extra.sort();
        ids.extend(extra);
    }
    ids
}

pub(super) fn read_record(base: &Paths, id: &str) -> Option<Record> {
    config::read_json(&circle_paths(base, id).ok()?.home.join("circle.json"))
}

/// Adds the fields of one JSON object to another.
pub(crate) fn extend(out: &mut Value, more: Value) {
    if let (Some(out), Value::Object(more)) = (out.as_object_mut(), more) {
        out.extend(more);
    }
}

/// A saved circle as its file has it, for showing only. It is kept while the file does not
/// change, so nothing decides from it who may do what, and it can never be written back: the
/// circle's own ID, which its invitations share, is not in it.
pub(crate) struct Saved {
    record: Record,
    /// Worked out from the signatures when the file was read.
    standing: admin::Standing,
}

impl Saved {
    pub fn name(&self) -> &str {
        &self.record.name
    }

    pub fn paused(&self) -> bool {
        self.record.paused
    }
}

/// The saved circle `id`; None when there is none, or its file is unreadable.
pub(crate) fn saved(base: &Paths, id: &str) -> Option<Arc<Saved>> {
    static SAVED: Cache<Saved> = Cache::new();
    let file = circle_paths(base, id).ok()?.home.join("circle.json");
    SAVED.get(&file, |raw| {
        let mut record: Record = serde_json::from_slice(raw).ok()?;
        let standing = record.standing();
        record.circle = String::new();
        Some(Saved { record, standing })
    })
}

/// Lists all saved circle profiles (legacy `"default"` + `<home>/circles/*/`).
pub fn list_circles(base: &Paths) -> Vec<Value> {
    list_saved(base, &circle_ids(base))
}

pub(crate) fn list_saved(base: &Paths, ids: &[String]) -> Vec<Value> {
    ids.iter()
        .map(|id| {
            if let Some(saved) = saved(base, id) {
                let r = &saved.record;
                let admin = admin::fields(r, &saved.standing, &Default::default(), |_| false);
                json!({
                    "id": id,
                    "name": r.name,
                    "endpoint_id": r.id,
                    "peers": r.peers.len(),
                    "max_friends": FRIENDS,
                    "providers": r.providers,
                    "paused": r.paused,
                    "corrupt": false,
                    "role": admin["role"],
                    "is_admin": admin["is_admin"],
                    "admin_label": admin["admin"]["label"],
                    "pending_verify": r.peers.values().filter(|p| !p.approved).count(),
                    "created_at": r.created_at,
                })
            } else {
                json!({
                    "id": id,
                    "name": "Unreadable circle",
                    "peers": 0,
                    "max_friends": FRIENDS,
                    "providers": [],
                    "paused": false,
                    "corrupt": true,
                    "role": "unknown",
                    "is_admin": false,
                    "admin_label": Value::Null,
                    "pending_verify": 0,
                    "created_at": Value::Null,
                })
            }
        })
        .collect()
}

/// Returns the active circle profile id, falling back to the first saved circle if unset.
pub fn active_circle_id(base: &Paths) -> Option<String> {
    let saved = config::read_json::<AppFile>(&base.home.join("app.json"))
        .map(|f| f.active_circle)
        .unwrap_or_default();
    pick_circle(base, &saved, || circle_ids(base))
}

/// The circle `app.json` names (`saved`) while it is there, else the first of `ids`.
pub(crate) fn pick_circle(
    base: &Paths,
    saved: &str,
    ids: impl FnOnce() -> Vec<String>,
) -> Option<String> {
    let there =
        |id: &str| circle_paths(base, id).is_ok_and(|cp| cp.home.join("circle.json").exists());
    if !saved.is_empty() && there(saved) {
        return Some(saved.into());
    }
    ids().into_iter().next()
}

pub fn configured(paths: &Paths) -> bool {
    active_circle_id(paths).is_some()
}

pub fn valid_circle(paths: &Paths) -> bool {
    let Some(id) = active_circle_id(paths) else {
        return false;
    };
    let Ok(cp) = circle_paths(paths, &id) else {
        return false;
    };
    config::read_json::<Record>(&cp.home.join("circle.json")).is_some()
}

pub fn detect_mode(paths: &Paths) -> Mode {
    let gw_paths = config::active_gateway_paths(paths);
    let has_device_file = gw_paths.device().exists();
    let has_valid_gateway = config::load(&gw_paths).is_ok();
    let has_circle_file = configured(paths);
    let has_valid_circle = valid_circle(paths);
    let active = config::read_json::<AppFile>(&paths.home.join("app.json"))
        .map(|f| f.active_connection)
        .unwrap_or(ActiveConnection::Auto);
    mode_of(
        has_device_file,
        has_valid_gateway,
        has_circle_file,
        has_valid_circle,
        active,
    )
}

/// The mode of an app home with these profiles (`has_*_file`), usable or not (`has_valid_*`).
pub(crate) fn mode_of(
    has_device_file: bool,
    has_valid_gateway: bool,
    has_circle_file: bool,
    has_valid_circle: bool,
    active: ActiveConnection,
) -> Mode {
    if has_circle_file
        && !has_valid_circle
        && (!has_valid_gateway || active == ActiveConnection::Circle)
    {
        return Mode::CorruptCircle;
    }
    if has_device_file
        && !has_valid_gateway
        && (!has_valid_circle || active == ActiveConnection::Gateway)
    {
        return Mode::CorruptGateway;
    }

    match (has_valid_gateway, has_valid_circle, active) {
        (true, true, ActiveConnection::Gateway) => Mode::Gateway,
        (true, true, ActiveConnection::Circle) => Mode::Circle,
        (true, true, ActiveConnection::Paused) => Mode::Paused,
        (true, true, ActiveConnection::Auto) => Mode::Conflict,
        (true, false, ActiveConnection::Paused) => Mode::Paused,
        (true, false, _) => Mode::Gateway,
        (false, true, ActiveConnection::Paused) => Mode::Paused,
        (false, true, _) => Mode::Circle,
        (false, false, _) => Mode::None,
    }
}

pub fn device(paths: &Paths) -> Result<config::Device> {
    match detect_mode(paths) {
        Mode::Conflict => Err(
            "Both gateway and private circle profiles exist in this app home. Choose one in Agent Relay (or run `relay use gateway` or `relay use circle`)."
                .into(),
        ),
        Mode::Paused => Err(
            "Agent Relay is paused. Resume your Team Gateway or Private Circle in Agent Relay (or run `relay use gateway` / `relay use circle`)."
                .into(),
        ),
        Mode::CorruptCircle => Err(
            "Saved private circle state is unreadable. Run `relay circle leave` or reset it in Agent Relay."
                .into(),
        ),
        Mode::CorruptGateway => Err(
            "Saved gateway credentials are incomplete (missing device key). Run `relay leave` or reset in Agent Relay, then join with a new invite."
                .into(),
        ),
        Mode::Gateway | Mode::None => config::load_active(paths).map(|(d, _)| d),
        Mode::Circle => {
            let id = active_circle_id(paths).ok_or_else(|| storage(()))?;
            let cp = circle_paths(paths, &id)?;
            let r: Record =
                config::read_json(&cp.home.join("circle.json")).ok_or_else(|| storage(()))?;
            Ok(config::Device {
                gateway: "circle".into(),
                device_id: r.id.to_string(),
                person: r.name,
                roles: vec![Role::Uses],
                own_donor: None,
            })
        }
    }
}

/// Safe, read-only offline summary of a specific Circle profile when not running.
pub fn summary_in(base: &Paths, id: &str) -> Option<Value> {
    let saved = saved(base, id)?;
    let app: AppFile = config::read_json(&base.home.join("app.json")).unwrap_or_default();
    let logins = crate::login_finder::recent(base, &app.folders());
    Some(summary_of(id, &saved, &logins))
}

/// The offline summary of a circle that was read already, with the logins found on this
/// computer.
pub(crate) fn summary_of(
    id: &str,
    saved: &Saved,
    candidates: &[crate::login_finder::Candidate],
) -> Value {
    let Saved {
        record: r,
        standing,
    } = saved;
    let spent = r.ledger.totals();
    let peers: Vec<_> = r
        .peers
        .iter()
        .map(|(pid, p)| {
            let stats = spent.peer(pid);
            let mut out = json!({
                "id": pid,
                "phrase": p.phrase,
                "label": p.label,
                "approved": p.approved,
                "may_consume": p.may_consume,
                "may_receive_prompts": p.may_receive_prompts,
                "limits": p.limits,
                "custom_limits": p.custom_limits,
                "status": if p.approved { "Stopped" } else { "Verify phrase" },
                "offers": Value::Null,
                "active": 0,
                "served": stats.week,
                "served_5h": stats.five_hours,
                "served_week": stats.week,
                "served_requests_5h": stats.requests_5h,
                "served_requests_week": stats.requests_week,
                "last_active_at": stats.last_at,
                "by_provider": stats.by_provider(),
                "my_offers": [],
                "my_offer_reason": Value::Null,
            });
            admin::peer_fields(standing, pid, p, &mut out);
            out
        })
        .collect();
    let accounts: Vec<Value> = candidates
        .iter()
        .map(|c| {
            let p = c.folder.provider;
            let aid = c.id();
            let cfg = r.account_cfg(&aid, p, c.primary);
            let account = spent.account(&aid);
            let bench_until = r.ledger.bench_until(&aid, p);
            json!({
                "id": aid,
                "provider": p,
                "name": p.name(),
                "primary": c.primary,
                "folder": c.folder.label(),
                "email": c.identity.email,
                "plan": c.identity.plan,
                "found": c.found,
                "duplicates": c.duplicates,
                "enabled": cfg.enabled,
                "paused": cfg.paused,
                "stop_at_5h": cfg.stop_at_5h,
                "stop_at_week": cfg.stop_at_week,
                "state": if !cfg.enabled { "off" } else if cfg.paused || r.paused { "paused" } else { "stopped" },
                "reason": Value::Null,
                "bench_until": bench_until,
                "active": 0,
                "served_5h": account.five_hours,
                "served_week": account.week,
                "requests_week": account.requests_week,
                "quota": Value::Null,
                "expires": Value::Null,
                "renew_failed": false,
            })
        })
        .collect();
    let mut usage = spent.circle.to_json();
    usage["active_slots"] = json!(0);
    let joined_name = if r.joined_name.is_empty() {
        r.my_name.as_str()
    } else {
        r.joined_name.as_str()
    };
    let mut out = json!({
        "circle_id": id,
        "configured": true,
        "running": false,
        "external": false,
        "name": r.name,
        "id": r.id,
        "my_name": r.my_name,
        "joined_name": joined_name,
        "peers": peers,
        "accounts": accounts,
        "limits": r.limits,
        "providers": r.providers,
        "offering_providers": [],
        "paused": r.paused,
        "revision": r.settings_revision,
        "pending_invites": 0,
        "next_invite_expires_at": Value::Null,
        "max_friends": FRIENDS,
        "ready_logins": [],
        "usage": usage,
        "in_flight": [],
        "recent_activity": [],
    });
    let admin = admin::fields(r, standing, &Default::default(), |_| false);
    extend(&mut out, admin);
    out
}

pub fn summary(paths: &Paths) -> Option<Value> {
    let id = active_circle_id(paths)?;
    summary_in(paths, &id)
}

impl Node {
    pub(crate) fn whoami(&self) -> Value {
        let st = self.lock();
        json!({"consumer":st.record.name,"device":st.record.id,"gateway":"circle","roles":["uses"]})
    }
}

/// The administration capability is separate from the API key handed to model clients.
#[derive(Serialize, Deserialize)]
struct Admin {
    port: u16,
    key: String,
}

/// Asks a running circle to stop, and tells whoever runs it. The request is kept, so it also
/// reaches someone who starts waiting for it later.
#[derive(Clone)]
pub struct Shutdown(Arc<watch::Sender<bool>>);

impl Shutdown {
    fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    fn request(&self) {
        self.0.send_replace(true);
    }

    /// Ends once the circle was asked to stop, or stopped.
    pub async fn requested(&self) {
        let _ = self.0.subscribe().wait_for(|asked| *asked).await;
    }
}

async fn handle(
    node: Arc<Node>,
    local: String,
    admin: String,
    shutdown: Shutdown,
    req: Request,
) -> Response {
    if req.uri().path() != "/circle" {
        // A request still arriving or waiting for a friend must not outlive the circle.
        return tokio::select! {
            response = proxy::circle(&local, &node, req) => response,
            _ = node.cancelled() => proxy::fail(503, STOPPED),
        };
    }
    let headers = req.headers();
    if req.method() != "POST"
        || !crate::web::origin_ok(headers)
        || !headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .is_some_and(crate::web::is_loopback_host)
        || !headers
            .get("x-circle-key")
            .is_some_and(|k| protocol::ct_eq(k.as_bytes(), admin.as_bytes()))
        || !headers
            .get("content-type")
            .is_some_and(|v| v == "application/json")
    {
        return proxy::fail(403, "Unauthorized");
    }
    let raw = tokio::select! {
        raw = timeout(IO, axum::body::to_bytes(req.into_body(), 16384)) => raw,
        _ = node.cancelled() => return proxy::fail(503, STOPPED),
    };
    let Ok(Ok(raw)) = raw else {
        return proxy::fail(413, "Too large");
    };
    let Ok(args) = serde_json::from_slice::<Value>(&raw) else {
        return proxy::fail(400, "Invalid action");
    };
    if args["op"] == "stop" {
        shutdown.request();
        return (
            [("content-type", "application/json")],
            json!(Result::<Value>::Ok(json!({"stopped": true}))).to_string(),
        )
            .into_response();
    }
    (
        [("content-type", "application/json")],
        json!(node.action(&args).await).to_string(),
    )
        .into_response()
}

/// What the tray shows of a running circle.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Glance {
    pub name: String,
    pub shares: bool,
    pub paused: bool,
    /// At least one shared login can serve now.
    pub ready: bool,
    /// Another process runs it.
    pub external: bool,
}

impl Glance {
    /// From the page of a running circle ([`Service::snapshot`], or another process's).
    pub fn of(page: &Value) -> Glance {
        let some = |key: &str| page[key].as_array().is_some_and(|a| !a.is_empty());
        Glance {
            name: page["name"].as_str().unwrap_or("Private circle").into(),
            shares: some("providers"),
            paused: page["paused"].as_bool().unwrap_or(false),
            ready: some("ready_logins"),
            external: page["external"].as_bool().unwrap_or(false),
        }
    }
}

pub struct Service {
    pub(super) node: Arc<Node>,
    tasks: tokio::task::JoinSet<()>,
    server: Option<tokio::task::JoinHandle<()>>,
    shutdown: Shutdown,
    pub circle_id: String,
    pub port: u16,
    // Last, so that the logins are given up after everything that uses them.
    _active: config::ActivePool,
}

impl Service {
    pub fn snapshot(&self) -> Value {
        let mut v = self.node.view();
        v["circle_id"] = json!(self.circle_id);
        v["external"] = json!(false);
        v["port"] = json!(self.port);
        v
    }

    /// What the tray shows of it, without building the whole page.
    pub(crate) fn glance(&self) -> Glance {
        let st = self.node.lock();
        Glance {
            name: st.record.name.clone(),
            shares: !st.record.providers.is_empty(),
            paused: st.record.paused,
            ready: !st.runtime.logins.is_empty(),
            external: false,
        }
    }

    pub fn name(&self) -> String {
        self.node.lock().record.name.clone()
    }

    pub fn paused(&self) -> bool {
        self.node.lock().record.paused
    }

    pub fn shares_enabled(&self) -> bool {
        !self.node.lock().record.providers.is_empty()
    }

    pub fn set_paused_sync(&self, paused: bool) -> Result<()> {
        let mut st = self.node.lock();
        self.node.update_settings(&mut st, |r| {
            r.paused = paused;
            Ok(())
        })
    }

    pub fn shutdown_signal(&self) -> Shutdown {
        self.shutdown.clone()
    }

    fn is(&self, shutdown: &Shutdown) -> bool {
        Arc::ptr_eq(&self.shutdown.0, &shutdown.0)
    }

    /// Ends every request, closes the connections and the proxy's port, and gives up the
    /// circle's lock and the logins, so that a new start succeeds as soon as this returns.
    /// Nothing of this service writes after it, whatever a client on the port still does.
    pub async fn stop(mut self) {
        self.node.fence();
        self.shutdown.request();
        if let Some(mut server) = self.server.take() {
            // The open requests just ended, so this is the time to send their last bytes.
            if timeout(Duration::from_secs(2), &mut server).await.is_err() {
                server.abort();
                let _ = server.await;
            }
        }
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        self.node.shutdown().await;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.shutdown.request();
        self.node.fence();
        if let Some(server) = &self.server {
            server.abort();
        }
        self.tasks.abort_all();
        self.node.release();
    }
}

fn validate_init(base: &Paths, cp: &Paths, init: &Value) -> Result<Option<Init>> {
    let my_name = match init["my_name"].as_str().map(str::trim) {
        Some(name) if !name.is_empty() => Some(admin::clean_person_name(name))
            .filter(|n| !n.is_empty())
            .ok_or("Enter a short name (up to 40 characters)")?,
        _ => String::new(),
    };
    let exists = cp.home.join("circle.json").exists();
    if !exists {
        match init["op"].as_str() {
            Some("create") => {
                let name = init["name"]
                    .as_str()
                    .filter(|s| control::valid_name(s))
                    .ok_or("Give the circle a short name (up to 64 characters)")?;
                Ok(Some(Init {
                    name: name.into(),
                    circle: None,
                    my_name,
                    ..Default::default()
                }))
            }
            Some("join") => {
                let invite = control::Invite::decode(init["code"].as_str().unwrap_or(""))?;
                control::may_join(&invite, init)?;
                if let Some(existing) = circle_ids(base)
                    .into_iter()
                    .find(|id| read_record(base, id).is_some_and(|r| r.circle == invite.circle))
                {
                    return Err(format!(
                        "You are already in this circle (`{existing}`). Open it (or pass `--circle {existing}`) to pair with this friend."
                    ));
                }
                Ok(Some(Init {
                    governance: admin::of_invite(&invite).0,
                    name: admin::clean_name(&invite.name),
                    circle: Some(invite.circle),
                    my_name,
                }))
            }
            _ => Err("Create or join a circle first".into()),
        }
    } else {
        if init["op"] == "create" {
            return Err("You already have a circle with that ID".into());
        }
        if init["op"] == "join" {
            let invite = control::Invite::decode(init["code"].as_str().unwrap_or(""))?;
            control::may_join(&invite, init)?;
        }
        Ok(None)
    }
}

/// This person's own logins. Tests never look at them: they use what is in their own folder.
fn own_logins(_base: &Paths) -> Logins {
    #[cfg(test)]
    return Logins {
        codex_home: _base.home.clone(),
        claude_dir: _base.home.clone(),
        antigravity_dir: _base.home.clone(),
        claude_json: _base.home.join("settings"),
        items: None,
    };
    #[cfg(not(test))]
    Logins::from_env()
}

async fn open_in(base: &Paths, cp: &Paths, init: &Value) -> Result<Arc<Node>> {
    let setup = validate_init(base, cp, init)?;
    let node = Node::open_in(base, cp, setup, own_logins(base), LOOPBACK).await?;
    let ready = if init["op"] == "join" {
        node.action(init).await.map(|_| ())
    } else if init["op"] == "create" {
        node.update(&mut node.lock(), |_| Ok(()))
    } else {
        Ok(())
    };
    if let Err(e) = ready {
        node.shutdown().await;
        return Err(e);
    }
    Ok(node)
}

/// Takes the logins for this circle. A pool that was just stopped may need a moment to let go.
async fn take_logins(base: &Paths, id: &str) -> Result<config::ActivePool> {
    let mut left = 20;
    loop {
        match config::ActivePool::circle(base, id) {
            Err(_) if left > 0 => left -= 1,
            other => return other,
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn start_circle(
    base: &Paths,
    circle_id: &str,
    port: u16,
    renew: bool,
    init: &Value,
) -> Result<Service> {
    if config::active_gateway_id(base).is_some() {
        let active = config::read_json::<AppFile>(&base.home.join("app.json"))
            .map(|f| f.active_connection)
            .unwrap_or_default();
        if matches!(active, ActiveConnection::Gateway | ActiveConnection::Auto) {
            return Err(
                "Pause or switch away from your Team Gateway first (`relay use circle` or in Connections). Do not share one login from two pools."
                    .into(),
            );
        }
    }
    let cp = circle_paths(base, circle_id)?;
    let _ = validate_init(base, &cp, init)?;
    let listener = proxy::bind(port).await.map_err(|_| {
        format!(
            "Local proxy port {port} is already in use by another process. Stop the other Agent Relay process, or run `relay circle start --port <port>`."
        )
    })?;
    let port = listener.local_addr().map_err(failed)?.port();
    let active = take_logins(base, circle_id).await?;
    let node = open_in(base, &cp, init).await?;
    // From here `Drop` gives everything back when a later step fails.
    let mut service = Service {
        node: node.clone(),
        tasks: tokio::task::JoinSet::new(),
        server: None,
        shutdown: Shutdown::new(),
        circle_id: circle_id.to_string(),
        port,
        _active: active,
    };
    let local = config::local_settings(base, renew)
        .map_err(storage)?
        .local_key;
    config::save_local_port(base, port).map_err(storage)?;
    launch::ensure_profiles(base, config::DEFAULT_MODEL).map_err(storage)?;
    launch::codex_serve_profile(base, &format!("http://127.0.0.1:{port}")).map_err(storage)?;
    let _ = crate::skill::ensure(base);
    let admin = Admin {
        port,
        key: config::new_local_key(),
    };
    config::write_json(&cp.home.join("circle/admin.json"), &admin).map_err(storage)?;
    let tasks = &mut service.tasks;
    tasks.spawn(node.clone().run());
    tasks.spawn(crate::antigravity::watch(node.donor.clone()));
    if let Some(target) = node.donor.codex_usage_target.clone() {
        tasks.spawn(crate::codex_usage::watch(node.donor.clone(), target));
    }
    let keep_fresh = config::read_json::<AppFile>(&base.home.join("app.json"))
        .map(|f| f.keep_fresh)
        .unwrap_or(true);
    if keep_fresh {
        tasks.spawn(crate::refresh::watch(node.donor.clone()));
    }
    let proxy_node = node.clone();
    let shutdown = service.shutdown.clone();
    service.server = Some(tokio::spawn(async move {
        let stop = proxy_node.clone();
        let app = axum::Router::new().fallback(move |req| {
            handle(
                proxy_node.clone(),
                local.clone(),
                admin.key.clone(),
                shutdown.clone(),
                req,
            )
        });
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await;
    }));
    Ok(service)
}

pub async fn start(paths: &Paths, port: u16, renew: bool, init: &Value) -> Result<Service> {
    let id = active_circle_id(paths).unwrap_or_else(|| "default".into());
    start_circle(paths, &id, port, renew, init).await
}

async fn request_external_in(
    cp: &Paths,
    args: &Value,
    limit: Duration,
) -> Option<(u16, Result<Value>)> {
    let admin: Admin = config::read_json(&cp.home.join("circle/admin.json"))?;
    let target = net::Target::parse(&format!("http://127.0.0.1:{}", admin.port)).ok()?;
    let headers = vec![
        ("x-circle-key".into(), admin.key),
        ("content-type".into(), "application/json".into()),
    ];
    let body = serde_json::to_vec(args).ok()?.into();
    let Ok(Ok(mut res)) = timeout(
        limit,
        net::request(&target, "POST", "/circle", &headers, body),
    )
    .await
    else {
        return None;
    };
    let Ok(Ok(raw)) = timeout(limit, res.read_limited(ANSWER)).await else {
        return None;
    };
    let parsed = serde_json::from_slice::<Result<Value>>(&raw).ok()?;
    Some((admin.port, parsed))
}

pub async fn probe_external_in(base: &Paths, id: &str) -> Option<(u16, Value)> {
    let cp = circle_paths(base, id).ok()?;
    let (port, res) =
        request_external_in(&cp, &json!({"op": "peers"}), Duration::from_millis(1500)).await?;
    let mut val = res.ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("circle_id".into(), json!(id));
        obj.insert("external".into(), json!(true));
        obj.insert("running".into(), json!(true));
        obj.insert("port".into(), json!(port));
    }
    Some((port, val))
}

pub async fn probe_external(paths: &Paths) -> Option<(u16, Value)> {
    let id = active_circle_id(paths)?;
    probe_external_in(paths, &id).await
}

/// What became of a circle another process may be running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum External {
    NotRunning,
    Stopped,
    /// It is still running and still uses its logins.
    Failed,
}

/// Whether nobody runs this circle. Its lock is the proof: a port that does not answer is not.
fn lock_free(cp: &Paths) -> bool {
    let path = cp.home.join("circle/lock");
    match std::fs::File::options().read(true).write(true).open(path) {
        Ok(f) => f.try_lock().is_ok(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Stops the circle if another process runs it, and waits until that process let go of it.
pub async fn stop_external_in(base: &Paths, id: &str) -> External {
    let Ok(cp) = circle_paths(base, id) else {
        return External::NotRunning;
    };
    if lock_free(&cp) {
        return External::NotRunning;
    }
    let stop = json!({"op": "stop"});
    let asked = request_external_in(&cp, &stop, Duration::from_millis(1500)).await;
    // Without an answer it may still be a `relay circle` command that is about to end.
    let tenths = if asked.is_some() { 100 } else { 20 };
    for _ in 0..tenths {
        if lock_free(&cp) {
            return External::Stopped;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    External::Failed
}

/// Stops every circle other processes run in this app home, except `keep`.
pub async fn stop_all_external(base: &Paths, keep: Option<&str>) -> Result<()> {
    for id in circle_ids(base) {
        if Some(id.as_str()) != keep && stop_external_in(base, &id).await == External::Failed {
            return Err(still_running(&id));
        }
    }
    Ok(())
}

fn still_running(id: &str) -> String {
    format!("Another Agent Relay process is still running the circle `{id}` and did not stop. Close it (or run `relay circle stop --circle {id}`), then try again.")
}

fn try_acquire_lock(cp: &Paths) -> Result<std::fs::File> {
    let keys_dir = cp.home.join("circle");
    config::make_dir(&keys_dir).map_err(storage)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(keys_dir.join("lock"))
        .map_err(storage)?;
    lock.try_lock().map_err(|_| {
        "Another Agent Relay process is still running this circle. Stop it first and try again."
            .to_string()
    })?;
    Ok(lock)
}

/// Leaves and removes a specific Private Circle profile, carrying over active rolling-window
/// charges and 429 benches into the shared `<base>/circle/ledger.json`.
pub async fn leave_circle(base: &Paths, id: &str) -> Result<()> {
    let cp = circle_paths(base, id)?;
    if stop_external_in(base, id).await == External::Failed {
        return Err(still_running(id));
    }
    let mut lock = None;
    for _ in 0..30 {
        if let Ok(f) = try_acquire_lock(&cp) {
            lock = Some(f);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _lock = lock.ok_or_else(|| {
        "Another Agent Relay process is still running this circle. Stop it first, then run leave again."
            .to_string()
    })?;
    let keys = Paths {
        home: cp.home.join("circle"),
    };
    let file = cp.home.join("circle.json");
    // First what must outlive the circle: its spending, and a copy of a file we cannot read.
    // If either cannot be saved, nothing is removed.
    if file.try_exists().map_err(storage)? {
        let raw = std::fs::read(&file).map_err(storage)?;
        let ledger = match serde_json::from_slice::<Record>(&raw) {
            Ok(record) => Some(record.ledger),
            Err(_) => {
                // Outside the profile's own folder, which is removed below.
                let backup = base.home.join(if id == "default" || id.is_empty() {
                    "circle.json.bak".into()
                } else {
                    format!("circle-{id}.json.bak")
                });
                config::private_write(&backup, &raw)
                    .map_err(|_| "Cannot back up the damaged circle, so nothing was removed.")?;
                crate::say(&format!(
                    "! circle: the damaged file was kept as {}",
                    backup.display()
                ));
                serde_json::from_slice::<Value>(&raw)
                    .ok()
                    .and_then(|v| serde_json::from_value(v["ledger"].clone()).ok())
            }
        };
        if let Some(mut ledger) = ledger {
            ledger.prune();
            if !ledger.is_empty() {
                admission::Shared::open(base)?.add(ledger)?;
            }
        }
    }
    for path in [&file, &keys.home.join("admin.json")] {
        if let Err(e) = std::fs::remove_file(path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("Cannot remove {}: {e}", path.display()));
            }
        }
    }
    config::delete_device_key(&keys)?;
    drop(_lock);
    if !id.is_empty() && id != "default" && cp.home != base.home {
        let _ = std::fs::remove_dir_all(&cp.home);
    }
    Ok(())
}

pub async fn leave(paths: &Paths) -> Result<()> {
    let id = active_circle_id(paths).unwrap_or_else(|| "default".into());
    leave_circle(paths, &id).await
}

/// CLI edits go through the running owner. Never write a second copy of its ledger.
pub async fn command(paths: &Paths, args: &Value) -> Result<Value> {
    const OFF: &str =
        "Start the circle in another terminal with relay circle start, or open Circles in the app";
    if args["op"] == "invite_preview" {
        return admin::preview(paths, args["code"].as_str().unwrap_or(""));
    }
    let requested_id = args["circle_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let create_new = args["new"].as_bool().unwrap_or(false);
    let id = if create_new && matches!(args["op"].as_str(), Some("create" | "join")) {
        new_circle_id(paths)
    } else {
        requested_id
            .or_else(|| active_circle_id(paths))
            .unwrap_or_else(|| "default".into())
    };
    let cp = circle_paths(paths, &id)?;
    if args["op"] == "leave" {
        leave_circle(paths, &id).await?;
        let next = active_circle_id(paths).unwrap_or_default();
        let joined = config::load_active(paths).is_ok();
        update_app_file(paths, |f| {
            f.circle_started = false;
            if f.active_circle == id {
                f.active_circle = next;
            }
            if f.active_connection == ActiveConnection::Circle && f.active_circle.is_empty() {
                f.active_connection = if joined {
                    ActiveConnection::Paused
                } else {
                    ActiveConnection::Auto
                };
            }
            Ok(())
        })?;
        return Ok(
            json!({"left": true, "circle_id": id, "configured": configured(paths), "running": false}),
        );
    }
    if !cp.home.join("circle.json").exists()
        && matches!(args["op"].as_str(), Some("create" | "join"))
    {
        let node = open_in(paths, &cp, args).await?;
        let mut out = node.view();
        node.shutdown().await;
        update_app_file(paths, |f| {
            f.active_connection = ActiveConnection::Circle;
            f.active_circle = id.clone();
            Ok(())
        })?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("circle_id".into(), json!(id));
        }
        return Ok(out);
    }
    if args["op"] == "create" {
        return Err("You already have a circle".into());
    }
    if args["op"] == "stop" {
        let stopped = stop_external_in(paths, &id).await;
        update_app_file(paths, |f| {
            f.circle_started = false;
            Ok(())
        })?;
        return Ok(json!({
            "stopped": stopped != External::Failed,
            "was_running": stopped != External::NotRunning,
            "circle_id": id,
            "configured": configured(paths),
            "running": stopped == External::Failed,
        }));
    }
    if let Some((_, res)) = request_external_in(&cp, args, IO * 3).await {
        return res;
    }
    let op = args["op"].as_str().unwrap_or("");
    if (op == "peers" || OFFLINE_OPS.contains(&op)) && cp.home.join("circle.json").exists() {
        let node = open_in(paths, &cp, &json!({})).await?;
        let out = node.action(args).await;
        node.shutdown().await;
        let mut out = out?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("circle_id".into(), json!(id));
            obj.insert("running".into(), json!(false));
            obj.insert("external".into(), json!(false));
        }
        return Ok(out);
    }
    Err(OFF.into())
}

impl crate::engine::Engine {
    pub async fn circle(self: &Arc<Self>, args: Value) -> Result<Value> {
        let op = args["op"].as_str().unwrap_or("");
        if op == "invite_preview" {
            // Only reads the invite. Whatever is running goes on running.
            return admin::preview(&self.paths, args["code"].as_str().unwrap_or(""));
        }
        let create_new = args["new"].as_bool().unwrap_or(false);
        let target_id = if create_new && matches!(op, "create" | "join") {
            new_circle_id(&self.paths)
        } else if let Some(cid) = args["circle_id"].as_str().filter(|s| !s.is_empty()) {
            cid.to_string()
        } else {
            active_circle_id(&self.paths).unwrap_or_else(|| "default".into())
        };
        let cp = circle_paths(&self.paths, &target_id)?;

        if op == "leave" {
            let prev = {
                let mut service = self.circle_service.lock().await;
                if service.as_ref().is_some_and(|s| s.circle_id == target_id) {
                    service.take()
                } else {
                    None
                }
            };
            if let Some(prev) = prev {
                prev.stop().await;
            }
            leave_circle(&self.paths, &target_id).await?;
            self.after_circle_left(&target_id)?;
            self.changed.notify_one();
            return Ok(
                json!({"left": true, "circle_id": target_id, "configured": configured(&self.paths), "running": false}),
            );
        }

        let mut service = self.circle_service.lock().await;
        if op == "stop" {
            let prev = if service.as_ref().is_some_and(|s| s.circle_id == target_id) {
                service.take()
            } else {
                None
            };
            drop(service);
            if let Some(prev) = prev {
                prev.stop().await;
            }
            let stopped = stop_external_in(&self.paths, &target_id).await != External::Failed;
            let saved = self.set_circle_started(false);
            if stopped {
                self.set_external_circle(None);
            }
            self.clear_circle_boot_error();
            self.changed.notify_one();
            let mut out = summary_in(&self.paths, &target_id)
                .unwrap_or_else(|| json!({"circle_id": target_id, "configured": cp.home.join("circle.json").exists(), "running": false}));
            out["stopped"] = json!(stopped);
            if !stopped {
                out["running"] = json!(true);
                out["external"] = json!(true);
            }
            saved?;
            return Ok(out);
        }

        // If THIS target circle is currently running in-process:
        if let Some(running) = service.as_ref().filter(|s| s.circle_id == target_id) {
            if op == "start" {
                self.clear_circle_boot_error();
                return Ok(running.snapshot());
            }
            let node = running.node.clone();
            let port = running.port;
            let cid = running.circle_id.clone();
            drop(service);
            let mut res = node.action(&args).await?;
            if res.get("code").is_none() && res.is_object() {
                res["circle_id"] = json!(cid);
                res["external"] = json!(false);
                res["port"] = json!(port);
            }
            if OFFLINE_OPS.contains(&op) || matches!(op, "approve" | "join") {
                if op == "my_name" {
                    remember_my_name(&self.paths, &res);
                }
                self.changed.notify_one();
            }
            return Ok(res);
        }

        // Check if THIS target circle is running externally (e.g. via `relay circle start`):
        if let Some((port, ext_view)) = probe_external_in(&self.paths, &target_id).await {
            self.clear_circle_boot_error();
            if op == "peers" || op == "start" {
                self.set_external_circle(Some((port, ext_view.clone())));
                self.changed.notify_one();
                return Ok(ext_view);
            }
            if let Some((_, res)) = request_external_in(&cp, &args, IO * 3).await {
                let mut val = res?;
                if val.get("code").is_none() && val.is_object() {
                    val["circle_id"] = json!(target_id);
                    val["external"] = json!(true);
                    val["running"] = json!(true);
                    val["port"] = json!(port);
                    self.set_external_circle(Some((port, val.clone())));
                }
                if op == "my_name" {
                    remember_my_name(&self.paths, &val);
                }
                self.changed.notify_one();
                return Ok(val);
            }
        } else if self.external_circle_id().as_deref() == Some(target_id.as_str()) {
            self.set_external_circle(None);
        }

        if op == "peers" {
            if let Some(s) = summary_in(&self.paths, &target_id) {
                return Ok(s);
            }
            if cp.home.join("circle.json").exists() {
                return Ok(
                    json!({"circle_id": target_id, "configured": true, "corrupt": true, "running": false}),
                );
            }
            return Ok(json!({"circle_id": target_id, "configured": false, "running": false}));
        }

        if OFFLINE_OPS.contains(&op) && cp.home.join("circle.json").exists() {
            drop(service);
            let mut forwarded = args.clone();
            forwarded["circle_id"] = json!(target_id);
            let out = command(&self.paths, &forwarded).await?;
            if op == "my_name" {
                remember_my_name(&self.paths, &out);
            }
            self.changed.notify_one();
            return Ok(out);
        }

        if !matches!(op, "create" | "join" | "start") {
            return Err("Start this circle first.".into());
        }
        if self.is_joining() {
            return Err("Finish or cancel the gateway join in progress first.".into());
        }
        let _ = validate_init(&self.paths, &cp, &args)?;

        // Stop any OTHER running circle or active gateway first (strictly one active pool at a time!).
        let prev = service.take();
        drop(service);
        if let Some(prev) = prev {
            prev.stop().await;
        }
        self.prepare_circle_active(&target_id).await?;

        let mut service = self.circle_service.lock().await;
        let started =
            match start_circle(&self.paths, &target_id, config::SERVE_PORT, false, &args).await {
                Ok(s) => s,
                Err(e) => {
                    if !cp.home.join("circle.json").exists() {
                        let _ = self.after_circle_left(&target_id);
                    }
                    return Err(e);
                }
            };
        let shutdown = started.shutdown_signal();
        let view = started.snapshot();
        *service = Some(started);
        drop(service);

        let engine = self.clone();
        tokio::spawn(async move {
            shutdown.requested().await;
            // Only the start this task belongs to. Someone else may have stopped it already and
            // started the circle again.
            let prev = {
                let mut svc = engine.circle_service.lock().await;
                if svc.as_ref().is_some_and(|s| s.is(&shutdown)) {
                    svc.take()
                } else {
                    None
                }
            };
            let Some(prev) = prev else { return };
            prev.stop().await;
            let _ = engine.set_circle_started(false);
            engine.set_external_circle(None);
            engine.changed.notify_one();
        });
        if matches!(op, "create" | "join") {
            remember_my_name(&self.paths, &view);
        }
        let _ = self.set_circle_started(true);
        self.clear_circle_boot_error();
        self.changed.notify_one();
        Ok(view)
    }
}
