use super::*;
use crate::engine::{ActiveConnection, AppFile};
use crate::{launch, proxy};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use protocol::messages::Role;
use tokio::sync::Notify;
use upstream::net;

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

/// Lists all saved circle profiles (legacy `"default"` + `<home>/circles/*/`).
pub fn list_circles(base: &Paths) -> Vec<Value> {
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
    ids.into_iter()
        .map(|id| {
            let cp = circle_paths(base, &id).unwrap_or_else(|_| base.clone());
            if let Some(r) = config::read_json::<Record>(&cp.home.join("circle.json")) {
                json!({
                    "id": id,
                    "name": r.name,
                    "endpoint_id": r.id,
                    "peers": r.peers.len(),
                    "max_friends": FRIENDS,
                    "providers": r.providers,
                    "paused": r.paused,
                    "corrupt": false,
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
    if !saved.is_empty() {
        if let Ok(cp) = circle_paths(base, &saved) {
            if cp.home.join("circle.json").exists() {
                return Some(saved);
            }
        }
    }
    list_circles(base)
        .into_iter()
        .find_map(|c| c["id"].as_str().map(String::from))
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
    let cp = circle_paths(base, id).ok()?;
    let r: Record = config::read_json(&cp.home.join("circle.json"))?;
    let peers: Vec<_> = r
        .peers
        .iter()
        .map(|(pid, p)| {
            let stats = r.ledger.peer_stats(*pid);
            json!({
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
                "served": r.ledger.served(*pid),
                "served_5h": stats["five_hours"],
                "served_week": stats["week"],
                "served_requests_5h": stats["requests_5h"],
                "served_requests_week": stats["requests_week"],
                "last_active_at": stats["last_active_at"],
                "by_provider": stats["by_provider"],
                "my_offers": [],
                "my_offer_reason": Value::Null,
            })
        })
        .collect();
    let app_file: AppFile = config::read_json(&base.home.join("app.json")).unwrap_or_default();
    let manual: Vec<_> = app_file
        .shared_folders
        .iter()
        .chain(&app_file.added_folders)
        .cloned()
        .collect();
    let candidates = crate::login_finder::discover(&manual);
    let accounts: Vec<Value> = candidates
        .iter()
        .map(|c| {
            let p = c.folder.provider;
            let aid = c.id();
            let cfg = r.account_cfg(&aid, p, c.primary);
            let (served_5h, served_week, requests_week) = r.ledger.account_stats(&aid, p);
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
                "served_5h": served_5h,
                "served_week": served_week,
                "requests_week": requests_week,
                "quota": Value::Null,
                "expires": Value::Null,
                "renew_failed": false,
            })
        })
        .collect();
    let mut usage = r.ledger.circle_stats();
    usage["active_slots"] = json!(0);
    Some(json!({
        "circle_id": id,
        "configured": true,
        "running": false,
        "external": false,
        "name": r.name,
        "id": r.id,
        "peers": peers,
        "accounts": accounts,
        "limits": r.limits,
        "providers": r.providers,
        "offering_providers": [],
        "paused": r.paused,
        "revision": r.revision,
        "pending_invites": 0,
        "next_invite_expires_at": Value::Null,
        "max_friends": FRIENDS,
        "ready_logins": [],
        "usage": usage,
        "in_flight": [],
        "recent_activity": [],
    }))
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

async fn handle(
    node: Arc<Node>,
    local: String,
    admin: String,
    shutdown: Arc<Notify>,
    req: Request,
) -> Response {
    if req.uri().path() != "/circle" {
        return proxy::circle(&local, &node, req).await;
    }
    let headers = req.headers();
    if req.method() != "POST"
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
    let Ok(raw) = axum::body::to_bytes(req.into_body(), 16384).await else {
        return proxy::fail(413, "Too large");
    };
    let Ok(args) = serde_json::from_slice::<Value>(&raw) else {
        return proxy::fail(400, "Invalid action");
    };
    if args["op"] == "stop" {
        shutdown.notify_waiters();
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

pub struct Service {
    node: Arc<Node>,
    tasks: tokio::task::JoinSet<()>,
    shutdown: Arc<Notify>,
    pub circle_id: String,
    pub port: u16,
}

impl Service {
    pub fn snapshot(&self) -> Value {
        let mut v = self.node.view();
        v["circle_id"] = json!(self.circle_id);
        v["external"] = json!(false);
        v["port"] = json!(self.port);
        v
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
        self.node.update(&mut st, |r| {
            r.paused = paused;
            Ok(())
        })
    }

    pub fn shutdown_signal(&self) -> Arc<Notify> {
        self.shutdown.clone()
    }

    /// Aborts all background tasks (including the loopback proxy listener) and awaits their
    /// completion so the TCP port and circle lock are released immediately before returning.
    pub async fn stop(mut self) {
        self.node.stop_extra();
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        for live in self.node.lock().runtime.live.values() {
            live.conn.close(0u32.into(), b"offline");
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.node.stop_extra();
        self.tasks.abort_all();
        for live in self.node.lock().runtime.live.values() {
            live.conn.close(0u32.into(), b"offline");
        }
    }
}

fn validate_init(cp: &Paths, init: &Value) -> Result<Option<(String, String)>> {
    let exists = cp.home.join("circle.json").exists();
    if !exists {
        match init["op"].as_str() {
            Some("create") => {
                let name = init["name"]
                    .as_str()
                    .filter(|s| control::valid_name(s))
                    .ok_or("Give the circle a short name")?;
                Ok(Some((name.into(), protocol::token_urlsafe(24))))
            }
            Some("join") => {
                let invite = control::Invite::decode(init["code"].as_str().unwrap_or(""))?;
                Ok(Some((invite.name, invite.circle)))
            }
            _ => Err("Create or join a circle first".into()),
        }
    } else {
        if init["op"] == "create" {
            return Err("You already have a circle with that ID".into());
        }
        if init["op"] == "join" {
            let _ = control::Invite::decode(init["code"].as_str().unwrap_or(""))?;
        }
        Ok(None)
    }
}

async fn open_in(base: &Paths, cp: &Paths, init: &Value) -> Result<Arc<Node>> {
    let setup = validate_init(cp, init)?;
    let node = Node::open_in(base, cp, setup, Logins::from_env(), false).await?;
    if init["op"] == "join" {
        node.action(init).await?;
    }
    if init["op"] == "create" {
        node.update(&mut node.lock(), |_| Ok(()))?;
    }
    Ok(node)
}

pub async fn start_circle(
    base: &Paths,
    circle_id: &str,
    port: u16,
    renew: bool,
    init: &Value,
) -> Result<Service> {
    let cp = circle_paths(base, circle_id)?;
    let _ = validate_init(&cp, init)?;
    let listener = proxy::bind(port).await.map_err(|_| {
        format!(
            "Local proxy port {port} is already in use by another process. Stop the other Agent Relay process, or run `relay circle start --port <port>`."
        )
    })?;
    let port = listener.local_addr().map_err(failed)?.port();
    let node = open_in(base, &cp, init).await?;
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
    let shutdown = Arc::new(Notify::new());
    let mut tasks = tokio::task::JoinSet::new();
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
    let proxy_shutdown = shutdown.clone();
    tasks.spawn(async move {
        let app = axum::Router::new().fallback(move |req| {
            handle(
                proxy_node.clone(),
                local.clone(),
                admin.key.clone(),
                proxy_shutdown.clone(),
                req,
            )
        });
        let _ = axum::serve(listener, app).await;
    });
    Ok(Service {
        node,
        tasks,
        shutdown,
        circle_id: circle_id.to_string(),
        port,
    })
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
    let Ok(Ok(raw)) = timeout(limit, res.read_limited(65536)).await else {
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

pub async fn stop_external_in(base: &Paths, id: &str) -> bool {
    let Ok(cp) = circle_paths(base, id) else {
        return false;
    };
    if request_external_in(&cp, &json!({"op": "stop"}), Duration::from_millis(1500))
        .await
        .is_none()
    {
        return false;
    }
    for _ in 0..30 {
        if probe_external_in(base, id).await.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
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
    let _ = stop_external_in(base, id).await;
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
    if file.exists() {
        if let Some(mut record) = config::read_json::<Record>(&file) {
            record.ledger.prune();
            if !record.ledger.is_empty() {
                let shared_dir = base.home.join("circle");
                let _ = config::make_dir(&shared_dir);
                let _ = config::write_json(&shared_dir.join("ledger.json"), &record.ledger);
            }
        } else {
            let _ = std::fs::copy(&file, cp.home.join("circle.json.bak"));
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
    if id != "default" {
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
    let requested_id = args["circle_id"].as_str().map(String::from);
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
        let mut f: AppFile = config::read_json(&paths.home.join("app.json")).unwrap_or_default();
        f.circle_started = false;
        if f.active_circle == id {
            f.active_circle = active_circle_id(paths).unwrap_or_default();
        }
        if f.active_connection == ActiveConnection::Circle && f.active_circle.is_empty() {
            f.active_connection = if config::load_active(paths).is_ok() {
                ActiveConnection::Paused
            } else {
                ActiveConnection::Auto
            };
        }
        let _ = config::write_json(&paths.home.join("app.json"), &f);
        return Ok(
            json!({"left": true, "circle_id": id, "configured": configured(paths), "running": false}),
        );
    }
    if !cp.home.join("circle.json").exists()
        && matches!(args["op"].as_str(), Some("create" | "join"))
    {
        let node = open_in(paths, &cp, args).await?;
        let mut f: AppFile = config::read_json(&paths.home.join("app.json")).unwrap_or_default();
        f.active_connection = ActiveConnection::Circle;
        f.active_circle = id.clone();
        let _ = config::write_json(&paths.home.join("app.json"), &f);
        let mut out = node.view();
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
        let mut f: AppFile = config::read_json(&paths.home.join("app.json")).unwrap_or_default();
        f.circle_started = false;
        let _ = config::write_json(&paths.home.join("app.json"), &f);
        return Ok(json!({
            "stopped": true,
            "was_running": stopped,
            "circle_id": id,
            "configured": configured(paths),
            "running": false,
        }));
    }
    if let Some((_, res)) = request_external_in(&cp, args, IO * 3).await {
        return res;
    }
    if matches!(
        args["op"].as_str(),
        Some("peers" | "limits" | "account" | "pause" | "revoke")
    ) && cp.home.join("circle.json").exists()
    {
        let node = open_in(paths, &cp, &json!({})).await?;
        let mut out = node.action(args).await?;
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
            let had_local = prev.is_some();
            if let Some(prev) = prev {
                prev.stop().await;
            }
            if !had_local {
                let _ = stop_external_in(&self.paths, &target_id).await;
            }
            let _ = self.set_circle_started(false);
            self.set_external_circle(None);
            self.clear_circle_boot_error();
            self.changed.notify_one();
            let mut out = summary_in(&self.paths, &target_id)
                .unwrap_or_else(|| json!({"circle_id": target_id, "configured": cp.home.join("circle.json").exists(), "running": false}));
            out["stopped"] = json!(true);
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
            if matches!(
                op,
                "limits" | "account" | "approve" | "revoke" | "pause" | "join"
            ) {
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

        if matches!(op, "limits" | "account" | "pause" | "revoke")
            && cp.home.join("circle.json").exists()
        {
            drop(service);
            let mut forwarded = args.clone();
            forwarded["circle_id"] = json!(target_id);
            let out = command(&self.paths, &forwarded).await?;
            self.changed.notify_one();
            return Ok(out);
        }

        if !matches!(op, "create" | "join" | "start") {
            return Err("Start this circle first.".into());
        }
        if self.is_joining() {
            return Err("Finish or cancel the gateway join in progress first.".into());
        }
        let _ = validate_init(&cp, &args)?;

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
        let cid_for_watch = target_id.clone();
        tokio::spawn(async move {
            shutdown.notified().await;
            let prev = {
                let mut svc = engine.circle_service.lock().await;
                if svc.as_ref().is_some_and(|s| s.circle_id == cid_for_watch) {
                    svc.take()
                } else {
                    None
                }
            };
            if let Some(prev) = prev {
                prev.stop().await;
            }
            let _ = engine.set_circle_started(false);
            engine.set_external_circle(None);
            engine.changed.notify_one();
        });
        let _ = self.set_circle_started(true);
        self.clear_circle_boot_error();
        self.changed.notify_one();
        Ok(view)
    }
}
