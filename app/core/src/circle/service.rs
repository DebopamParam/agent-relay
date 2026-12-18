use super::*;
use crate::{launch, proxy};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use protocol::messages::Role;
use upstream::net;

pub fn configured(paths: &Paths) -> bool {
    paths.home.join("circle.json").exists()
}

pub fn device(paths: &Paths) -> Result<config::Device> {
    if !configured(paths) {
        return config::load(paths).map(|(d, _)| d);
    }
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

async fn handle(node: Arc<Node>, local: String, admin: String, req: Request) -> Response {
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
    let Ok(args) = serde_json::from_slice(&raw) else {
        return proxy::fail(400, "Invalid action");
    };
    (
        [("content-type", "application/json")],
        json!(node.action(&args).await).to_string(),
    )
        .into_response()
}

pub struct Service {
    node: Arc<Node>,
    tasks: tokio::task::JoinSet<()>,
    pub port: u16,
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
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(node.clone().run());
    tasks.spawn(crate::antigravity::watch(node.donor.clone()));
    let proxy_node = node.clone();
    tasks.spawn(async move {
        let app = axum::Router::new()
            .fallback(move |req| handle(proxy_node.clone(), local.clone(), admin.key.clone(), req));
        let _ = axum::serve(listener, app).await;
    });
    Ok(Service { node, tasks, port })
}

/// CLI edits go through the running owner. Never write a second copy of its ledger.
/// When no circle process holds the lock, `peers` and `limits` can safely read/update
/// `circle.json` under the same exclusive file lock.
pub async fn command(paths: &Paths, args: &Value) -> Result<Value> {
    const OFF: &str =
        "Start the circle in another terminal with relay circle start, or open Circles in the app";
    if !configured(paths) && matches!(args["op"].as_str(), Some("create" | "join")) {
        let node = open(paths, args).await?;
        return Ok(node.view());
    }
    if args["op"] == "create" {
        return Err("You already have a circle".into());
    }
    if let Some(admin) = config::read_json::<Admin>(&paths.home.join("circle/admin.json")) {
        let target = net::Target::parse(&format!("http://127.0.0.1:{}", admin.port))?;
        let headers = vec![
            ("x-circle-key".into(), admin.key),
            ("content-type".into(), "application/json".into()),
        ];
        let body = serde_json::to_vec(args).map_err(failed)?.into();
        match timeout(
            IO * 3,
            net::request(&target, "POST", "/circle", &headers, body),
        )
        .await
        {
            Ok(Ok(mut res)) => {
                let raw = timeout(IO, res.read_limited(65536))
                    .await
                    .map_err(failed)?
                    .map_err(failed)?;
                return serde_json::from_slice::<Result<Value>>(&raw)
                    .map_err(|_| OFF.to_string())?;
            }
            Ok(Err(_)) if matches!(args["op"].as_str(), Some("peers" | "limits")) => {}
            Ok(Err(_)) => return Err(OFF.into()),
            Err(_) => return Err(failed(())),
        }
    }
    if matches!(args["op"].as_str(), Some("peers" | "limits")) && configured(paths) {
        let node = open(paths, &json!({})).await?;
        return node.action(args).await;
    }
    Err(OFF.into())
}

impl crate::engine::Engine {
    pub async fn circle(&self, args: Value) -> Result<Value> {
        let mut service = self.circle_service.lock().await;
        if args["op"] == "stop" {
            service.take();
            return Ok(json!({"stopped":true}));
        }
        if args["op"] == "peers" && service.is_none() {
            return Ok(json!({"configured":configured(&self.paths)}));
        }
        if let Some(running) = service.as_ref() {
            let node = running.node.clone();
            drop(service);
            return node.action(&args).await;
        }
        let started = start(&self.paths, config::SERVE_PORT, false, &args).await?;
        let view = started.node.view();
        *service = Some(started);
        Ok(view)
    }
}
