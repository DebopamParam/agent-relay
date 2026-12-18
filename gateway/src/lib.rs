//! Agent Relay gateway: invites and app devices (`POST /v2/join`), the app socket
//! (`/v2/ws`), routing, budgets, the dashboard and its API (docs/API.md). It began as a
//! drop-in port of the v1 `gateway/server.py` (now in `deprecated/`), reads the same
//! environment and writes the same `state.json`, less the retired v1 protocol, or the same
//! document into PostgreSQL when `RELAY_DATABASE_URL` is set (`db`). The rules come
//! from the `policy`, `protocol` and `provider` crates; this crate adds the I/O: sockets,
//! waiting, streams, the state file and the log.

pub mod admin;
pub mod consumer;
pub mod db;
pub mod devices;
pub mod donor;
pub mod events;
pub mod hosted;
pub mod http;
pub mod logging;
pub mod logs;
pub mod obs;
pub mod people;
pub mod relay;
pub mod releases;
pub mod slack;
pub mod store;
pub mod usage;
pub mod ws;

use relay::Relay;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Seconds since the Unix epoch, as Python's `time.time()`.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The settings `main()` in server.py reads, plus `RELAY_WEB`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub admin_token: String,
    pub port: u16,
    pub bind: String,
    pub public_url: String,
    /// The dashboard files (`gateway/web`).
    pub web: PathBuf,
}

/// The repository this binary was built from: the default home of `data/` and `gateway/web/`.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Settings {
    /// From the environment, with server.py's defaults and its one refusal.
    pub fn from_env() -> Result<Settings, String> {
        let var = |name: &str| std::env::var(name).ok();
        let admin_token = var("RELAY_ADMIN_TOKEN").unwrap_or_default();
        if admin_token.chars().count() < 16 {
            return Err(
                "Set RELAY_ADMIN_TOKEN to a random value of at least 16 characters.".into(),
            );
        }
        let port_text = var("RELAY_PORT").unwrap_or_else(|| "8787".into());
        let port = port_text
            .trim()
            .parse::<u16>()
            .map_err(|_| format!("RELAY_PORT is not a port number: {port_text}"))?;
        let bind = var("RELAY_BIND").unwrap_or_else(|| "127.0.0.1".into());
        let public_url = var("RELAY_PUBLIC_URL")
            .unwrap_or_else(|| format!("http://{bind}:{port}"))
            .trim_end_matches('/')
            .to_string();
        let data_dir = var("RELAY_DATA").map_or_else(|| repo_root().join("data"), PathBuf::from);
        let web =
            var("RELAY_WEB").map_or_else(|| repo_root().join("gateway").join("web"), PathBuf::from);
        Ok(Settings {
            data_dir,
            admin_token,
            port,
            bind,
            public_url,
            web,
        })
    }
}

/// Creates the data directory (mode 700) and loads the state file. The gateway is built for
/// Linux servers; elsewhere (the app's tests on macOS and Windows) the folder has the
/// system's default access.
pub fn open(settings: &Settings, cfg: policy::Config) -> Result<Arc<Relay>, String> {
    let state_path = state_path(settings)?;
    let saved = store::load(&state_path)?;
    finish(build(settings, cfg, saved, state_path))
}

/// [`open`], or with `RELAY_DATABASE_URL` set, [`db::open`]: the state in PostgreSQL. Runs
/// inside the runtime, which keeps the database connection.
pub async fn open_from_env(settings: &Settings, cfg: policy::Config) -> Result<Arc<Relay>, String> {
    match db::url_from_env() {
        Some(url) => db::open(settings, cfg, &url).await,
        None => open(settings, cfg),
    }
}

/// Creates the data directory (mode 700) and names `state.json` in it.
pub(crate) fn state_path(settings: &Settings) -> Result<PathBuf, String> {
    let mut dir = std::fs::DirBuilder::new();
    dir.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.create(&settings.data_dir)
        .map_err(|e| format!("Cannot create {}: {e}", settings.data_dir.display()))?;
    Ok(settings.data_dir.join("state.json"))
}

pub(crate) fn build(
    settings: &Settings,
    cfg: policy::Config,
    saved: store::Saved,
    state_path: PathBuf,
) -> Relay {
    Relay::new(
        cfg,
        saved,
        state_path,
        settings.public_url.clone(),
        settings.admin_token.clone(),
        settings.web.clone(),
    )
}

pub(crate) fn finish(relay: Relay) -> Result<Arc<Relay>, String> {
    let public_url = relay.public_url.clone();
    let relay = Arc::new(relay);
    relay.lock().hosted.configure(&public_url)?;
    Ok(relay)
}

/// The HTTP application: one handler that routes as server.py's `Handler` does.
pub fn app(relay: Arc<Relay>) -> axum::Router {
    axum::Router::new()
        .route("/v2/ws", axum::routing::get(ws::upgrade))
        .fallback(http::dispatch)
        .with_state(relay)
}

/// Serves until the process ends.
pub async fn serve(settings: Settings, relay: Arc<Relay>) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind((settings.bind.as_str(), settings.port))
        .await
        .map_err(|e| format!("Cannot listen on {}:{}: {e}", settings.bind, settings.port))?;
    if relay.lock().hosted.access.is_some() {
        tokio::spawn(hosted::run(relay.clone()));
    }
    tokio::spawn(events::state_pusher(relay.clone()));
    tokio::spawn(usage::saver(relay.clone()));
    tokio::spawn(logs::sweeper(relay.clone()));
    tokio::spawn(ws::pool_pusher(relay.clone()));
    tokio::spawn(slack::release_watcher(relay.clone()));
    tracing::info!(
        event = "ready",
        bind = settings.bind.as_str(),
        port = settings.port,
        public_url = settings.public_url.as_str()
    );
    axum::serve(
        listener,
        app(relay).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|e| format!("Server stopped: {e}"))
}
