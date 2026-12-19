use super::*;
use crate::{launch, proxy};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use protocol::messages::Role;
use tokio::sync::Notify;
use upstream::net;

/// Centralized connection mode for an app home so GUI, tray, CLI launchers, and `relay account`
/// never disagree about what is configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    None,
    Gateway,
    Circle,
    Conflict,
    CorruptCircle,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gateway => "gateway",
            Self::Circle => "circle",
            Self::Conflict => "conflict",
            Self::CorruptCircle => "corrupt_circle",
        }
    }
}

pub fn configured(paths: &Paths) -> bool {
    paths.home.join("circle.json").exists()
}

pub fn detect_mode(paths: &Paths) -> Mode {
    let has_device = paths.device().exists();
    let has_circle = configured(paths);
    match (has_device, has_circle) {
        (true, true) => Mode::Conflict,
        (true, false) => Mode::Gateway,
        (false, true) => {
            if config::read_json::<Record>(&paths.home.join("circle.json")).is_some() {
                Mode::Circle
            } else {
                Mode::CorruptCircle
            }
        }
        (false, false) => Mode::None,
    }
}

pub fn device(paths: &Paths) -> Result<config::Device> {
    match detect_mode(paths) {
        Mode::Conflict => Err(
            "Both gateway and private circle files exist in this app home. Open Agent Relay to choose one, or run `relay leave` or `relay circle leave`."
                .into(),
        ),
        Mode::CorruptCircle => Err(
            "Saved private circle state is unreadable. Run `relay circle leave` or reset it in Agent Relay."
                .into(),
        ),
        Mode::Gateway | Mode::None => config::load(paths).map(|(d, _)| d),
        Mode::Circle => {
            let r: Record =
                config::read_json(&paths.home.join("circle.json")).ok_or_else(|| storage(()))?;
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

/// Safe, read-only offline summary of a configured Circle when no Circle process is running.
pub fn summary(paths: &Paths) -> Option<Value> {
    let r: Record = config::read_json(&paths.home.join("circle.json"))?;
    let peers: Vec<_> = r
        .peers
        .iter()
        .map(|(id, p)| {
            json!({
                "id": id,
                "phrase": p.phrase,
                "label": p.label,
                "approved": p.approved,
                "may_consume": p.may_consume,
                "may_receive_prompts": p.may_receive_prompts,
                "limits": p.limits,
                "status": if p.approved { "Stopped" } else { "Verify phrase" },
                "offers": Value::Null,
                "served": r.ledger.served(*id),
            })
        })
        .collect();
    Some(json!({
        "configured": true,
        "running": false,
        "external": false,
        "name": r.name,
        "id": r.id,
        "peers": peers,
        "limits": r.limits,
        "providers": r.providers,
        "paused": r.paused,
        "revision": r.revision,
        "pending_invites": 0,
        "next_invite_expires_at": Value::Null,
        "max_friends": FRIENDS,
        "ready_logins": [],
    }))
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
    pub port: u16,
}

impl Service {
    pub fn snapshot(&self) -> Value {
        let mut v = self.node.view();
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

    pub fn ready_logins_empty(&self) -> bool {
        let st = self.node.lock();
        !st.record.providers.is_empty() && st.runtime.logins.is_empty()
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
}

impl Drop for Service {
    fn drop(&mut self) {
        self.tasks.abort_all();
        for live in self.node.lock().runtime.live.values() {
            live.conn.close(0u32.into(), b"offline");
        }
    }
}

async fn open(paths: &Paths, init: &Value) -> Result<Arc<Node>> {
    let setup = if !configured(paths) {
        match init["op"].as_str() {
            Some("create") => {
                let name = init["name"]
                    .as_str()
                    .filter(|s| control::valid_name(s))
                    .ok_or("Give the circle a short name")?;
                Some((name.into(), protocol::token_urlsafe(24)))
            }
            Some("join") => {
                let invite = control::Invite::decode(init["code"].as_str().unwrap_or(""))?;
                Some((invite.name, invite.circle))
            }
            _ => return Err("Create or join a circle first".into()),
        }
    } else {
        if init["op"] == "create" {
            return Err("You already have a circle".into());
        }
        None
    };
    let node = Node::open(paths, setup, Logins::from_env(), false).await?;
    if init["op"] == "join" {
        node.action(init).await?;
    }
    if init["op"] == "create" {
        node.update(&mut node.lock(), |_| Ok(()))?;
    }
    Ok(node)
}

pub async fn start(paths: &Paths, port: u16, renew: bool, init: &Value) -> Result<Service> {
    let listener = proxy::bind(port)
        .await
        .map_err(|_| "Local proxy port is already in use")?;
    let port = listener.local_addr().map_err(failed)?.port();
    let node = open(paths, init).await?;
    let local = config::local_settings(paths, renew)
        .map_err(storage)?
        .local_key;
    config::save_local_port(paths, port).map_err(storage)?;
    launch::ensure_profiles(paths, config::DEFAULT_MODEL).map_err(storage)?;
    launch::codex_serve_profile(paths, &format!("http://127.0.0.1:{port}")).map_err(storage)?;
    let _ = crate::skill::ensure(paths);
    let admin = Admin {
        port,
        key: config::new_local_key(),
    };
    config::write_json(&paths.home.join("circle/admin.json"), &admin).map_err(storage)?;
    let shutdown = Arc::new(Notify::new());
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(node.clone().run());
    tasks.spawn(crate::antigravity::watch(node.donor.clone()));
    let keep_fresh = config::read_json::<crate::engine::AppFile>(&paths.home.join("app.json"))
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
        port,
    })
}

async fn request_external(
    paths: &Paths,
    args: &Value,
    limit: Duration,
) -> Option<(u16, Result<Value>)> {
    let admin: Admin = config::read_json(&paths.home.join("circle/admin.json"))?;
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

/// Checks whether a separate `relay circle start` process is currently running for `paths`.
pub async fn probe_external(paths: &Paths) -> Option<(u16, Value)> {
    let (port, res) =
        request_external(paths, &json!({"op": "peers"}), Duration::from_millis(1500)).await?;
    let mut val = res.ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("external".into(), json!(true));
        obj.insert("running".into(), json!(true));
        obj.insert("port".into(), json!(port));
    }
    Some((port, val))
}

/// Leaves and removes this computer's Private Circle membership and identity key.
/// Active rolling-window accounting and 429 benches are preserved in `circle/ledger.json`
/// so leaving and creating a new circle cannot weaken budget limits. Local provider logins
/// and any separate gateway membership are left untouched.
pub async fn leave(paths: &Paths) -> Result<()> {
    if request_external(paths, &json!({"op": "stop"}), Duration::from_millis(1500))
        .await
        .is_some()
    {
        for _ in 0..15 {
            if probe_external(paths).await.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let keys = Paths {
        home: paths.home.join("circle"),
    };
    let file = paths.home.join("circle.json");
    if let Some(mut record) = config::read_json::<Record>(&file) {
        record.ledger.prune();
        if !record.ledger.is_empty() {
            let _ = config::write_json(&keys.home.join("ledger.json"), &record.ledger);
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
    Ok(())
}

/// CLI edits go through the running owner. Never write a second copy of its ledger.
/// When no circle process holds the lock, `peers`, `limits`, `pause`, and `revoke` can safely
/// read/update `circle.json` under the same exclusive file lock.
pub async fn command(paths: &Paths, args: &Value) -> Result<Value> {
    const OFF: &str =
        "Start the circle in another terminal with relay circle start, or open Circles in the app";
    if args["op"] == "leave" {
        leave(paths).await?;
        return Ok(json!({"left": true, "configured": false, "running": false}));
    }
    if !configured(paths) && matches!(args["op"].as_str(), Some("create" | "join")) {
        let node = open(paths, args).await?;
        return Ok(node.view());
    }
    if args["op"] == "create" {
        return Err("You already have a circle".into());
    }
    if let Some((_, res)) = request_external(paths, args, IO * 3).await {
        return res;
    }
    if args["op"] == "stop" {
        return Ok(json!({"stopped": true, "configured": configured(paths), "running": false}));
    }
    if matches!(
        args["op"].as_str(),
        Some("peers" | "limits" | "pause" | "revoke")
    ) && configured(paths)
    {
        let node = open(paths, &json!({})).await?;
        let mut out = node.action(args).await?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("running".into(), json!(false));
            obj.insert("external".into(), json!(false));
        }
        return Ok(out);
    }
    Err(OFF.into())
}

impl crate::engine::Engine {
    pub async fn circle(&self, args: Value) -> Result<Value> {
        let op = args["op"].as_str().unwrap_or("");
        if op == "leave" {
            {
                let mut service = self.circle_service.lock().await;
                service.take();
            }
            leave(&self.paths).await?;
            self.set_circle_started(false)?;
            self.set_external_circle(None);
            self.changed.notify_one();
            return Ok(json!({"left": true, "configured": false, "running": false}));
        }
        let mut service = self.circle_service.lock().await;
        if op == "stop" {
            let had_local = service.take().is_some();
            if !had_local {
                let _ = request_external(
                    &self.paths,
                    &json!({"op": "stop"}),
                    Duration::from_millis(1500),
                )
                .await;
            }
            let _ = self.set_circle_started(false);
            self.set_external_circle(None);
            self.changed.notify_one();
            let mut out = summary(&self.paths).unwrap_or_else(
                || json!({"configured": configured(&self.paths), "running": false}),
            );
            out["stopped"] = json!(true);
            return Ok(out);
        }
        if let Some(running) = service.as_ref() {
            if op == "start" {
                return Ok(running.snapshot());
            }
            let node = running.node.clone();
            let port = running.port;
            drop(service);
            let mut res = node.action(&args).await?;
            if res.get("code").is_none() && res.is_object() {
                res["external"] = json!(false);
                res["port"] = json!(port);
            }
            if matches!(op, "limits" | "approve" | "revoke" | "pause" | "join") {
                self.changed.notify_one();
            }
            return Ok(res);
        }
        // Check if an external CLI-owned Circle is running before claiming stopped or spawning a rival.
        if let Some((port, ext_view)) = probe_external(&self.paths).await {
            if op == "peers" || op == "start" {
                self.set_external_circle(Some((port, ext_view.clone())));
                self.changed.notify_one();
                return Ok(ext_view);
            }
            if let Some((_, res)) = request_external(&self.paths, &args, IO * 3).await {
                let mut val = res?;
                if val.get("code").is_none() && val.is_object() {
                    val["external"] = json!(true);
                    val["running"] = json!(true);
                    val["port"] = json!(port);
                    self.set_external_circle(Some((port, val.clone())));
                }
                self.changed.notify_one();
                return Ok(val);
            }
        } else {
            self.set_external_circle(None);
        }
        if op == "peers" {
            return Ok(match detect_mode(&self.paths) {
                Mode::Circle => summary(&self.paths)
                    .unwrap_or_else(|| json!({"configured": true, "running": false})),
                Mode::CorruptCircle => {
                    json!({"configured": true, "corrupt": true, "running": false})
                }
                Mode::Conflict => {
                    json!({"configured": true, "conflict": true, "running": false})
                }
                Mode::Gateway | Mode::None => {
                    json!({"configured": false, "running": false})
                }
            });
        }
        if matches!(op, "limits" | "pause" | "revoke") && configured(&self.paths) {
            drop(service);
            let out = command(&self.paths, &args).await?;
            self.changed.notify_one();
            return Ok(out);
        }
        if !matches!(op, "create" | "join" | "start") {
            return Err("Start the circle first.".into());
        }
        if self.is_joining() {
            return Err("Finish or cancel the gateway join in progress first.".into());
        }
        let started = start(&self.paths, config::SERVE_PORT, false, &args).await?;
        let view = started.snapshot();
        *service = Some(started);
        let _ = self.set_circle_started(true);
        self.changed.notify_one();
        Ok(view)
    }
}
